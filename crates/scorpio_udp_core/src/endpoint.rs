//! All connections of one socket: the entry to this crate.
//!
//! An [`Endpoint`] sees only datagrams, addresses, time and what the application asks for. It owns no socket and no
//! clock. After every call the owner
//!
//! 1. sends what [`Endpoint::transmit`] gives until it gives nothing,
//! 2. takes the events from [`Endpoint::event`] until there are none,
//! 3. sleeps until [`Endpoint::deadline`] and then calls [`Endpoint::on_timer`], after which all of this starts again.
//!
//! Time is in microseconds from any fixed start and never goes back.

use crate::connection::Cause;
use crate::handshake::{check_params, Confirmed, Connect, Due, Handshake, Offer, Owner};
use crate::scheduler::Level;
use crate::send::{Payload, SendError};
use crate::session::{Session, SessionConfig};
use crate::stream::Timeouts;
#[cfg(verus_only)]
use crate::time::after_spec;
use crate::time::{after, earlier, Cooldown, MS, SECOND};
use crate::wire::{Control, DataWriter, Frame, Packet, Params, Qos, Reason};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use vstd::prelude::*;

pub use crate::channel::{StreamConfig, StreamEvent};
pub use crate::session::{Statistics, StreamError};

verus! {

/// Settings of an endpoint. Times are in microseconds if the name says nothing else.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// What the peers learn: the largest datagram, the longest wait before an ACK, and the idle timeout.
    pub params: Params,
    /// Peers may connect. Without this only [`Endpoint::connect`] makes connections.
    pub accept: bool,
    /// When `connect` gives up. `None`: never.
    pub connect_timeout: Option<u64>,
    /// How long an answered INIT is remembered.
    pub half_open_timeout: u64,
    /// How long the peer may leave the opening of a stream without an answer.
    pub open_timeout: u64,
    /// How long the peer may do nothing while a stream or a connection closes.
    pub close_timeout: u64,
    /// Round trip time before the first sample.
    pub initial_rtt: u64,
    /// Most bytes per second to one peer.
    pub max_rate: Option<NonZeroU64>,
    /// Bytes that the link adds to each datagram, for `max_rate`.
    pub overhead: usize,
    /// Connections and half open ones together.
    pub max_connections: usize,
    /// Peers whose INIT was answered and who sent nothing since.
    pub max_half_open: usize,
    /// Connections that the application did not take yet.
    pub max_waiting_connections: usize,
    /// Streams of one connection that the application did not answer yet.
    pub max_waiting_streams: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            params: Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms: 5000 },
            accept: true,
            connect_timeout: Some(5 * SECOND),
            half_open_timeout: 5 * SECOND,
            open_timeout: 5 * SECOND,
            close_timeout: 5 * SECOND,
            initial_rtt: 100 * MS,
            max_rate: None,
            overhead: 0,
            max_connections: 64,
            max_half_open: 64,
            max_waiting_connections: 64,
            max_waiting_streams: 1024,
        }
    }
}

/// Random numbers for a new connection. A number that nobody can guess keeps stray and forged packets out.
#[derive(Clone, Copy, Debug)]
pub struct Random {
    /// Not 0.
    pub tag: u32,
    /// Not 0.
    pub nonce: u64,
}

/// Names a connection of an endpoint. It is never used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u64);

/// What the application must know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<A> {
    /// A connection is there. The application answers with [`Endpoint::take`].
    Connected {
        /// The peer.
        address: A,
        /// The connection.
        connection: ConnectionId,
        /// It is the result of [`Endpoint::connect`].
        awaited: bool,
    },
    /// [`Endpoint::connect`] gave up.
    ConnectFailed {
        /// The peer.
        address: A,
        /// Why the peer refused, or `None` if it never answered. A refusal is told only
        /// when `connect_timeout` is over, because the peer may accept a moment later (section 5.2).
        reason: Option<Reason>,
    },
    /// The connection ended, and with it all its streams. Messages that arrived can be read until
    /// [`Endpoint::release`].
    ///
    /// A stream that the peer asked for and that was not answered is gone too, and nothing else tells so.
    ///
    /// Before this, every stream that was not over has told its own [`StreamEvent::Ended`] with the same cause. When the
    /// peer closes the connection, it closes the streams first, so they end with [`End::Closed`](crate::stream::End) while
    /// the connection still lives for a moment.
    Ended {
        /// The connection.
        connection: ConnectionId,
        /// Why.
        cause: Cause,
    },
    /// Something happened to a stream.
    Stream {
        /// The connection.
        connection: ConnectionId,
        /// Number of the stream.
        stream: u16,
        /// What.
        event: StreamEvent,
    },
}

/// What is known about a peer address besides its connections.
struct Peer<A> {
    address: A,
    handshake: Handshake,
    /// A `connect` that waits until the old connection has closed, and when it was called.
    later: Option<(Random, u64)>,
}

struct Held<A> {
    id: ConnectionId,
    address: A,
    own_tag: u32,
    session: Session,
    /// The application did not take it yet.
    waiting: bool,
    /// The application does not need it any more.
    released: bool,
}

/// A packet that belongs to no connection.
enum Answer {
    Control(Control),
    Close { tag: u32, reason: Reason },
}

/// See the module. `A` is the address of a peer.
pub struct Endpoint<A> {
    config: Config,
    peers: Vec<Peer<A>>,
    held: Vec<Held<A>>,
    /// The connection that sends next.
    turn: usize,
    next_id: u64,
    answers: VecDeque<(A, Answer)>,
    /// Addresses that got a GONE a moment ago.
    gone: VecDeque<(A, u64)>,
    events: VecDeque<Event<A>>,
    dropped: u64,
}

/// Answers that wait to be sent. More are dropped, the peers ask again.
const MAX_ANSWERS: usize = 1024;

/// Addresses that are remembered for the limit of GONE. While all are in use, no other address gets a GONE.
const MAX_GONE: usize = 64;

impl<A: Copy + PartialEq> Endpoint<A> {
    /// Holds after `new` and after every method.
    pub closed spec fn wf(self) -> bool {
        &&& forall|i: int| 0 <= i < self.peers@.len() ==> (#[trigger] self.peers@[i]).handshake.wf()
        &&& forall|i: int| 0 <= i < self.held@.len() ==> (#[trigger] self.held@[i]).session.wf()
    }

    /// `None` if a value of [`Config::params`] is outside the ranges of spec section 10.
    pub fn new(config: &Config) -> (r: Option<Self>)
        ensures r matches Some(e) ==> e.wf(),
    {
        if !check_params(&config.params) {
            return None;
        }
        Some(Endpoint {
            config: *config,
            peers: Vec::new(),
            held: Vec::new(),
            turn: 0,
            next_id: 1,
            answers: VecDeque::new(),
            gone: VecDeque::new(),
            events: VecDeque::new(),
            dropped: 0,
        })
    }

    // ---- Connections ----

    /// Wants a connection to `address`. The answer is [`Event::Connected`] or [`Event::ConnectFailed`]. If there is one
    /// already, that is the answer, with the same id. If it closes just now, the new one comes after it, as long as
    /// connect_timeout allows.
    ///
    /// `false` if a random number is 0 or in use, then nothing happened.
    pub fn connect(&mut self, now: u64, address: A, random: Random) -> (r: bool)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if random.tag == 0 || random.nonce == 0 || self.uses_tag(random.tag) {
            return false;
        }
        let i = match self.find_peer(&address) {
            Some(i) => i,
            None => {
                self.peers.push(Peer { address, handshake: Handshake::new(), later: None });
                self.peers.len() - 1
            }
        };
        if let Some(link) = self.peers[i].handshake.link() {
            if let Some(k) = self.find_tag(link.own_tag) {
                if self.held[k].session.is_connected() {
                    self.held[k].waiting = false;
                    self.events.push_back(Event::Connected { address, connection: self.held[k].id, awaited: true });
                } else if self.peers[i].later.is_none() {
                    self.peers[i].later = Some((random, now));
                }
                return true;
            }
        }
        self.dial(now, i, random, now);
        true
    }

    /// `since`: when the application asked for it.
    fn dial(&mut self, now: u64, i: usize, random: Random, since: u64)
        requires old(self).wf(), i < old(self).peers@.len(),
        ensures final(self).wf(), final(self).peers@.len() == old(self).peers@.len(), final(self).held == old(self).held,
    {
        let mut config = handshake_config(&self.config);
        if let Some(wait) = config.connect_timeout {
            config.connect_timeout = Some(wait.saturating_sub(now.saturating_sub(since)));
        }
        let address = self.peers[i].address;
        if let Connect::Send(packet) = self.peers[i].handshake.connect(random.nonce, random.tag, &config, now) {
            self.answer(address, Answer::Control(packet));
        }
    }

    /// The application does not want the result of `connect` any more.
    pub fn cancel(&mut self, address: A)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find_peer(&address) {
            self.peers[i].later = None;
            self.peers[i].handshake.cancel();
            self.tidy_peer(i);
        }
    }

    /// The application knows about the connection. Only so many may wait for this.
    pub fn take(&mut self, connection: ConnectionId)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].waiting = false;
        }
    }

    /// Accepts no new messages or streams, delivers what is queued in both directions, and ends the connection.
    pub fn close(&mut self, now: u64, connection: ConnectionId)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.close(now);
            self.collect(k, now);
        }
    }

    /// Ends the connection at once.
    pub fn abort(&mut self, now: u64, connection: ConnectionId)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.end(now, connection, Cause::Closed);
    }

    /// From now on no peer can connect, as with `accept: false` in [`Config`]. One whose connection is not complete yet
    /// is turned away too, also when this side dials it at the same time. Call [`Endpoint::end_all`] next, or such a
    /// `connect` can take a second longer.
    pub fn stop_accepting(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.config.accept = false;
        let mut i = self.peers.len();
        while i > 0
            invariant self.wf(), i <= self.peers.len(),
            decreases i,
        {
            i -= 1;
            self.peers[i].handshake.forget_half_open();
            self.tidy_peer(i);
        }
    }

    /// Ends every connection at once, also those that are only wanted. `cause` is Closed, or SocketError if the socket
    /// failed.
    pub fn end_all(&mut self, now: u64, cause: Cause)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut i = self.peers.len();
        while i > 0
            invariant self.wf(), i <= self.peers.len(),
            decreases i,
        {
            i -= 1;
            let address = self.peers[i].address;
            let waited = self.peers[i].later.take().is_some();
            if self.peers[i].handshake.cancel() || waited {
                self.events.push_back(Event::ConnectFailed { address, reason: None });
            }
            self.tidy_peer(i);
        }
        self.answers.clear();
        let mut k = 0;
        while k < self.held.len()
            invariant self.wf(),
            decreases self.held.len() - k,
        {
            self.held[k].session.end(now, cause);
            self.collect(k, now);
            k += 1;
        }
    }

    fn end(&mut self, now: u64, connection: ConnectionId, cause: Cause)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.end(now, cause);
            self.collect(k, now);
        }
    }

    /// The application needs nothing of this connection any more. If it lives, this ends it like [`Endpoint::abort`].
    pub fn release(&mut self, now: u64, connection: ConnectionId)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.end(now, connection, Cause::Closed);
        if let Some(k) = self.find(connection) {
            self.held[k].released = true;
            self.held[k].waiting = false;
        }
        self.tidy_held();
    }

    /// The next event.
    pub fn event(&mut self) -> (r: Option<Event<A>>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.events.pop_front()
    }

    /// Connections that take memory: those that live, those that repeat their CLOSE, and those not released.
    pub fn connections(&self) -> usize {
        self.held.len()
    }

    /// Datagrams that were dropped because they made no sense here.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// What happened on a connection since it began, also after its end. `None` when it was released.
    pub fn statistics(&self, connection: ConnectionId) -> Option<Statistics>
        requires self.wf(),
    {
        let k = self.find(connection)?;
        Some(self.held[k].session.statistics())
    }

    // ---- Streams ----

    /// Opens stream `number`, or joins the peer if it asked for the same. The answer is an event.
    pub fn open(&mut self, now: u64, connection: ConnectionId, number: u16, qos: Qos, config: &StreamConfig)
        -> (r: Result<(), StreamError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(k) = self.find(connection) else { return Err(StreamError::NotConnected) };
        let r = self.held[k].session.open(now, number, qos, config);
        self.collect(k, now);
        r
    }

    /// Accepts the stream that the peer asked for. It is open at once.
    pub fn accept(&mut self, now: u64, connection: ConnectionId, number: u16, config: &StreamConfig)
        -> (r: Result<(), StreamError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(k) = self.find(connection) else { return Err(StreamError::NotConnected) };
        let r = self.held[k].session.accept(now, number, config);
        self.collect(k, now);
        r
    }

    /// Turns down the stream that the peer asked for. Without one it does nothing.
    pub fn refuse(&mut self, now: u64, connection: ConnectionId, number: u16, reason: Reason)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.refuse(now, number, reason);
            self.collect(k, now);
        }
    }

    /// Queues a message, or gives it back.
    pub fn send(&mut self, now: u64, connection: ConnectionId, number: u16, message: Payload)
        -> (r: Result<(), (SendError, Payload)>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(k) = self.find(connection) else { return Err((SendError::Closed, message)) };
        let r = self.held[k].session.send(now, number, message);
        self.collect(k, now);
        r
    }

    /// The next message. After `None` the event [`StreamEvent::Readable`] says when there is another one.
    pub fn recv(&mut self, now: u64, connection: ConnectionId, number: u16) -> (r: Option<Vec<u8>>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let k = self.find(connection)?;
        let r = self.held[k].session.recv(now, number);
        self.collect(k, now);
        r
    }

    /// After [`Endpoint::recv`]: there is something to send because of it. Without it there is no need to call
    /// [`Endpoint::transmit`] just then.
    pub fn has_control(&self, connection: ConnectionId) -> bool
        requires self.wf(),
    {
        match self.find(connection) { Some(k) => self.held[k].session.has_control(), None => false }
    }

    /// Accepts no new messages on the stream. It ends when everything arrived in both directions.
    pub fn close_stream(&mut self, now: u64, connection: ConnectionId, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.close_stream(now, number);
            self.collect(k, now);
        }
    }

    /// Ends the stream at once.
    pub fn reset_stream(&mut self, now: u64, connection: ConnectionId, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.reset_stream(now, number);
            self.collect(k, now);
        }
    }

    /// Drops the messages that wait on a best-effort stream. Without such a stream it does nothing.
    pub fn drop_waiting(&mut self, now: u64, connection: ConnectionId, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.drop_waiting(now, number);
            self.collect(k, now);
        }
    }

    /// Changes the priority of the messages of this side. Without such a stream it does nothing.
    pub fn set_level(&mut self, connection: ConnectionId, number: u16, level: Level)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.set_level(number, level);
        }
    }

    /// Changes the rate limit of the messages of this side. Without such a stream it does nothing.
    pub fn set_rate(&mut self, now: u64, connection: ConnectionId, number: u16, rate: Option<NonZeroU64>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find(connection) {
            self.held[k].session.set_rate(now, number, rate);
        }
    }

    // ---- Datagrams ----

    /// A datagram arrived. `fresh_tag` is a new random number, for the case that it starts a connection.
    pub fn receive(&mut self, now: u64, from: A, bytes: &[u8], fresh_tag: u32)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if bytes.len() > self.config.params.max_datagram as usize {
            self.drop_one();
            return;
        }
        match Packet::decode(bytes) {
            Err(_) => self.drop_one(),
            Ok(Packet::Control(Control::Init { src_tag, nonce, params })) => {
                self.on_init(now, from, src_tag, nonce, params, fresh_tag);
            }
            Ok(Packet::Control(Control::InitOk { dst_tag, src_tag, nonce, params })) => {
                let Some(i) = self.find_peer(&from) else { self.drop_one(); return };
                match self.peers[i].handshake.on_init_ok(dst_tag, src_tag, nonce, params) {
                    Some(confirmed) => self.confirmed(now, from, &confirmed),
                    None => self.drop_one(),
                }
            }
            Ok(Packet::Control(Control::Reject { dst_tag, nonce, reason })) => {
                let Some(i) = self.find_peer(&from) else { self.drop_one(); return };
                if !self.peers[i].handshake.on_reject(dst_tag, nonce, reason) {
                    self.drop_one();
                }
            }
            Ok(Packet::Control(Control::Gone { tag })) => {
                let Some(i) = self.find_peer(&from) else { self.drop_one(); return };
                let link = self.peers[i].handshake.link();
                if self.peers[i].handshake.on_gone(tag) {
                    if let Some(link) = link {
                        if let Some(k) = self.find_tag(link.own_tag) {
                            self.held[k].session.on_gone();
                            self.collect(k, now);
                        }
                    }
                } else {
                    self.drop_one();
                }
            }
            Ok(Packet::Data { dst_tag, pn, body }) => {
                match body.check() {
                    Ok(frames) => {
                        if let Some(i) = self.find_peer(&from) {
                            if let Owner::New(confirmed) = self.peers[i].handshake.on_data(dst_tag) {
                                self.confirmed(now, from, &confirmed);
                            }
                        }
                        match self.find_tag(dst_tag) {
                            Some(k) if self.held[k].address == from => {
                                self.held[k].session.receive(now, pn, frames, bytes.len());
                                self.collect(k, now);
                                if self.held[k].released && self.held[k].session.is_forgotten() {
                                    self.held.remove(k);
                                }
                            }
                            _ => self.on_unknown(now, from, dst_tag),
                        }
                    }
                    Err(e) if e.is_cut() => self.on_cut_data(now, from, dst_tag, bytes.len()),
                    Err(_) => self.on_bad_data(now, from, dst_tag),
                }
            }
        }
    }

    fn on_init(&mut self, now: u64, from: A, src_tag: u32, nonce: u64, params: Params, fresh_tag: u32)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let config = handshake_config(&self.config);
        let offer = self.offer(&from, fresh_tag);
        let i = match self.find_peer(&from) {
            Some(i) => i,
            None => {
                self.peers.push(Peer { address: from, handshake: Handshake::new(), later: None });
                self.peers.len() - 1
            }
        };
        match self.peers[i].handshake.on_init(src_tag, nonce, params, offer, fresh_tag, &config, now) {
            Some(packet) => self.answer(from, Answer::Control(packet)),
            None => self.drop_one(),
        }
        self.tidy_peer(i);
    }

    /// Whether a new connection from this address is welcome.
    fn offer(&self, from: &A, fresh_tag: u32) -> Offer
        requires self.wf(),
    {
        if fresh_tag == 0 || self.uses_tag(fresh_tag) {
            return Offer::Silent;
        }
        if !self.config.accept {
            return Offer::No(Reason::NotAccepting);
        }
        let mut half: usize = 0;
        let mut i = 0;
        while i < self.peers.len()
            invariant self.wf(),
            decreases self.peers.len() - i,
        {
            half = half.saturating_add(self.peers[i].handshake.half_open());
            i += 1;
        }
        if half >= self.config.max_half_open {
            return Offer::Silent;
        }
        let mut all = half;
        let mut waiting: usize = 0;
        let mut known = false;
        let mut k = 0;
        while k < self.held.len()
            decreases self.held.len() - k,
        {
            let h = &self.held[k];
            if h.session.is_alive() {
                all = all.saturating_add(1);
                known = known || h.address == *from;
            }
            if h.waiting {
                waiting = waiting.saturating_add(1);
            }
            k += 1;
        }
        // A new connection to the same peer replaces the old one, so it needs no place.
        if waiting >= self.config.max_waiting_connections || all >= self.config.max_connections && !known {
            Offer::No(Reason::Busy)
        } else {
            Offer::Yes
        }
    }

    fn confirmed(&mut self, now: u64, address: A, confirmed: &Confirmed)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut awaited = confirmed.awaited;
        if let Some(i) = self.find_peer(&address) {
            // The peer was faster than a `connect` that waits for the end of the old connection.
            awaited = self.peers[i].later.take().is_some() || awaited;
        }
        if let Some(old) = confirmed.replaced {
            if let Some(k) = self.find_tag(old.own_tag) {
                self.held[k].session.end(now, Cause::Replaced);
                self.collect(k, now);
            }
        }
        let id = ConnectionId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let c = &self.config;
        let config = SessionConfig {
            params: c.params,
            timeouts: Timeouts { open: c.open_timeout, close: c.close_timeout },
            close_timeout: c.close_timeout,
            initial_rtt: c.initial_rtt,
            max_rate: c.max_rate,
            overhead: c.overhead,
            max_waiting_streams: c.max_waiting_streams,
        };
        self.held.push(Held {
            id,
            address,
            own_tag: confirmed.link.own_tag,
            session: Session::new(&config, &confirmed.link, now),
            waiting: !awaited,
            released: false,
        });
        self.events.push_back(Event::Connected { address, connection: id, awaited });
    }

    /// DATA with a tag that belongs to no connection of this address.
    fn on_unknown(&mut self, now: u64, from: A, tag: u32)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.drop_one();
        if self.uses_tag(tag) {
            return;
        }
        // At most one GONE per address in this time.
        while let Some((address, at)) = self.gone.pop_front()
            invariant self.wf(),
            decreases self.gone.len(),
        {
            if after(at, Cooldown::WAIT) > now {
                self.gone.push_front((address, at));
                break;
            }
        }
        let mut i = 0;
        while i < self.gone.len()
            invariant self.wf(),
            decreases self.gone.len() - i,
        {
            if self.gone[i].0 == from {
                return;
            }
            i += 1;
        }
        if self.gone.len() < MAX_GONE {
            self.gone.push_back((from, now));
            self.answer(from, Answer::Control(Control::Gone { tag }));
        }
    }

    /// DATA that lacks its end, because of a fault of a network card or its driver. It is as good as lost: nothing in it
    /// has an effect and nobody acknowledges it, so the peer sends again what still matters.
    fn on_cut_data(&mut self, now: u64, from: A, tag: u32, size: usize)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(k) = self.find_tag(tag) {
            if self.held[k].address == from {
                self.held[k].session.on_cut(size);
            }
        }
        // It counts it, and answers with GONE if the tag is not known.
        self.on_unknown(now, from, tag);
    }

    /// DATA that cannot come from a correct peer, not even cut. A peer that knows the tag has a bug, so its connection
    /// ends.
    fn on_bad_data(&mut self, now: u64, from: A, tag: u32)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.drop_one();
        if let Some(k) = self.find_tag(tag) {
            if self.held[k].address == from {
                self.held[k].session.end(now, Cause::ProtocolError);
                self.collect(k, now);
            }
            return;
        }
        if let Some(i) = self.find_peer(&from) {
            if let Some(peer_tag) = self.peers[i].handshake.on_bad_data(tag) {
                self.answer(from, Answer::Close { tag: peer_tag, reason: Reason::ProtocolError });
                self.tidy_peer(i);
                return;
            }
        }
        self.on_unknown(now, from, tag);
    }

    /// Appends the next datagram to `buffer` and says where it goes. `None` if there is nothing to send now.
    pub fn transmit(&mut self, now: u64, buffer: Vec<u8>) -> (r: (Option<A>, Vec<u8>))
        requires old(self).wf(),
        ensures final(self).wf(), r.0 is None ==> r.1@ == buffer@,
    {
        let ghost before = buffer@;
        let mut buffer = buffer;
        while let Some((address, answer)) = self.answers.pop_front()
            invariant self.wf(), buffer@ == before,
            decreases self.answers.len(),
        {
            match answer {
                Answer::Control(packet) => {
                    if packet.encode(&mut buffer).is_ok() {
                        return (Some(address), buffer);
                    }
                }
                Answer::Close { tag, reason } => {
                    if tag != 0 {
                        let Some(mut writer) = DataWriter::new(buffer, 64, tag, 0) else { return (None, Vec::new()) };
                        let _ = writer.push(&Frame::Close { reason });
                        match writer.finish() {
                            Ok(b) => return (Some(address), b),
                            Err(w) => buffer = w.cancel(),
                        }
                    }
                }
            }
        }
        let mut left = self.held.len();
        while left > 0
            invariant self.wf(), left <= self.held.len(), buffer@ == before,
            decreases left,
        {
            left -= 1;
            let k = if self.turn < self.held.len() { self.turn } else { 0 };
            self.turn = k + 1;
            let address = self.held[k].address;
            let (sent, b) = self.held[k].session.transmit(now, buffer);
            buffer = b;
            // Without an ACK of the peer the packet numbers can run out.
            self.collect(k, now);
            if sent {
                return (Some(address), buffer);
            }
        }
        (None, buffer)
    }

    // ---- Time ----

    /// When [`Endpoint::on_timer`] must be called. Valid after `transmit` had nothing more to send.
    pub fn deadline(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures self.in_time(r),
    {
        let mut first: Option<u64> = None;
        let mut i = 0;
        while i < self.peers.len()
            invariant self.wf(), i <= self.peers@.len(), forall|n: int| 0 <= n < i ==> self.peer_in_time(n, first),
            decreases self.peers.len() - i,
        {
            let ghost before = first;
            first = earlier(first, self.peers[i].handshake.deadline());
            first = earlier(first, self.later_deadline(i));
            assert forall|n: int| 0 <= n < i + 1 implies self.peer_in_time(n, first) by {
                if n < i { assert(self.peer_in_time(n, before)); }
            }
            i += 1;
        }
        let mut k = 0;
        while k < self.held.len()
            invariant
                self.wf(), k <= self.held@.len(),
                forall|n: int| 0 <= n < self.peers@.len() ==> self.peer_in_time(n, first),
                forall|n: int| 0 <= n < k ==> (#[trigger] self.held@[n]).session.in_time(first),
            decreases self.held.len() - k,
        {
            let ghost before = first;
            let own = self.held[k].session.deadline();
            first = earlier(first, own);
            proof {
                self.held@[k as int].session.earlier_is_in_time(own, first);
                assert forall|n: int| 0 <= n < k implies (#[trigger] self.held@[n]).session.in_time(first) by {
                    self.held@[n].session.earlier_is_in_time(before, first);
                }
                assert forall|n: int| 0 <= n < self.peers@.len() implies self.peer_in_time(n, first) by {
                    assert(self.peer_in_time(n, before));
                }
            }
            k += 1;
        }
        first
    }

    /// A caller that sleeps until `at` is in time for every attempt to connect and for every connection.
    pub closed spec fn in_time(self, at: Option<u64>) -> bool {
        &&& forall|n: int| 0 <= n < self.peers@.len() ==> self.peer_in_time(n, at)
        &&& forall|n: int| 0 <= n < self.held@.len() ==> (#[trigger] self.held@[n]).session.in_time(at)
    }

    spec fn peer_in_time(self, n: int, at: Option<u64>) -> bool {
        &&& forall|t: u64| #[trigger] self.peers@[n].handshake.due_at(t) ==> at is Some && at->0 <= t
        &&& self.spec_later_deadline(n) matches Some(t) ==> at is Some && at->0 <= t
    }

    spec fn spec_later_deadline(self, n: int) -> Option<u64> {
        match (self.peers@[n].later, self.config.connect_timeout) {
            (Some((_, since)), Some(wait)) => Some(after_spec(since, wait)),
            _ => None,
        }
    }

    /// Does what is due. Calling it too early or too often does no harm.
    pub fn on_timer(&mut self, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let config = handshake_config(&self.config);
        let mut i = self.peers.len();
        while i > 0
            invariant self.wf(), i <= self.peers.len(),
            decreases i,
        {
            i -= 1;
            let address = self.peers[i].address;
            let late = match self.later_deadline(i) { Some(t) => t <= now, None => false };
            if late {
                self.peers[i].later = None;
                self.events.push_back(Event::ConnectFailed { address, reason: None });
            }
            match self.peers[i].handshake.on_timer(&config, now) {
                Some(Due::Send(packet)) => self.answer(address, Answer::Control(packet)),
                Some(Due::Failed(reason)) => self.events.push_back(Event::ConnectFailed { address, reason }),
                None => {}
            }
            self.tidy_peer(i);
        }
        let mut k = 0;
        while k < self.held.len()
            invariant self.wf(),
            decreases self.held.len() - k,
        {
            self.held[k].session.on_timer(now);
            self.collect(k, now);
            k += 1;
        }
        self.tidy_held();
    }

    // ---- Inside ----

    /// When a `connect` fails that waits for the end of the old connection.
    fn later_deadline(&self, i: usize) -> (r: Option<u64>)
        requires self.wf(), i < self.peers@.len(),
        ensures r == self.spec_later_deadline(i as int),
    {
        match (&self.peers[i].later, self.config.connect_timeout) {
            (Some((_, since)), Some(wait)) => Some(after(*since, wait)),
            _ => None,
        }
    }

    /// Takes the events of a connection. If it ended, the peer record learns it, and a `connect` that waited starts.
    fn collect(&mut self, k: usize, now: u64)
        requires old(self).wf(), k < old(self).held@.len(),
        ensures final(self).wf(), final(self).held@.len() == old(self).held@.len(),
    {
        let id = self.held[k].id;
        while let Some((stream, event)) = self.held[k].session.event()
            invariant self.wf(), k < self.held@.len(), self.held@.len() == old(self).held@.len(),
            decreases self.held@[k as int].session.spec_events(),
        {
            self.events.push_back(Event::Stream { connection: id, stream, event });
        }
        let Some(cause) = self.held[k].session.ended() else { return };
        self.events.push_back(Event::Ended { connection: id, cause });
        let address = self.held[k].address;
        let Some(i) = self.find_peer(&address) else { return };
        self.peers[i].handshake.disconnected(self.held[k].own_tag);
        if let Some((random, since)) = self.peers[i].later.take() {
            self.dial(now, i, random, since);
        }
        self.tidy_peer(i);
    }

    fn answer(&mut self, address: A, answer: Answer)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).peers == old(self).peers, final(self).held == old(self).held,
    {
        if self.answers.len() < MAX_ANSWERS {
            self.answers.push_back((address, answer));
        }
    }

    fn drop_one(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).peers == old(self).peers, final(self).held == old(self).held,
    {
        self.dropped = self.dropped.saturating_add(1);
    }

    fn find_peer(&self, address: &A) -> (r: Option<usize>)
        ensures r matches Some(i) ==> i < self.peers@.len(),
    {
        let mut i = 0;
        while i < self.peers.len()
            decreases self.peers.len() - i,
        {
            if self.peers[i].address == *address {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    fn find(&self, id: ConnectionId) -> (r: Option<usize>)
        ensures r matches Some(k) ==> k < self.held@.len() && self.held@[k as int].id.0 == id.0,
    {
        let mut k = 0;
        while k < self.held.len()
            decreases self.held.len() - k,
        {
            if self.held[k].id.0 == id.0 {
                return Some(k);
            }
            k += 1;
        }
        None
    }

    /// The connection whose packets carry this tag.
    fn find_tag(&self, tag: u32) -> (r: Option<usize>)
        requires self.wf(),
        ensures r matches Some(k) ==> k < self.held@.len() && self.held@[k as int].own_tag == tag,
    {
        let mut k = 0;
        while k < self.held.len()
            invariant self.wf(),
            decreases self.held.len() - k,
        {
            if self.held[k].own_tag == tag && !self.held[k].session.is_forgotten() {
                return Some(k);
            }
            k += 1;
        }
        None
    }

    /// Packets with this tag belong to somebody.
    fn uses_tag(&self, tag: u32) -> bool
        requires self.wf(),
    {
        let mut i = 0;
        while i < self.peers.len()
            invariant self.wf(),
            decreases self.peers.len() - i,
        {
            if self.peers[i].handshake.uses_tag(tag) {
                return true;
            }
            i += 1;
        }
        self.find_tag(tag).is_some()
    }

    /// Forgets an address about which nothing is known.
    fn tidy_peer(&mut self, i: usize)
        requires old(self).wf(), i < old(self).peers@.len(),
        ensures
            final(self).wf(), final(self).held == old(self).held, final(self).peers@.len() >= i,
    {
        if self.peers[i].handshake.is_empty() && self.peers[i].later.is_none() {
            self.peers.remove(i);
        }
    }

    /// Forgets the connections that nobody needs any more.
    fn tidy_held(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut k = self.held.len();
        while k > 0
            invariant self.wf(), k <= self.held.len(),
            decreases k,
        {
            k -= 1;
            if self.held[k].released && self.held[k].session.is_forgotten() {
                self.held.remove(k);
            }
        }
    }
}

fn handshake_config(c: &Config) -> crate::handshake::Config {
    crate::handshake::Config {
        params: c.params, connect_timeout: c.connect_timeout, half_open_timeout: c.half_open_timeout,
    }
}

} // verus!
