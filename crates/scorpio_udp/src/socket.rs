//! Connections and streams as values with `async` calls, for programs that use a task for each of them.
//!
//! [`Socket`] makes and accepts [`Connection`]s, and those open and accept [`Stream`]s. A program that serves many
//! streams in one task is better off with [`crate::endpoint`].

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use scorpio_udp_core::endpoint as core;
use tokio::sync::Notify;

use crate::endpoint::{
    drive, Cause, Config, ConnectionId, Ended, Event, Level, Owner, Payload, Qos, Reason, SendError, Shared, State,
    Statistics, StreamConfig, StreamError, StreamEvent,
};
use crate::transport::Transport;
use crate::udp::canonical;

type Core = core::Endpoint<SocketAddr>;

/// Who waits for what. It is behind the lock of the endpoint.
#[derive(Default)]
pub(crate) struct Routes {
    /// Connections of peers that nobody accepted yet.
    waiting: VecDeque<ConnectionId>,
    connections: HashMap<ConnectionId, Line>,
    /// Attempts without a result.
    dials: HashMap<SocketAddr, Arc<Dial>>,
    /// Something new in `waiting`, or a connection is gone.
    news: Arc<Notify>,
}

/// Calls of [`Socket::connect`] for one address that wait for the same result.
#[derive(Default)]
struct Dial {
    /// How many wait. It changes only under the lock.
    waiting: AtomicUsize,
    result: OnceLock<Result<ConnectionId, Option<Reason>>>,
    news: Notify,
}

impl Dial {
    fn finish(&self, result: Result<ConnectionId, Option<Reason>>) {
        let _ = self.result.set(result);
        self.news.notify_waiters();
    }
}

struct Line {
    address: SocketAddr,
    /// Values that belong to this connection. Without any it closes and is forgotten.
    users: usize,
    /// Streams that the peer asked for and that nobody took from `accept` yet.
    asked: VecDeque<(u16, Qos, u64)>,
    /// The serial number of what the peer asks for at each number, as long as it has no answer.
    open_requests: HashMap<u16, u64>,
    serial: u64,
    streams: HashMap<u16, Lane>,
    ended: Option<Cause>,
    news: Arc<Notify>,
}

/// A stream that has a [`Stream`], or had one and has not ended.
struct Lane {
    open: bool,
    ended: Option<(Ended, usize)>,
    /// The [`Stream`] is gone, so nobody reads.
    left: bool,
    /// It opened or ended, or there is room for messages.
    news: Arc<Notify>,
    /// There is a message, or it ended.
    messages: Arc<Notify>,
}

impl Routes {
    pub(crate) fn pass_on(&mut self, event: Event, core: &mut Core, now: u64) {
        match event {
            Event::Connected { address, connection, awaited } => {
                self.connections.entry(connection).or_insert_with(|| Line {
                    address,
                    users: 0,
                    asked: VecDeque::new(),
                    open_requests: HashMap::new(),
                    serial: 0,
                    streams: HashMap::new(),
                    ended: None,
                    news: Arc::default(),
                });
                match if awaited { self.dials.remove(&address) } else { None } {
                    Some(dial) => {
                        self.waiting.retain(|c| *c != connection);
                        core.take(connection);
                        // Each of them is a user from now on, so that the connection stays until they have it.
                        let line = self.connections.get_mut(&connection).expect("it was added above");
                        line.users += dial.waiting.load(Ordering::Relaxed);
                        dial.finish(Ok(connection));
                    }
                    // Also one that nobody waits for any more, because it could be of use for `accept`.
                    None => {
                        let line = &self.connections[&connection];
                        if line.users == 0 && !self.waiting.contains(&connection) {
                            self.waiting.push_back(connection);
                            self.news.notify_waiters();
                        }
                    }
                }
            }
            Event::ConnectFailed { address, reason } => {
                if let Some(dial) = self.dials.remove(&address) {
                    dial.finish(Err(reason));
                }
            }
            Event::Ended { connection, cause } => {
                if let Some(line) = self.connections.get_mut(&connection) {
                    line.ended = Some(cause);
                    line.news.notify_waiters();
                    let is_wanted = line.users > 0 || self.waiting.contains(&connection);
                    if !is_wanted {
                        self.connections.remove(&connection);
                        core.release(now, connection);
                    }
                }
                self.news.notify_waiters();
            }
            Event::Stream { connection, stream, event } => {
                if let Some(line) = self.connections.get_mut(&connection) {
                    line.on_stream(connection, stream, event, core, now);
                }
            }
        }
    }

    /// The driver has ended. Normally everything was told already. After a panic something can be left, and nobody may
    /// wait for it for ever.
    pub(crate) fn end(&mut self, cause: Cause) {
        for (_, dial) in self.dials.drain() {
            dial.finish(Err(None));
        }
        for line in self.connections.values_mut().filter(|line| line.ended.is_none()) {
            line.ended = Some(cause);
            line.news.notify_waiters();
            for lane in line.streams.values_mut().filter(|lane| lane.ended.is_none()) {
                // How many messages have no confirmation is not known any more, and it must not be too low.
                lane.ended = Some((Ended::Connection(cause), usize::MAX));
                lane.news.notify_waiters();
                lane.messages.notify_waiters();
            }
        }
        self.news.notify_waiters();
    }
}

impl Line {
    /// The peer does not ask for this stream any more.
    fn answered(&mut self, number: u16) {
        self.asked.retain(|(n, _, _)| *n != number);
        self.open_requests.remove(&number);
    }

    fn on_stream(&mut self, connection: ConnectionId, number: u16, event: StreamEvent, core: &mut Core, now: u64) {
        match event {
            StreamEvent::Asked { qos } => {
                self.serial += 1;
                self.open_requests.insert(number, self.serial);
                self.asked.push_back((number, qos, self.serial));
                self.news.notify_waiters();
                return;
            }
            StreamEvent::Withdrawn => {
                self.answered(number);
                return;
            }
            _ => {}
        }
        let Some(lane) = self.streams.get_mut(&number) else { return };
        match event {
            StreamEvent::Opened => lane.open = true,
            StreamEvent::Readable if lane.left => while core.recv(now, connection, number).is_some() {},
            StreamEvent::Ended { end, unconfirmed } => {
                lane.ended = Some((end, unconfirmed));
                if lane.left {
                    self.streams.remove(&number);
                    return;
                }
            }
            _ => {}
        }
        if event != StreamEvent::Readable {
            lane.news.notify_waiters();
        }
        if matches!(event, StreamEvent::Readable | StreamEvent::Ended { .. }) {
            lane.messages.notify_waiters();
        }
    }
}

fn routes(state: &mut State) -> &mut Routes {
    state.routes.as_mut().expect("a Socket has routes")
}

/// Asks again and again until there is an answer, and sleeps between until `news` comes. If `ask` made something to
/// send, it has to call [`Shared::wake`].
async fn wait<R>(shared: &Shared, news: &Notify, mut ask: impl FnMut(&mut State, u64) -> Option<R>) -> R {
    loop {
        let mut next = pin!(news.notified());
        next.as_mut().enable();
        if let Some(r) = shared.look(&mut ask) {
            return r;
        }
        next.await;
    }
}

/// Why [`Socket::connect`] gave no connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// The peer refused.
    Refused(Reason),
    /// The peer did not answer in [`Config::connect_timeout`], or the transport failed.
    NoAnswer,
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::Refused(reason) => write!(f, "the peer refused the connection: {reason:?}"),
            ConnectError::NoAnswer => f.write_str("the peer did not answer"),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Why there is no stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// The call was wrong at this moment.
    Rejected(StreamError),
    /// The stream ended before it was open, for example because the peer refused it.
    Ended(Ended),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Rejected(e) => write!(f, "the stream cannot be opened: {e:?}"),
            OpenError::Ended(end) => write!(f, "the stream ended before it was open: {end:?}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// All connections of one transport. Clones are the same socket.
///
/// When every value that came from it is dropped, the connections end at once. [`Socket::close`] delivers first.
#[derive(Clone)]
pub struct Socket {
    owner: Arc<Owner>,
}

impl fmt::Debug for Socket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Socket").finish_non_exhaustive()
    }
}

/// Takes back a [`Socket::connect`] whose future was dropped.
struct DialGuard<'a> {
    shared: &'a Shared,
    address: SocketAddr,
    dial: Arc<Dial>,
    /// The result was taken.
    done: bool,
}

impl Drop for DialGuard<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.shared.call(|state, now| match self.dial.result.get() {
            None => {
                if self.dial.waiting.fetch_sub(1, Ordering::Relaxed) == 1 {
                    routes(state).dials.remove(&self.address);
                    state.core.cancel(self.address);
                }
            }
            Some(Ok(connection)) => {
                Connection::line(state, *connection).users -= 1;
                leave(state, *connection, now);
            }
            Some(Err(_)) => {}
        });
    }
}

/// Closes a connection that nobody uses.
fn leave(state: &mut State, connection: ConnectionId, now: u64) {
    let routes = state.routes.as_mut().expect("a Socket has routes");
    let Some(line) = routes.connections.get(&connection) else { return };
    if line.users > 0 {
        return;
    }
    if line.ended.is_some() {
        routes.connections.remove(&connection);
        state.core.release(now, connection);
    } else {
        state.core.close(now, connection);
    }
}

impl Socket {
    /// Starts to use a transport, see [`crate::endpoint::start`].
    pub fn start<T: Transport>(transport: T, config: &Config) -> io::Result<Self> {
        Ok(Socket { owner: drive(transport, config, Some(Routes::default()))? })
    }

    /// The caller has counted it as a user.
    fn connection(&self, state: &mut State, id: ConnectionId) -> Connection {
        let line = Connection::line(state, id);
        let (address, news) = (line.address, Arc::clone(&line.news));
        Connection { owner: Arc::clone(&self.owner), id, address, news }
    }

    /// Connects to `address`. If there is a connection already, this is another value for it. If one closes just now,
    /// this waits for its end first. Dropping the future gives up.
    pub async fn connect(&self, address: SocketAddr) -> Result<Connection, ConnectError> {
        let address = canonical(address);
        let shared = &*self.owner.0;
        let dial = shared.call(|state, now| {
            if state.ended || state.stop {
                return None;
            }
            let dial = Arc::clone(routes(state).dials.entry(address).or_default());
            dial.waiting.fetch_add(1, Ordering::Relaxed);
            state.connect(now, address);
            Some(dial)
        });
        let Some(dial) = dial else { return Err(ConnectError::NoAnswer) };
        let mut guard = DialGuard { shared, address, dial: Arc::clone(&dial), done: false };
        let r =
            wait(shared, &dial.news, |state, _| Some(dial.result.get()?.map(|id| self.connection(state, id)))).await;
        guard.done = true;
        r.map_err(|reason| reason.map_or(ConnectError::NoAnswer, ConnectError::Refused))
    }

    /// Waits for the next connection that a peer made. `None` when no more can come, after [`Socket::shutdown`] or an
    /// error of the transport.
    ///
    /// A program that never calls this sets [`Config::accept`] to `false`. Otherwise peers can connect, and nobody answers
    /// them.
    pub async fn accept(&self) -> Option<Connection> {
        let shared = &*self.owner.0;
        let news = Arc::clone(&routes(&mut shared.lock()).news);
        wait(shared, &news, |state, _| match routes(state).waiting.pop_front() {
            Some(id) => {
                state.core.take(id);
                Connection::line(state, id).users += 1;
                Some(Some(self.connection(state, id)))
            }
            None => state.ended.then_some(None),
        })
        .await
    }

    /// Connections that take memory: those that live, those that just ended, and those that still have a value.
    pub fn connections(&self) -> usize {
        self.owner.0.lock().core.connections()
    }

    /// The error of the transport that ended everything.
    pub fn error(&self) -> Option<io::Error> {
        self.owner.0.error()
    }

    /// Closes every connection like [`Connection::close`], and then the socket.
    pub async fn close(&self) {
        let shared = &*self.owner.0;
        let news = Arc::clone(&routes(&mut shared.lock()).news);
        wait(shared, &news, |state, now| {
            let mut alive = false;
            let ids: Vec<_> = routes(state).connections.iter().filter(|c| c.1.ended.is_none()).map(|c| *c.0).collect();
            for id in ids {
                state.core.close(now, id);
                alive = true;
            }
            shared.wake();
            (!alive || state.ended).then_some(())
        })
        .await;
        shared.shutdown().await;
    }

    /// Ends every connection at once, tells the peers, and waits until the transport is dropped.
    pub async fn shutdown(&self) {
        self.owner.0.shutdown().await;
    }
}

/// A connection to a peer. Clones are the same connection.
///
/// When every clone and every [`Stream`] of it is dropped, it closes like with [`Connection::close`], but nobody waits
/// for that.
pub struct Connection {
    owner: Arc<Owner>,
    id: ConnectionId,
    address: SocketAddr,
    news: Arc<Notify>,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection").field("id", &self.id).field("address", &self.address).finish_non_exhaustive()
    }
}

impl Clone for Connection {
    fn clone(&self) -> Self {
        Connection::line(&mut self.owner.0.lock(), self.id).users += 1;
        Connection { owner: Arc::clone(&self.owner), id: self.id, address: self.address, news: Arc::clone(&self.news) }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.owner.0.call(|state, now| {
            Connection::line(state, self.id).users -= 1;
            leave(state, self.id, now);
        });
    }
}

impl Connection {
    fn line(state: &mut State, id: ConnectionId) -> &mut Line {
        routes(state).connections.get_mut(&id).expect("it stays as long as it has users")
    }

    /// Names this connection.
    pub fn id(&self) -> ConnectionId {
        self.id
    }

    /// The address of the peer.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Round trip time, packets and bytes since the connection began, also after its end.
    pub fn statistics(&self) -> Statistics {
        self.owner.0.lock().core.statistics(self.id).unwrap_or_default()
    }

    /// Adds a stream that has a [`Stream`] from now on.
    fn stream(&self, state: &mut State, number: u16, open: bool) -> Stream {
        let line = Connection::line(state, self.id);
        line.answered(number);
        line.users += 1;
        let (news, messages) = (Arc::<Notify>::default(), Arc::<Notify>::default());
        let lane = Lane { open, ended: None, left: false, news: Arc::clone(&news), messages: Arc::clone(&messages) };
        line.streams.insert(number, lane);
        let connection = Connection {
            owner: Arc::clone(&self.owner),
            id: self.id,
            address: self.address,
            news: Arc::clone(&self.news),
        };
        Stream { connection, number, news, messages }
    }

    /// Opens stream `number`, or joins the peer if it asked for the same, and waits until it is open. Both sides open
    /// the same number with the same `qos`, or one of them opens it and the other takes it from
    /// [`Connection::accept`]. Dropping the future gives up.
    pub async fn open(&self, number: u16, qos: Qos, config: &StreamConfig) -> Result<Stream, OpenError> {
        let shared = &*self.owner.0;
        let stream = shared
            .call(|state, now| {
                if Connection::line(state, self.id).streams.contains_key(&number) {
                    return Err(StreamError::NumberBusy);
                }
                state.core.open(now, self.id, number, qos, config)?;
                Ok(self.stream(state, number, false))
            })
            .map_err(OpenError::Rejected)?;
        let r = wait(shared, &stream.news, |state, _| {
            let lane = stream.lane(state);
            match lane.ended {
                Some((end, _)) if !lane.open => Some(Err(OpenError::Ended(end))),
                _ => lane.open.then_some(Ok(())),
            }
        })
        .await;
        r.map(|()| stream)
    }

    /// Waits for the next stream that the peer opened. `None` when the connection has ended.
    pub async fn accept(&self) -> Option<Request> {
        wait(&self.owner.0, &self.news, |state, _| {
            let line = Connection::line(state, self.id);
            match line.asked.pop_front() {
                Some(request) => {
                    line.users += 1;
                    Some(Some(request))
                }
                None => line.ended.map(|_| None),
            }
        })
        .await
        .map(|(number, qos, serial)| {
            // It was counted above, under the lock.
            let connection = Connection {
                owner: Arc::clone(&self.owner),
                id: self.id,
                address: self.address,
                news: Arc::clone(&self.news),
            };
            Request { connection, number, qos, serial, answered: false }
        })
    }

    /// Accepts no new messages or streams, delivers what is queued in both directions, and waits for the end.
    pub async fn close(&self) -> Cause {
        self.owner.0.call(|state, now| state.core.close(now, self.id));
        self.closed().await
    }

    /// Ends the connection at once.
    pub fn abort(&self) {
        self.owner.0.call(|state, now| state.core.abort(now, self.id));
    }

    /// Waits for the end of the connection.
    pub async fn closed(&self) -> Cause {
        wait(&self.owner.0, &self.news, |state, _| Connection::line(state, self.id).ended).await
    }
}

/// A stream that the peer wants to open. Dropping it refuses the stream.
#[derive(Debug)]
pub struct Request {
    connection: Connection,
    number: u16,
    qos: Qos,
    serial: u64,
    answered: bool,
}

impl Request {
    /// The number of the stream.
    pub fn number(&self) -> u16 {
        self.number
    }

    /// How the messages of both directions are delivered.
    pub fn qos(&self) -> Qos {
        self.qos
    }

    /// Accepts it. The error is `NothingWaits` if the peer changed its mind or [`Connection::open`] was faster. It is
    /// `NumberBusy`, and the peer is refused, if an older [`Stream`] with this number was not dropped yet.
    pub fn accept(mut self, config: &StreamConfig) -> Result<Stream, StreamError> {
        self.answered = true;
        let connection = &self.connection;
        connection.owner.0.call(|state, now| {
            if !self.is_open(state) {
                return Err(StreamError::NothingWaits);
            }
            let line = Connection::line(state, connection.id);
            if line.streams.contains_key(&self.number) {
                line.answered(self.number);
                state.core.refuse(now, connection.id, self.number, Reason::Busy);
                return Err(StreamError::NumberBusy);
            }
            state.core.accept(now, connection.id, self.number, config)?;
            Ok(connection.stream(state, self.number, true))
        })
    }

    /// Turns it down.
    pub fn refuse(mut self, reason: Reason) {
        self.answer(reason);
    }

    /// The peer still waits for an answer to this one.
    fn is_open(&self, state: &mut State) -> bool {
        Connection::line(state, self.connection.id).open_requests.get(&self.number) == Some(&self.serial)
    }

    fn answer(&mut self, reason: Reason) {
        if !std::mem::replace(&mut self.answered, true) {
            self.connection.owner.0.call(|state, now| {
                if self.is_open(state) {
                    Connection::line(state, self.connection.id).answered(self.number);
                    state.core.refuse(now, self.connection.id, self.number, reason);
                }
            });
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.answer(Reason::Refused);
    }
}

/// A stream of messages in both directions. One task can send while another receives.
///
/// Dropping it accepts no new messages, still delivers those that were sent, and throws away what arrives. The number is
/// free again when the stream has ended.
pub struct Stream {
    connection: Connection,
    number: u16,
    news: Arc<Notify>,
    messages: Arc<Notify>,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream").field("connection", &self.connection.id).field("number", &self.number).finish()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared().call(|state, now| {
            let lane = self.lane(state);
            lane.left = true;
            if lane.ended.is_some() {
                Connection::line(state, self.connection.id).streams.remove(&self.number);
            } else {
                state.core.close_stream(now, self.connection.id, self.number);
            }
            while state.core.recv(now, self.connection.id, self.number).is_some() {}
        });
    }
}

impl Stream {
    fn shared(&self) -> &Shared {
        &self.connection.owner.0
    }

    fn lane<'a>(&self, state: &'a mut State) -> &'a mut Lane {
        let line = Connection::line(state, self.connection.id);
        line.streams.get_mut(&self.number).expect("it stays as long as there is a Stream")
    }

    /// The number of the stream.
    pub fn number(&self) -> u16 {
        self.number
    }

    /// The connection of the stream.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Queues a message and waits while there is no room. The error is never `Full`, and the message comes back with it.
    /// Dropping the future sends nothing.
    pub async fn send(&self, message: impl Into<Payload>) -> Result<(), (SendError, Payload)> {
        let mut message = Some(message.into());
        wait(self.shared(), &self.news, |state, now| {
            let m = message.take()?;
            match state.core.send(now, self.connection.id, self.number, m) {
                Err((SendError::Full, m)) => {
                    message = Some(m);
                    None
                }
                r => {
                    self.shared().wake();
                    Some(r)
                }
            }
        })
        .await
    }

    /// Queues a message, or gives it back.
    pub fn try_send(&self, message: impl Into<Payload>) -> Result<(), (SendError, Payload)> {
        let message = message.into();
        self.shared().call(|state, now| state.core.send(now, self.connection.id, self.number, message))
    }

    /// Waits for the next message. `None` when the stream has ended and every message was taken. Dropping the future
    /// loses nothing.
    pub async fn recv(&self) -> Option<Vec<u8>> {
        loop {
            let mut next = pin!(self.messages.notified());
            next.as_mut().enable();
            if let Some(m) = self.try_recv() {
                return Some(m);
            }
            if self.lane(&mut self.shared().lock()).ended.is_some() {
                // A message can have come between the two looks.
                return self.try_recv();
            }
            next.await;
        }
    }

    /// The next message if there is one.
    pub fn try_recv(&self) -> Option<Vec<u8>> {
        self.shared().recv(self.connection.id, self.number)
    }

    /// Accepts no new messages, delivers what is queued in both directions, and waits for the end. Somebody has to take
    /// the messages that still arrive.
    pub async fn close(&self) -> Ended {
        self.shared().call(|state, now| state.core.close_stream(now, self.connection.id, self.number));
        self.closed().await.0
    }

    /// Ends the stream at once.
    pub fn reset(&self) {
        self.shared().call(|state, now| state.core.reset_stream(now, self.connection.id, self.number));
    }

    /// Waits for the end of the stream. The number says how many messages of this side have no confirmation that they
    /// arrived.
    pub async fn closed(&self) -> (Ended, usize) {
        wait(self.shared(), &self.news, |state, _| self.lane(state).ended).await
    }

    /// Drops the messages that no packet took yet, for example because the link is broken and they will be too old when
    /// it works again. Without effect in the reliable modes.
    pub fn drop_waiting(&self) {
        self.shared().call(|state, now| state.core.drop_waiting(now, self.connection.id, self.number));
    }

    /// Changes the priority of the messages of this side.
    pub fn set_level(&self, level: Level) {
        self.shared().call(|state, _| state.core.set_level(self.connection.id, self.number, level));
    }

    /// Changes the most bytes per second for the messages of this side.
    pub fn set_rate(&self, rate: Option<NonZeroU64>) {
        self.shared().call(|state, now| state.core.set_rate(now, self.connection.id, self.number, rate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryNetwork;
    use std::time::Duration;
    use tokio::time::timeout;

    /// As if the core had panicked and told nothing about the end.
    #[tokio::test(start_paused = true)]
    async fn the_end_of_the_routes_wakes_everybody() {
        let net = MemoryNetwork::new(1);
        let address = |n| SocketAddr::from(([10, 0, 0, 1], n));
        let [a, b] = [1, 2].map(|n| Socket::start(net.endpoint(address(n)), &Config::default()).unwrap());
        let (x, y) = tokio::join!(a.connect(address(2)), b.accept());
        let (x, y) = (x.unwrap(), y.unwrap());
        let config = StreamConfig { buffer: 1, ..StreamConfig::default() };
        let (s, _t) = tokio::join!(x.open(1, Qos::ReliableOrdered, &config), async {
            y.accept().await.unwrap().accept(&config).unwrap()
        });
        let s = s.unwrap();
        let all = async {
            tokio::join!(
                a.connect(address(3)),
                x.open(2, Qos::ReliableOrdered, &config),
                x.accept(),
                x.closed(),
                s.recv(),
                s.closed(),
                async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    routes(&mut a.owner.0.lock()).end(Cause::SocketError);
                }
            )
        };
        let (dial, open, request, end, message, closed, ()) = timeout(Duration::from_secs(1), all).await.unwrap();
        assert_eq!(dial.unwrap_err(), ConnectError::NoAnswer);
        assert_eq!(open.unwrap_err(), OpenError::Ended(Ended::Connection(Cause::SocketError)));
        assert!(request.is_none() && message.is_none());
        assert_eq!((end, closed.0), (Cause::SocketError, Ended::Connection(Cause::SocketError)));
    }
}
