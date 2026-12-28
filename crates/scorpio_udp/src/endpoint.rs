//! Connections and streams over a [`Transport`], with one source of events for all of them.
//!
//! [`start`] gives an [`Endpoint`] for calls that never wait, and [`Events`] to wait for what happens. This suits a
//! program that serves many streams in one task.
//!
//! A task of its own moves the datagrams. It sleeps until a datagram arrives, a timer is due or a call has something to
//! send, and nothing in it polls.

use std::collections::hash_map::RandomState;
use std::collections::VecDeque;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use scorpio_udp_core::endpoint as core;
use tokio::sync::Notify;
use tokio::time::{sleep_until, Instant};

use crate::socket::Routes;
use crate::transport::{RecvBatch, Transmit, Transport};
use crate::udp::canonical;

pub use scorpio_udp_core::connection::Cause;
pub use scorpio_udp_core::endpoint::{Config, ConnectionId, Statistics, StreamConfig, StreamError, StreamEvent};
pub use scorpio_udp_core::scheduler::Level;
pub use scorpio_udp_core::send::{Payload, SendError};
pub use scorpio_udp_core::session::Ended;
pub use scorpio_udp_core::stream::End;
pub use scorpio_udp_core::wire::{Params, Qos, Reason};

/// What happened, see [`scorpio_udp_core::endpoint::Event`].
pub type Event = core::Event<SocketAddr>;

/// The most bytes that are handed to the transport at once.
const MAX_BATCH: usize = 65_000;

/// While the link takes nothing, timers run at most this often.
const BLOCKED_GAP: Duration = Duration::from_millis(10);

/// How long the last packets of a [`Endpoint::shutdown`] may take.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// Different for every call and every start of the program.
#[derive(Default)]
struct Random {
    keys: RandomState,
    count: u64,
}

impl Random {
    fn next(&mut self) -> u64 {
        self.count += 1;
        let mut hasher = self.keys.build_hasher();
        hasher.write_u64(self.count);
        hasher.finish().max(1)
    }

    fn tag(&mut self) -> u32 {
        ((self.next() >> 32) as u32).max(1)
    }
}

pub(crate) struct State {
    pub(crate) core: core::Endpoint<SocketAddr>,
    random: Random,
    events: VecDeque<Event>,
    /// The [`Events`] are gone, so nobody wants them.
    deaf: bool,
    /// With a [`Socket`](crate::socket::Socket) the events go to its parts instead.
    pub(crate) routes: Option<Routes>,
    /// Nobody uses the endpoint any more, or [`Endpoint::shutdown`] was called.
    pub(crate) stop: bool,
    /// The driver has ended.
    pub(crate) ended: bool,
    error: Option<io::Error>,
}

pub(crate) struct Shared {
    state: Mutex<State>,
    start: Instant,
    /// There may be something to send, or a new deadline.
    work: Notify,
    /// The driver has to end soon.
    halt: Notify,
    /// There are events.
    news: Notify,
    /// The driver has ended.
    done: Notify,
}

impl Shared {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Microseconds since the start, never 0.
    fn now(&self) -> u64 {
        self.start.elapsed().as_micros() as u64 + 1
    }

    /// Rounded so that the time is over when a sleep until then ends.
    fn at(&self, deadline: u64) -> Option<Instant> {
        self.start.checked_add(Duration::from_micros(deadline))
    }

    /// Takes the events of the core.
    fn collect(&self, state: &mut State) {
        let now = self.now();
        let before = state.events.len();
        while let Some(event) = state.core.event() {
            match &mut state.routes {
                Some(routes) => routes.pass_on(event, &mut state.core, now),
                None if state.deaf => {}
                None => state.events.push_back(event),
            }
        }
        if state.events.len() > before {
            self.news.notify_one();
        }
    }

    /// A call of the application.
    pub(crate) fn call<R>(&self, f: impl FnOnce(&mut State, u64) -> R) -> R {
        let r = self.look(f);
        self.wake();
        r
    }

    /// Like [`Shared::call`], for calls that make nothing to send.
    pub(crate) fn look<R>(&self, f: impl FnOnce(&mut State, u64) -> R) -> R {
        let mut state = self.lock();
        let r = f(&mut state, self.now());
        self.collect(&mut state);
        r
    }

    /// Wakes the driver, because there may be something to send.
    pub(crate) fn wake(&self) {
        self.work.notify_one();
    }

    pub(crate) fn recv(&self, connection: ConnectionId, number: u16) -> Option<Vec<u8>> {
        let mut state = self.lock();
        let message = state.core.recv(self.now(), connection, number)?;
        self.collect(&mut state);
        // Most of the time there is nothing to tell the peer, and then the driver can sleep on.
        let work = state.core.has_control(connection);
        drop(state);
        if work {
            self.work.notify_one();
        }
        Some(message)
    }

    pub(crate) fn error(&self) -> Option<io::Error> {
        let state = self.lock();
        // An `io::Error` cannot be cloned.
        state.error.as_ref().map(|e| match e.raw_os_error() {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::new(e.kind(), e.to_string()),
        })
    }

    pub(crate) async fn shutdown(&self) {
        let mut done = pin!(self.done.notified());
        done.as_mut().enable();
        {
            let state = self.lock();
            if state.ended {
                return;
            }
        }
        self.stop();
        done.await;
    }

    /// Tells the driver to end.
    fn stop(&self) {
        self.lock().stop = true;
        self.work.notify_one();
        self.halt.notify_one();
    }

    /// The driver is over, whatever the reason was.
    fn finish(&self, error: Option<io::Error>) {
        let mut state = self.lock();
        let cause = if error.is_some() { Cause::SocketError } else { Cause::Closed };
        // After a panic the state can be half changed. Another panic here would end the program.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            state.core.end_all(self.now(), cause);
            self.collect(&mut state);
        }));
        state.error = error;
        state.ended = true;
        if let Some(routes) = &mut state.routes {
            routes.end(cause);
        }
        drop(state);
        self.news.notify_one();
        self.done.notify_waiters();
    }
}

/// Ends the driver when the last [`Endpoint`] and [`Events`] are gone.
pub(crate) struct Owner(pub(crate) Arc<Shared>);

impl Drop for Owner {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Starts to use a transport. This spawns the task that moves the datagrams, so it needs a tokio runtime.
///
/// `max_datagram` is lowered to what the transport carries, and [`Config::overhead`] is replaced by that of the
/// transport. The error is
/// `InvalidInput` if a value of [`Config::params`] is out of its range.
pub fn start<T: Transport>(transport: T, config: &Config) -> io::Result<(Endpoint, Events)> {
    let owner = drive(transport, config, None)?;
    Ok((Endpoint { owner: Arc::clone(&owner) }, Events { owner }))
}

pub(crate) fn drive<T: Transport>(transport: T, config: &Config, routes: Option<Routes>) -> io::Result<Arc<Owner>> {
    let mut config = *config;
    let most = u16::try_from(transport.max_datagram_size()).unwrap_or(u16::MAX);
    config.params.max_datagram = config.params.max_datagram.min(most);
    config.overhead = transport.datagram_overhead();
    let core = core::Endpoint::new(&config)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a value of Config::params is out of its range"))?;
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            core,
            random: Random::default(),
            events: VecDeque::new(),
            deaf: false,
            routes,
            stop: false,
            ended: false,
            error: None,
        }),
        start: Instant::now(),
        work: Notify::new(),
        halt: Notify::new(),
        news: Notify::new(),
        done: Notify::new(),
    });
    let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
    let error = Some(io::Error::other("the task of the endpoint was stopped"));
    let obituary = Obituary { shared: Arc::clone(&shared), error };
    let max_datagram = config.params.max_datagram.into();
    runtime.spawn(Driver { transport, max_datagram, obituary }.run());
    Ok(Arc::new(Owner(shared)))
}

/// All connections of one transport. No call waits, and clones are the same endpoint.
///
/// When the last clone and the [`Events`] are dropped, every connection ends like with [`Endpoint::abort`].
#[derive(Clone)]
pub struct Endpoint {
    owner: Arc<Owner>,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint").finish_non_exhaustive()
    }
}

impl Endpoint {
    fn call<R>(&self, f: impl FnOnce(&mut State, u64) -> R) -> R {
        self.owner.0.call(f)
    }

    /// Wants a connection. The answer is [`Event::Connected`](core::Event::Connected), also when there is one already,
    /// or [`Event::ConnectFailed`](core::Event::ConnectFailed). If the old one closes just now, the new one comes after
    /// it. After [`Endpoint::shutdown`] or an error of the transport it always
    /// fails.
    ///
    /// An IPv4 address that is written as an IPv6 one, such as `::ffff:10.0.0.1`, is the IPv4 address, also in the events.
    pub fn connect(&self, address: SocketAddr) {
        let address = canonical(address);
        self.call(|state, now| {
            // While the last packets go out, nobody would end a new connection.
            if state.ended || state.stop {
                if !state.deaf {
                    state.events.push_back(Event::ConnectFailed { address, reason: None });
                    self.owner.0.news.notify_one();
                }
                return;
            }
            state.connect(now, address);
        });
    }

    /// The result of [`Endpoint::connect`] is not wanted any more. A connection that stands already stays.
    pub fn cancel(&self, address: SocketAddr) {
        let address = canonical(address);
        self.call(|state, _| state.core.cancel(address));
    }

    /// Accepts no new messages or streams, delivers what is queued in both directions, and ends the connection.
    pub fn close(&self, connection: ConnectionId) {
        self.call(|state, now| state.core.close(now, connection));
    }

    /// Ends the connection at once.
    pub fn abort(&self, connection: ConnectionId) {
        self.call(|state, now| state.core.abort(now, connection));
    }

    /// Frees the memory of a connection. Call it once after [`Event::Ended`](core::Event::Ended), when every message
    /// that arrived was read. A connection that lives ends like with [`Endpoint::abort`].
    pub fn release(&self, connection: ConnectionId) {
        self.call(|state, now| state.core.release(now, connection));
    }

    /// Opens stream `number`, or joins the peer if it asked for the same. The answer is an event.
    pub fn open(
        &self,
        connection: ConnectionId,
        number: u16,
        qos: Qos,
        config: &StreamConfig,
    ) -> Result<(), StreamError> {
        self.call(|state, now| state.core.open(now, connection, number, qos, config))
    }

    /// Accepts the stream that the peer asked for. It is open at once.
    pub fn accept(&self, connection: ConnectionId, number: u16, config: &StreamConfig) -> Result<(), StreamError> {
        self.call(|state, now| state.core.accept(now, connection, number, config))
    }

    /// Turns down the stream that the peer asked for.
    pub fn refuse(&self, connection: ConnectionId, number: u16, reason: Reason) {
        self.call(|state, now| state.core.refuse(now, connection, number, reason));
    }

    /// Queues a message, or gives it back. After [`SendError::Full`] the event [`StreamEvent::Writable`] comes once, when
    /// it is worth to try again.
    ///
    /// A message can go to several peers without a copy: clone the [`Payload`].
    pub fn send(
        &self,
        connection: ConnectionId,
        number: u16,
        message: impl Into<Payload>,
    ) -> Result<(), (SendError, Payload)> {
        self.call(|state, now| state.core.send(now, connection, number, message.into()))
    }

    /// The next message. After `None` the event [`StreamEvent::Readable`] comes when there is another one. What is not
    /// taken slows the sender down.
    pub fn recv(&self, connection: ConnectionId, number: u16) -> Option<Vec<u8>> {
        self.owner.0.recv(connection, number)
    }

    /// Accepts no new messages on the stream. It ends when everything arrived in both directions.
    pub fn close_stream(&self, connection: ConnectionId, number: u16) {
        self.call(|state, now| state.core.close_stream(now, connection, number));
    }

    /// Ends the stream at once.
    pub fn reset_stream(&self, connection: ConnectionId, number: u16) {
        self.call(|state, now| state.core.reset_stream(now, connection, number));
    }

    /// Drops the messages that no packet took yet, for example because the link is broken and they will be too old when
    /// it works again. Without effect in the reliable modes.
    pub fn drop_waiting(&self, connection: ConnectionId, number: u16) {
        self.call(|state, now| state.core.drop_waiting(now, connection, number));
    }

    /// Changes the priority of the messages of this side.
    pub fn set_level(&self, connection: ConnectionId, number: u16, level: Level) {
        self.call(|state, _| state.core.set_level(connection, number, level));
    }

    /// Changes the most bytes per second for the messages of this side.
    pub fn set_rate(&self, connection: ConnectionId, number: u16, rate: Option<NonZeroU64>) {
        self.call(|state, now| state.core.set_rate(now, connection, number, rate));
    }

    /// Connections that take memory: those that live, those that just ended, and those not released.
    pub fn connections(&self) -> usize {
        self.owner.0.lock().core.connections()
    }

    /// Datagrams that made no sense and were dropped.
    pub fn dropped(&self) -> u64 {
        self.owner.0.lock().core.dropped()
    }

    /// Round trip time, packets and bytes of a connection since it began, also after its end. `None` when it was
    /// released.
    pub fn statistics(&self, connection: ConnectionId) -> Option<Statistics> {
        self.owner.0.lock().core.statistics(connection)
    }

    /// The error of the transport that ended everything. [`Events::next`] gives `None` then.
    pub fn error(&self) -> Option<io::Error> {
        self.owner.0.error()
    }

    /// Ends every connection at once, tells the peers, and waits until the transport is dropped. To deliver what is
    /// queued, use [`Endpoint::close`] first and wait for the events.
    pub async fn shutdown(&self) {
        self.owner.0.shutdown().await;
    }
}

/// What happens on an [`Endpoint`]. If this is dropped, nobody hears about anything any more, and no more than
/// [`Config::max_waiting_connections`] peers can connect.
pub struct Events {
    owner: Arc<Owner>,
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events").finish_non_exhaustive()
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let mut state = self.owner.0.lock();
        state.deaf = true;
        state.events.clear();
    }
}

impl Events {
    /// The next event if there is one. `None` also after the end.
    pub fn try_next(&mut self) -> Option<Event> {
        self.owner.0.lock().next_event()
    }

    /// Waits for the next event. `None` when nothing can come any more, after [`Endpoint::shutdown`] or an error of the
    /// transport. Dropping the future early loses nothing.
    pub async fn next(&mut self) -> Option<Event> {
        loop {
            {
                let mut state = self.owner.0.lock();
                let event = state.next_event();
                if event.is_some() || state.ended {
                    return event;
                }
            }
            // A permit is kept when nobody waits yet, so nothing is missed.
            self.owner.0.news.notified().await;
        }
    }
}

impl State {
    pub(crate) fn connect(&mut self, now: u64, address: SocketAddr) {
        // A tag can be in use, so rarely that the second one is free.
        while !self.core.connect(now, address, self.random.pair()) {}
    }

    fn next_event(&mut self) -> Option<Event> {
        let event = self.events.pop_front()?;
        if let Event::Connected { connection, .. } = event {
            // The application knows about it now.
            self.core.take(connection);
        }
        Some(event)
    }
}

impl Random {
    fn pair(&mut self) -> core::Random {
        core::Random { tag: self.tag(), nonce: self.next() }
    }
}

/// Datagrams of one size to one address.
#[derive(Default)]
struct Batch {
    to: Option<SocketAddr>,
    bytes: Vec<u8>,
    size: usize,
    count: usize,
}

impl Batch {
    /// Adds the datagram that `bytes` has from `start` on. If it does not belong here, it comes back.
    /// `spare` is an empty buffer for it.
    fn add(&mut self, to: SocketAddr, start: usize, spare: &mut Vec<u8>) -> Option<Batch> {
        let size = self.bytes.len() - start;
        if self.count == 0 {
            *self = Batch { to: Some(to), bytes: std::mem::take(&mut self.bytes), size, count: 1 };
            return None;
        }
        if self.to == Some(to) && size <= self.size {
            self.count += 1;
            return None;
        }
        let mut bytes = std::mem::take(spare);
        bytes.extend_from_slice(&self.bytes[start..]);
        self.bytes.truncate(start);
        Some(Batch { to: Some(to), bytes, size, count: 1 })
    }

    /// Only the last datagram may be shorter.
    fn is_complete(&self) -> bool {
        self.bytes.len() < self.count * self.size
    }
}

/// Tells everybody that the driver has ended, also after a panic and when its runtime is gone.
struct Obituary {
    shared: Arc<Shared>,
    error: Option<io::Error>,
}

impl Drop for Obituary {
    fn drop(&mut self) {
        self.shared.finish(self.error.take());
    }
}

struct Driver<T> {
    // The first field is dropped first, so the transport is gone when somebody hears about the end.
    transport: T,
    max_datagram: usize,
    obituary: Obituary,
}

impl<T: Transport> Driver<T> {
    async fn run(mut self) {
        let shared = Arc::clone(&self.obituary.shared);
        let link = Link { shared: &shared, transport: &self.transport, max_datagram: self.max_datagram };
        self.obituary.error = tokio::select! {
            r = link.run() => r.err(),
            // A link that takes nothing must not hold up the end of the program.
            () = async { shared.halt.notified().await; tokio::time::sleep(LAST_WORDS).await } => None,
        };
    }
}

struct Link<'a, T> {
    shared: &'a Shared,
    transport: &'a T,
    max_datagram: usize,
}

impl<T: Transport> Link<'_, T> {
    async fn run(&self) -> io::Result<()> {
        let mut received = RecvBatch::new();
        let mut batch = Batch::default();
        let mut spare = Vec::new();
        let mut stopping = false;
        loop {
            // First the room, then the packet, so that it is chosen as late as possible.
            self.meanwhile(self.transport.writable(), &mut received).await?;
            let (next, deadline) = self.fill(&mut batch, &mut spare, &mut stopping);
            if let Some(to) = batch.to {
                let transmit = Transmit { destination: to, contents: &batch.bytes, segment_size: batch.size };
                self.meanwhile(self.transport.send(transmit), &mut received).await?;
                batch.bytes.clear();
                let bytes = std::mem::take(&mut batch.bytes);
                batch = match next {
                    Some(next) => {
                        spare = bytes;
                        next
                    }
                    None => Batch { bytes, ..Batch::default() },
                };
                // Look for datagrams, but do not wait for them.
                tokio::select! {
                    biased;
                    r = self.transport.recv(&mut received) => { r?; self.receive(&received); }
                    () = std::future::ready(()) => {}
                }
                tokio::task::consume_budget().await;
                continue;
            }
            if stopping {
                return self.transport.flush().await;
            }
            let due = deadline.and_then(|d| self.shared.at(d));
            tokio::select! {
                r = self.transport.recv(&mut received) => { r?; self.receive(&received); }
                () = self.shared.work.notified() => {}
                () = sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => self.on_timer(),
            }
        }
    }

    /// Receives and runs timers while the link takes nothing.
    async fn meanwhile(&self, work: impl Future<Output = io::Result<()>>, received: &mut RecvBatch) -> io::Result<()> {
        let mut work = pin!(work);
        // Not started again by datagrams, or a busy peer would keep the timers from running.
        let mut pause = pin!(tokio::time::sleep(BLOCKED_GAP));
        loop {
            tokio::select! {
                biased;
                r = &mut work => return r,
                () = &mut pause => {
                    self.on_timer();
                    pause.as_mut().reset(Instant::now() + BLOCKED_GAP);
                }
                r = self.transport.recv(received) => { r?; self.receive(received); }
            }
        }
    }

    /// Adds packets to `batch` as long as they belong together. Gives the first that does not, and the deadline.
    fn fill(&self, batch: &mut Batch, spare: &mut Vec<u8>, stopping: &mut bool) -> (Option<Batch>, Option<u64>) {
        let mut state = self.shared.lock();
        let now = self.shared.now();
        if state.stop && !*stopping {
            *stopping = true;
            // Nobody would tell a new one about the end.
            state.core.stop_accepting();
            state.core.end_all(now, Cause::Closed);
        }
        // With always something to send this is the only place where they run.
        if state.core.deadline().is_some_and(|d| d <= now) {
            state.core.on_timer(now);
        }
        let mut next = None;
        while batch.count < self.transport.max_segments().max(1)
            && !(batch.count > 0 && batch.is_complete())
            && batch.bytes.len() + self.max_datagram <= MAX_BATCH.max(self.max_datagram)
        {
            let start = batch.bytes.len();
            let (to, bytes) = state.core.transmit(now, std::mem::take(&mut batch.bytes));
            batch.bytes = bytes;
            let Some(to) = to else { break };
            next = batch.add(to, start, spare);
            if next.is_some() {
                break;
            }
        }
        self.shared.collect(&mut state);
        (next, state.core.deadline())
    }

    fn receive(&self, received: &RecvBatch) {
        let mut state = self.shared.lock();
        let now = self.shared.now();
        for (from, datagram) in received.datagrams() {
            let tag = state.random.tag();
            state.core.receive(now, from, datagram, tag);
        }
        self.shared.collect(&mut state);
    }

    fn on_timer(&self) {
        let mut state = self.shared.lock();
        let now = self.shared.now();
        state.core.on_timer(now);
        self.shared.collect(&mut state);
    }
}
