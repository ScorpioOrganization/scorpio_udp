//! One confirmed connection with all its streams: packets in, packets and events out, one deadline.
//!
//! [`crate::connection`] decides when it ends, [`crate::channel`] what each stream does, [`crate::acks`] and
//! [`crate::history`] what became of the packets, [`crate::congestion`] and [`crate::scheduler`] what goes out next.
//!
//! The caller asks [`Session::transmit`] for packets until there are none, and sleeps until [`Session::deadline`]. After
//! the end the messages that arrived can still be read.

use crate::acks::{AckHead, Need, Received};
use crate::channel::{Channel, Sent, Status, StreamConfig, StreamEvent, Violation};
use crate::congestion::{burst, cost, Pace, Window};
use crate::connection::{Arrival, Cause, Connection, Due};
use crate::handshake::Link;
use crate::history::{History, Packet, Timeout};
use crate::rtt::RoundTrip;
use crate::scheduler::{Level, Next, Scheduler};
use crate::send::{Payload, SendError};
use crate::seq::{restore, to_wire};
use crate::stream::{OpenError, Timeouts};
#[cfg(verus_only)]
use crate::time::after_spec;
use crate::time::{after, earlier, MS};
use crate::wire::{max_payload, AckPairs, DataWriter, Frame, Frames, Params, Qos, Reason, StreamFrame, DATA_HEADER};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::set_lib::{lemma_int_range, lemma_len_subset, set_int_range};

pub use crate::channel::Ended;

verus! {

/// Settings of this side for its connections.
#[derive(Clone, Copy, Debug)]
pub struct SessionConfig {
    /// What this side announced.
    pub params: Params,
    /// Timeouts of the streams.
    pub timeouts: Timeouts,
    /// How long the peer may do nothing while the connection closes.
    pub close_timeout: u64,
    /// Round trip time before the first sample.
    pub initial_rtt: u64,
    /// Most bytes per second that this side sends.
    pub max_rate: Option<NonZeroU64>,
    /// See [`crate::endpoint::Config`].
    pub overhead: usize,
    /// How many streams may wait for the application.
    pub max_waiting_streams: usize,
}

/// Why the application cannot do this with a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    /// There is no such connection, or it closes.
    NotConnected,
    /// A setting is outside its range.
    BadConfig,
    /// The number is in use.
    NumberBusy,
    /// Nothing waits to be accepted. The peer may have withdrawn it.
    NothingWaits,
}

/// What a connection did since it began.
///
/// The share of its packets that get lost is `lost / (lost + acknowledged)`, and for those of the peer it is
/// `missing / (missing + received)`. For the last seconds take the differences between two moments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    /// The smoothed round trip time in microseconds, `None` before the first one was measured.
    pub round_trip: Option<u64>,
    /// How much the round trip time varies, in microseconds.
    pub variation: u64,
    /// Packets to the peer, also those that get lost, and their bytes. The headers of UDP and IP do not count.
    pub sent: u64,
    /// See `sent`.
    pub sent_bytes: u64,
    /// Packets that arrived at the peer. Those that carry only acknowledgements do not count.
    pub acknowledged: u64,
    /// Packets that were given up. A few of them may only have been late. Those that carry only acknowledgements do not
    /// count.
    pub lost: u64,
    /// Packets of the peer. One that comes twice counts once.
    pub received: u64,
    /// The bytes of everything that came from the peer.
    pub received_bytes: u64,
    /// Packets of the peer that did not arrive although a later one did. It falls when one was only
    /// late, unless that one was so late that it was ignored.
    pub missing: u64,
    /// Packets of the peer that arrived without their end. They are treated as lost, so `missing` has them too. Only a
    /// fault of a network card or its driver does this.
    pub cut: u64,
}

/// A frame that an acknowledgement or a loss is about.
#[derive(Clone, Copy, Debug)]
struct Record {
    /// Index of the stream.
    key: u16,
    sent: Sent,
}

struct Entry {
    number: u16,
    channel: Channel,
    /// The scheduler knows it.
    scheduled: bool,
    /// It is in a queue of `control`.
    queued: bool,
    busy: bool,
    loud: bool,
    waits: bool,
    deadline: Option<u64>,
}

/// A packet that is being built.
struct Draft {
    /// It needs an acknowledgement.
    asks: bool,
    /// `largest` of its ACK.
    ack: Option<u64>,
    records: Vec<Record>,
}

/// A packet after a STREAM frame was offered to it.
enum Put {
    /// It is in, and more may follow.
    Open(DataWriter),
    /// It is in, and it was the last one.
    Full(Vec<u8>),
    /// It does not fit.
    NoRoom(DataWriter),
}

/// See the module.
pub struct Session {
    config: SessionConfig,
    connection: Connection,
    peer_tag: u32,
    /// Largest datagram for both sides.
    datagram: usize,
    /// Most payload in a STREAM frame.
    fragment: usize,
    /// The longest time that the peer holds back an ACK.
    peer_delay: u64,
    received: Received,
    history: History<Record>,
    rtt: RoundTrip,
    window: Window,
    pace: Pace,
    rate: Pace,
    scheduler: Scheduler,
    entries: Vec<Entry>,
    /// Index + 1 of each stream number that was used, 0 for the others.
    table: Vec<u32>,
    /// Streams with control frames, by level.
    control: [VecDeque<u16>; 3],
    /// How many entries are busy, loud, and wait.
    busy: usize,
    loud: usize,
    waits: usize,
    /// Records in packets that are neither acknowledged nor lost.
    flying: usize,
    /// Probes that must go out, and from which packet on.
    probes: u8,
    probe_from: u64,
    /// A PING must go out.
    ping: bool,
    /// Packets in a row that need no acknowledgement.
    quiet: u8,
    /// CLOSE must go out.
    close: Option<Reason>,
    /// Not later than the first deadline of a stream.
    timer: Option<u64>,
    /// When a limit lets the next packet go.
    wake: Option<u64>,
    events: VecDeque<(u16, StreamEvent)>,
    /// Without what [`Session::statistics`] adds.
    counts: Statistics,
    /// The end, until the caller asks for it.
    ended: Option<Cause>,
    tallies: Ghost<Tallies>,
    /// The timers of the streams ran just before this time. What was due then and is not over waits until here.
    late: Ghost<u64>,
}

/// Which entries are busy, loud, and wait.
#[allow(dead_code)]
ghost struct Tallies {
    busy: Set<int>,
    loud: Set<int>,
    waits: Set<int>,
}

/// After so many packets that need no acknowledgement the next one gets a PING, so that ACK frames stay short.
const QUIET: u8 = 8;

/// How much `max_rate` lets go at once, in nanoseconds. SPEC-GUESS section 8, the same as for stream_rate.
const RATE_AHEAD: u64 = 10_000_000;

fn index_of(level: Level) -> (r: usize)
    ensures r < 3,
{
    match level { Level::High => 0, Level::Normal => 1, Level::Low => 2 }
}

/// Who is counted after one entry changed.
spec fn recount(s: Set<int>, i: int, now: bool) -> Set<int> { if now { s.insert(i) } else { s.remove(i) } }

/// Counts one entry in or out.
fn count(n: usize, before: bool, now: bool, Ghost(s): Ghost<Set<int>>, Ghost(i): Ghost<int>, Ghost(most): Ghost<int>)
    -> (r: usize)
    requires
        0 <= i < most <= 0x1_0000, s.contains(i) <==> before, s.len() == n,
        forall|k: int| #[trigger] s.contains(k) ==> 0 <= k < most,
    ensures recount(s, i, now).len() == r,
{
    proof {
        lemma_int_range(0, most);
        assert(s.subset_of(set_int_range(0, most)));
        lemma_len_subset(s, set_int_range(0, most));
        if now == before { assert(recount(s, i, now) =~= s); }
    }
    if now && !before { n.saturating_add(1) } else if before && !now { n.saturating_sub(1) } else { n }
}

/// How fast a packet with this frame needs an acknowledgement.
fn need(frame: &Frame<'_>) -> Need {
    match frame {
        Frame::Ack { .. } | Frame::Close { .. } => Need::Nothing,
        Frame::Window { .. } | Frame::Stream(_) => Need::Later,
        _ => Need::AtOnce,
    }
}

/// Something that is due at `d` is not forgotten by a caller that wakes at `at`, or at once after the timers ran.
spec fn covers(at: Option<u64>, d: Option<u64>, late: u64) -> bool {
    d matches Some(d) ==> at is Some && (at->0 <= d || at->0 <= late)
}

/// The control frames of the stream with index `i` have a turn.
spec fn in_queue(control: [VecDeque<u16>; 3], i: int) -> bool {
    exists|l: int, p: int| 0 <= l < 3 && 0 <= p < control@[l]@.len() && #[trigger] control@[l]@[p] == i
}

proof fn all_stay_queued(o: [VecDeque<u16>; 3], control: [VecDeque<u16>; 3], level: int, key: u16)
    requires
        0 <= level < 3, control@[level]@ == o@[level]@.push(key),
        forall|l: int| 0 <= l < 3 && l != level ==> #[trigger] control@[l] == o@[l],
    ensures
        in_queue(control, key as int),
        forall|i: int| #[trigger] in_queue(o, i) ==> in_queue(control, i),
{
    assert(control@[level]@[o@[level]@.len() as int] == key);
    assert forall|i: int| #[trigger] in_queue(o, i) implies in_queue(control, i) by {
        let (l, p) = choose|l: int, p: int| 0 <= l < 3 && 0 <= p < o@[l]@.len() && #[trigger] o@[l]@[p] == i;
        assert(control@[l]@[p] == i);
    }
}

proof fn the_same_queue(o: [VecDeque<u16>; 3], control: [VecDeque<u16>; 3])
    requires forall|l: int| 0 <= l < 3 ==> #[trigger] control@[l]@ == o@[l]@,
    ensures forall|i: int| #[trigger] in_queue(o, i) ==> in_queue(control, i),
{
    assert forall|i: int| #[trigger] in_queue(o, i) implies in_queue(control, i) by {
        let (l, p) = choose|l: int, p: int| 0 <= l < 3 && 0 <= p < o@[l]@.len() && #[trigger] o@[l]@[p] == i;
        assert(control@[l]@[p] == i);
    }
}

proof fn others_stay_queued(o: [VecDeque<u16>; 3], control: [VecDeque<u16>; 3], level: int)
    requires
        0 <= level < 3, o@[level]@.len() > 0, control@[level]@ == o@[level]@.subrange(1, o@[level]@.len() as int),
        forall|l: int| 0 <= l < 3 && l != level ==> #[trigger] control@[l] == o@[l],
    ensures forall|i: int| i != o@[level]@[0] && #[trigger] in_queue(o, i) ==> in_queue(control, i),
{
    assert forall|i: int| i != o@[level]@[0] && #[trigger] in_queue(o, i) implies in_queue(control, i) by {
        let (l, p) = choose|l: int, p: int| 0 <= l < 3 && 0 <= p < o@[l]@.len() && #[trigger] o@[l]@[p] == i;
        if l == level { assert(control@[l]@[p - 1] == i); } else { assert(control@[l]@[p] == i); }
    }
}

impl Session {
    /// Holds after `new` and after every method. While the connection lives, nothing that a stream needs is forgotten:
    /// not a frame that must go out, not a message, not a timer.
    pub closed spec fn wf(self) -> bool { self.wf_but(-1) }

    /// The stream with index `hole` may have changed since the last [`Session::settle`].
    spec fn wf_but(self, hole: int) -> bool {
        &&& self.base()
        &&& self.connection.alive() ==> forall|i: int| 0 <= i < self.entries@.len() && i != hole ==>
            self.is_known(#[trigger] self.entries@[i], i)
    }

    /// What is noted about a stream is what its channel says now.
    spec fn is_known(self, e: Entry, i: int) -> bool {
        let status = e.channel.status(self.config.timeouts);
        &&& e.deadline == status.deadline
        &&& e.busy == status.busy && e.loud == status.loud && e.waits == status.waits
        &&& status.control ==> e.queued
        &&& e.scheduled == e.channel.spec_live()
        &&& e.scheduled ==> self.scheduler.known(i) == Some(status.offer)
    }

    /// Holds always, also for a stream that just changed.
    spec fn base(self) -> bool {
        &&& self.connection.wf()
        &&& self.received.wf()
        &&& self.history.wf()
        &&& self.rtt.wf()
        &&& self.window.wf()
        &&& self.scheduler.wf()
        &&& forall|i: int| 0 <= i < self.entries@.len() ==> (#[trigger] self.entries@[i]).channel.wf()
        &&& self.entries@.len() <= 0x1_0000
        &&& forall|n: int| 0 <= n < self.table@.len() && #[trigger] self.table@[n] != 0 ==>
            self.table@[n] - 1 < self.entries@.len() && self.entries@[self.table@[n] - 1].number == n
        &&& forall|k: int| (#[trigger] self.scheduler.known(k)) is Some <==>
            0 <= k < self.entries@.len() && self.entries@[k].scheduled
        &&& forall|i: int| 0 <= i < self.entries@.len() && (#[trigger] self.entries@[i]).queued ==> in_queue(self.control, i)
        &&& forall|i: int| 0 <= i < self.entries@.len() ==>
            covers(self.timer, (#[trigger] self.entries@[i]).deadline, self.late@)
        &&& self.tallies_ok()
    }

    spec fn tallies_ok(self) -> bool {
        let t = self.tallies@;
        &&& t.busy.len() == self.busy
        &&& t.loud.len() == self.loud
        &&& t.waits.len() == self.waits
        &&& forall|k: int| #[trigger] t.busy.contains(k) <==> 0 <= k < self.entries@.len() && self.entries@[k].busy
        &&& forall|k: int| #[trigger] t.loud.contains(k) <==> 0 <= k < self.entries@.len() && self.entries@[k].loud
        &&& forall|k: int| #[trigger] t.waits.contains(k) <==> 0 <= k < self.entries@.len() && self.entries@[k].waits
    }

    /// Every other field is as before, for functions that change only a few.
    spec fn same_deadlines(self, o: Self, but: int) -> bool {
        &&& self.entries@.len() == o.entries@.len()
        &&& forall|k: int| 0 <= k < self.entries@.len() && k != but ==>
            (#[trigger] self.entries@[k]).deadline == o.entries@[k].deadline
    }

    /// A caller that sleeps until `at` is in time for the connection, for the ACK that waits, for a packet that may
    /// be lost, for every stream that has a timer and for every stream that waits for its rate limit.
    pub closed spec fn in_time(self, at: Option<u64>) -> bool {
        &&& covers(at, self.connection.spec_deadline(), 0)
        &&& self.connection.alive() ==> {
            &&& covers(at, self.received.spec_due(), 0)
            &&& covers(at, self.history.spec_deadline(self.rtt.spec_probe_delay(self.peer_delay)), 0)
            &&& covers(at, self.wake, 0)
            &&& forall|i: int| 0 <= i < self.entries@.len() ==>
                covers(at, (#[trigger] self.entries@[i]).channel.status(self.config.timeouts).deadline, self.late@)
            &&& forall|k: int| self.scheduler.waits(k) && (#[trigger] self.scheduler.stream(k))->0.start_time() < u64::MAX
                ==> at is Some && at->0 <= self.scheduler.stream(k)->0.start_time()
        }
    }

    /// An earlier time is in time too.
    pub(crate) proof fn earlier_is_in_time(self, at: Option<u64>, sooner: Option<u64>)
        requires self.in_time(at), at is Some ==> sooner is Some && sooner->0 <= at->0,
        ensures self.in_time(sooner),
    {
    }

    /// Nothing of any stream is live, wanted, waiting or on its way.
    pub closed spec fn all_quiet(self) -> bool {
        forall|i: int| 0 <= i < self.entries@.len() ==>
            !(#[trigger] self.entries@[i]).channel.status(self.config.timeouts).loud
    }

    /// It has not ended.
    pub closed spec fn spec_alive(self) -> bool { self.connection.alive() }

    /// Events that nobody took yet.
    pub closed spec fn spec_events(self) -> nat { self.events@.len() }

    /// How many stream numbers were used.
    pub closed spec fn spec_streams(self) -> int { self.entries@.len() as int }

    /// The connection of `link` was confirmed at `now`.
    pub fn new(config: &SessionConfig, link: &Link, now: u64) -> (r: Self)
        ensures r.wf(),
    {
        let own = config.params;
        let datagram = if own.max_datagram < link.peer.max_datagram { own.max_datagram } else { link.peer.max_datagram };
        let peer_delay = link.peer.max_ack_delay_ms as u64 * MS;
        let rtt = RoundTrip::new(config.initial_rtt);
        let mut connection = Connection::new(&own, &link.peer, config.close_timeout, now);
        connection.set_pto(rtt.probe_delay(peer_delay));
        Session {
            config: *config,
            connection,
            peer_tag: link.peer_tag,
            datagram: datagram as usize,
            fragment: max_payload(datagram as usize),
            peer_delay,
            received: Received::new(own.max_ack_delay_ms as u64 * MS),
            history: History::new(),
            rtt,
            window: Window::new(),
            pace: Pace::new(),
            rate: Pace::new(),
            scheduler: Scheduler::new(),
            entries: Vec::new(),
            table: Vec::new(),
            control: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            busy: 0,
            loud: 0,
            waits: 0,
            flying: 0,
            probes: 0,
            probe_from: 0,
            // The peer confirms the connection with the first DATA packet (spec section 5.2).
            ping: link.dialed,
            quiet: 0,
            close: None,
            timer: None,
            wake: None,
            events: VecDeque::new(),
            counts: Statistics {
                round_trip: None, variation: 0, sent: 0, sent_bytes: 0, acknowledged: 0, lost: 0, received: 0,
                received_bytes: 0, missing: 0, cut: 0,
            },
            ended: None,
            tallies: Ghost(Tallies { busy: Set::empty(), loud: Set::empty(), waits: Set::empty() }),
            late: Ghost(0),
        }
    }

    // ---- For the application ----

    /// The next event of a stream.
    pub fn event(&mut self) -> (r: Option<(u16, StreamEvent)>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is Some ==> final(self).spec_events() < old(self).spec_events(),
    {
        self.events.pop_front()
    }

    /// Why the connection ended, once.
    pub fn ended(&mut self) -> (r: Option<Cause>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        self.ended.take()
    }

    /// What happened since the start. It stays after the end.
    pub fn statistics(&self) -> Statistics
        requires self.wf(),
    {
        let (round_trip, variation) = match self.rtt.estimate() { Some((r, v)) => (Some(r), v), None => (None, 0) };
        // The peer counts its packets from 0.
        let missing = self.received.expected().saturating_sub(self.counts.received);
        Statistics { round_trip, variation, missing, ..self.counts }
    }

    /// New streams and messages are welcome.
    pub fn is_connected(&self) -> bool {
        self.connection.is_connected()
    }

    /// The tag of this side can be used again.
    pub fn is_forgotten(&self) -> bool {
        self.connection.is_forgotten()
    }

    /// Opens stream `number`, or joins the peer if it asked for the same.
    pub fn open(&mut self, now: u64, number: u16, qos: Qos, config: &StreamConfig) -> (r: Result<(), StreamError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.connection.is_connected() {
            return Err(StreamError::NotConnected);
        }
        if !config.is_valid() {
            return Err(StreamError::BadConfig);
        }
        let Some(i) = self.find_or_add(number) else { return Err(StreamError::NumberBusy) };
        let mut told = Vec::new();
        let r = self.entries[i].channel.open(qos, config, self.fragment, now, &mut told);
        self.settle(i, r.is_ok(), now, told);
        translate(r)
    }

    /// Accepts the stream that the peer asked for. It is open at once.
    pub fn accept(&mut self, now: u64, number: u16, config: &StreamConfig) -> (r: Result<(), StreamError>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.connection.is_connected() {
            return Err(StreamError::NotConnected);
        }
        if !config.is_valid() {
            return Err(StreamError::BadConfig);
        }
        let Some(i) = self.find(number) else { return Err(StreamError::NothingWaits) };
        let r = self.entries[i].channel.accept(config, self.fragment, now);
        self.settle(i, r.is_ok(), now, Vec::new());
        translate(r)
    }

    /// Turns down the stream that the peer asked for. Without one it does nothing.
    pub fn refuse(&mut self, now: u64, number: u16, reason: Reason)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find_alive(number) {
            let mut told = Vec::new();
            self.entries[i].channel.refuse(reason, self.fragment, now, &mut told);
            self.settle(i, false, now, told);
        }
    }

    /// Queues a message, or gives it back.
    pub fn send(&mut self, now: u64, number: u16, message: Payload) -> (r: Result<(), (SendError, Payload)>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let Some(i) = self.find_alive(number) else { return Err((SendError::Closed, message)) };
        let r = self.entries[i].channel.send(message);
        self.settle(i, r.is_ok(), now, Vec::new());
        r
    }

    /// Drops the messages that wait on a best-effort stream.
    pub fn drop_waiting(&mut self, now: u64, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find_alive(number) {
            self.entries[i].channel.drop_waiting();
            self.settle(i, false, now, Vec::new());
        }
    }

    /// The next message. After `None` the event [`StreamEvent::Readable`] says when there is another one.
    pub fn recv(&mut self, now: u64, number: u16) -> (r: Option<Vec<u8>>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let i = self.find(number)?;
        let m = self.entries[i].channel.recv();
        if self.is_alive() {
            self.settle(i, m.is_some(), now, Vec::new());
        }
        m
    }

    /// A control frame waits, for example a WINDOW because the application took messages.
    pub fn has_control(&self) -> bool {
        let mut any = false;
        let mut level = 0;
        while level < 3
            decreases 3 - level,
        {
            let waiting = self.control[level].len();
            any = any || waiting > 0;
            level += 1;
        }
        any
    }

    /// Accepts no new messages on the stream. It ends when everything arrived in both directions.
    pub fn close_stream(&mut self, now: u64, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find_alive(number) {
            let mut told = Vec::new();
            self.entries[i].channel.close(self.fragment, now, &mut told);
            self.settle(i, false, now, told);
        }
    }

    /// Ends the stream at once.
    pub fn reset_stream(&mut self, now: u64, number: u16)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find_alive(number) {
            let mut told = Vec::new();
            self.entries[i].channel.reset(self.fragment, &mut told);
            self.settle(i, false, now, told);
        }
    }

    /// Changes the priority of a stream.
    pub fn set_level(&mut self, number: u16, level: Level)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find(number) {
            self.entries[i].channel.set_level(level);
            self.scheduler.set_level(i as u16, level);
        }
    }

    /// Changes the rate limit of a stream.
    pub fn set_rate(&mut self, now: u64, number: u16, rate: Option<NonZeroU64>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(i) = self.find(number) {
            self.entries[i].channel.set_rate(rate);
            self.scheduler.set_rate(now, i as u16, rate);
        }
    }

    /// Closes every stream and then the connection.
    pub fn close(&mut self, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if !self.connection.close(self.is_busy(), now) {
            return;
        }
        let mut i = 0;
        while i < self.entries.len()
            invariant self.wf(),
            decreases self.entries.len() - i,
        {
            let mut told = Vec::new();
            self.entries[i].channel.refuse(Reason::NotAccepting, self.fragment, now, &mut told);
            self.entries[i].channel.close(self.fragment, now, &mut told);
            self.settle(i, true, now, told);
            i += 1;
        }
        self.check_drained(now);
    }

    /// Ends the connection at once: `abort()` with the cause Closed, or what happened outside.
    pub fn end(&mut self, now: u64, cause: Cause)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).spec_streams() == old(self).spec_streams(),
    {
        self.stop(now, cause);
    }

    /// [`Session::end`], also right after a stream changed.
    fn stop(&mut self, now: u64, cause: Cause)
        requires old(self).base(),
        ensures final(self).wf(), !final(self).connection.alive(), final(self).same_deadlines(*old(self), -1),
    {
        if let Some(cause) = self.connection.end(cause, now) {
            self.finish(cause);
        }
    }

    // ---- For packets ----

    /// GONE of the peer with the right tag.
    pub fn on_gone(&mut self)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if let Some(cause) = self.connection.on_gone() {
            self.finish(cause);
        }
    }

    /// A DATA packet of `size` bytes with the tag of this side that lacks its end. It is only counted.
    pub fn on_cut(&mut self, size: usize)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if self.is_alive() {
            self.counts.received_bytes = self.counts.received_bytes.saturating_add(size as u64);
            self.counts.cut = self.counts.cut.saturating_add(1);
        }
    }

    /// A DATA packet of `size` bytes with the tag of this side.
    pub fn receive(&mut self, now: u64, pn: u32, frames: Frames<'_>, size: usize)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let (asks, has_close) = survey(frames);
        if !self.is_alive() {
            if let Arrival::CloseAgain(reason) = self.connection.on_packet(has_close, now) {
                self.close = Some(reason);
            }
            return;
        }
        self.counts.received_bytes = self.counts.received_bytes.saturating_add(size as u64);
        let Some(pn) = restore(self.received.expected(), pn) else {
            self.end(now, Cause::ProtocolError);
            return;
        };
        if self.received.is_known(pn) {
            self.received.repeated(now, asks);
            return;
        }
        self.connection.on_packet(has_close, now);
        let mut frames = frames;
        // SPEC-GAP(3.2): a peer needs one ACK in a packet. Each can cost a look at every packet on the way, so more of
        // them are ignored.
        let mut has_ack = false;
        while let Some(frame) = frames.next_frame()
            invariant self.wf(),
            decreases frames.left().len(),
        {
            if let Frame::Ack { .. } = frame {
                if has_ack {
                    continue;
                }
                has_ack = true;
            }
            if self.on_frame(now, &frame).is_err() {
                self.end(now, Cause::ProtocolError);
            }
            if !self.is_alive() {
                return;
            }
        }
        // P20: only now, after every frame was handled.
        self.received.record(now, pn, asks);
        self.counts.received = self.counts.received.saturating_add(1);
        self.check_drained(now);
    }

    fn on_frame(&mut self, now: u64, frame: &Frame<'_>) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let number = match *frame {
            Frame::Ping => return Ok(()),
            Frame::Close { reason } => {
                if let Some(cause) = self.connection.on_close(reason) {
                    self.finish(cause);
                }
                return Ok(());
            }
            Frame::Ack { largest, delay, first, pairs } => {
                let Some(largest) = restore(self.history.next(), largest) else { return Err(Violation) };
                return self.on_ack(now, AckHead { largest, delay, first }, &pairs);
            }
            Frame::Open { stream, .. } => stream,
            Frame::Refuse { stream, .. } => stream,
            Frame::Window { stream, .. } => stream,
            Frame::Fin { stream, .. } => stream,
            Frame::Done { stream, .. } => stream,
            Frame::Reset { stream, .. } => stream,
            Frame::Stream(f) => f.stream,
        };
        let mut turn_down = None;
        let i = if let Frame::Open { .. } = frame {
            let Some(i) = self.find_or_add(number) else { return Ok(()) };
            if !self.connection.is_connected() {
                turn_down = Some(Reason::NotAccepting);
            } else if !self.entries[i].waits && self.waits >= self.config.max_waiting_streams {
                turn_down = Some(Reason::Busy);
            }
            i
        } else {
            let Some(i) = self.find(number) else { return Ok(()) };
            i
        };
        let mut told = Vec::new();
        let r = self.entries[i].channel.on_frame(frame, turn_down, self.fragment, now, &mut told);
        self.settle(i, true, now, told);
        r
    }

    fn on_ack(&mut self, now: u64, head: AckHead, pairs: &AckPairs<'_>) -> (r: Result<(), Violation>)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let in_flight = self.history.in_flight();
        let mut acked = Vec::new();
        let mut lost = Vec::new();
        let delay = self.peer_delay;
        if self.history.on_ack(now, head, pairs, delay, &mut self.rtt, &mut acked, &mut lost).is_err() {
            return Err(Violation);
        }
        self.connection.set_pto(self.rtt.probe_delay(delay));
        let mut broken = false;
        let mut i = 0;
        while i < acked.len()
            invariant self.wf(),
            decreases acked.len() - i,
        {
            let p = &acked[i];
            // The path works, so a probe that waited for the rate limit is not needed.
            self.probes = 0;
            if p.asks {
                self.counts.acknowledged = self.counts.acknowledged.saturating_add(1);
                self.window.acknowledged(now, p.sent_at, in_flight, self.rtt.is_queued());
            }
            if let Some(largest) = p.ack {
                self.received.forget_below(largest);
            }
            let mut k = 0;
            while k < p.records.len()
                invariant self.wf(),
                decreases p.records.len() - k,
            {
                let record = p.records[k];
                let (key, sent) = (record.key, record.sent);
                self.flying = self.flying.saturating_sub(1);
                if (key as usize) < self.entries.len() {
                    let mut told = Vec::new();
                    let r = self.entries[key as usize].channel.acknowledged(sent, self.fragment, now, &mut told);
                    broken = broken || r.is_err();
                    self.settle(key as usize, true, now, told);
                }
                k += 1;
            }
            i += 1;
        }
        self.on_lost(now, &lost);
        if broken { Err(Violation) } else { Ok(()) }
    }

    fn on_lost(&mut self, now: u64, lost: &[Packet<Record>])
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut i = 0;
        while i < lost.len()
            invariant self.wf(),
            decreases lost.len() - i,
        {
            let p = &lost[i];
            if p.asks {
                self.counts.lost = self.counts.lost.saturating_add(1);
                self.window.lost(now, p.sent_at, self.rtt.is_queued());
            }
            let mut k = 0;
            while k < p.records.len()
                invariant self.wf(),
                decreases p.records.len() - k,
            {
                let record = p.records[k];
                let (key, sent) = (record.key, record.sent);
                self.flying = self.flying.saturating_sub(1);
                if (key as usize) < self.entries.len() {
                    self.entries[key as usize].channel.lost(sent);
                    self.settle(key as usize, false, now, Vec::new());
                }
                k += 1;
            }
            i += 1;
        }
    }

    // ---- What goes out ----

    /// Appends the next packet to `buffer`. `false` if nothing can go now, then sleep until [`Session::deadline`].
    pub fn transmit(&mut self, now: u64, buffer: Vec<u8>) -> (r: (bool, Vec<u8>))
        requires old(self).wf(),
        ensures final(self).wf(), !r.0 ==> r.1@ == buffer@,
    {
        if let Some(reason) = self.close {
            self.close = None;
            return self.send_close(now, reason, buffer);
        }
        if !self.is_alive() {
            return (false, buffer);
        }
        self.wake = None;
        let gap = self.window.gap(self.rtt.smoothed());
        let ack_due = match self.received.deadline() { Some(t) => t <= now, None => false };
        let rate_wait = if self.config.max_rate.is_some() { self.rate.wait(now, RATE_AHEAD) } else { None };
        let pace_wait = self.pace.wait(now, burst(gap));
        let probe = self.probes > 0 && rate_wait.is_none();
        let ping = self.ping && rate_wait.is_none();
        let free = self.window.free(self.history.in_flight());
        let open = rate_wait.is_none() && pace_wait.is_none() && free > 0 && self.history.has_room();
        if !ack_due && !probe && !ping && !open {
            self.scheduler.next(now, 0, 0);
            self.wake = if self.probes > 0 || self.ping {
                rate_wait
            } else if self.busy > 0 {
                match (rate_wait, pace_wait) {
                    (Some(a), Some(b)) => Some(if a > b { a } else { b }),
                    (Some(a), None) => Some(a),
                    (None, b) => b,
                }
            } else {
                None
            };
            return (false, buffer);
        }
        if self.peer_tag == 0 || self.datagram < DATA_HEADER {
            // The handshake allows neither.
            return (false, buffer);
        }
        let before = buffer.len();
        let Some(mut writer) = DataWriter::new(buffer, self.datagram, self.peer_tag, to_wire(self.history.next())) else {
            return (false, Vec::new());
        };
        let mut draft = Draft { asks: false, ack: None, records: Vec::new() };
        if ack_due && !probe {
            self.put_ack(now, &mut writer, &mut draft);
            // Nothing can hinder it. If something did, this must not become a busy loop.
            self.received.answered();
        }
        if probe {
            self.probes -= 1;
            match self.put_probe(now, writer, &mut draft) {
                Put::Open(w) | Put::NoRoom(w) => writer = w,
                Put::Full(b) => return self.launch(now, before, b, draft, 0),
            }
        }
        if open || probe {
            self.put_control(now, &mut writer, &mut draft);
        }
        if open && !probe {
            match self.put_data(now, free, writer, &mut draft) {
                Put::Open(w) | Put::NoRoom(w) => writer = w,
                Put::Full(b) => return self.launch(now, before, b, draft, gap),
            }
        }
        if draft.ack.is_none() && self.received.deadline().is_some() && (ping || probe || !writer.is_empty()) {
            self.put_ack(now, &mut writer, &mut draft);
        }
        let long = self.quiet >= QUIET && rate_wait.is_none() && !writer.is_empty();
        if !draft.asks && (ping || probe || long) && writer.push(&Frame::Ping).is_ok() {
            draft.asks = true;
        }
        match writer.finish() {
            Ok(b) => self.launch(now, before, b, draft, if open && !probe { gap } else { 0 }),
            Err(w) => (false, w.cancel()),
        }
    }

    /// Notes a packet that is complete. `gap` is what it costs for pacing.
    fn launch(&mut self, now: u64, before: usize, packet: Vec<u8>, draft: Draft, gap: u64) -> (r: (bool, Vec<u8>))
        requires old(self).wf(),
        ensures final(self).wf(), r.0,
    {
        self.flying = self.flying.saturating_add(draft.records.len());
        self.count_sent(before, packet.len());
        if draft.ack.is_some() {
            self.received.answered();
        }
        if draft.asks {
            self.quiet = 0;
            self.ping = false;
            self.pace.sent(now, gap);
        } else {
            self.quiet = self.quiet.saturating_add(1);
        }
        if let Some(rate) = self.config.max_rate {
            self.rate.sent(now, cost(packet.len().saturating_sub(before).saturating_add(self.config.overhead), rate));
        }
        if !self.history.sent(now, draft.asks, draft.ack, draft.records) {
            self.end(now, Cause::IdleTimeout);
        }
        (true, packet)
    }

    /// A packet leaves that made the buffer grow from `before` to `after` bytes.
    fn count_sent(&mut self, before: usize, after: usize)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).same_but_counts(*old(self)),
    {
        self.counts.sent = self.counts.sent.saturating_add(1);
        self.counts.sent_bytes = self.counts.sent_bytes.saturating_add(after.saturating_sub(before) as u64);
    }

    spec fn same_but_counts(self, o: Self) -> bool { self == (Session { counts: self.counts, ..o }) }

    fn send_close(&mut self, now: u64, reason: Reason, buffer: Vec<u8>) -> (r: (bool, Vec<u8>))
        requires old(self).wf(),
        ensures final(self).wf(), !r.0 ==> r.1@ == buffer@,
    {
        if self.peer_tag == 0 || self.datagram < DATA_HEADER {
            // The handshake allows neither.
            return (false, buffer);
        }
        let before = buffer.len();
        let Some(mut writer) = DataWriter::new(buffer, self.datagram, self.peer_tag, to_wire(self.history.next())) else {
            return (false, Vec::new());
        };
        let _ = writer.push(&Frame::Close { reason });
        match writer.finish() {
            Ok(b) => {
                self.count_sent(before, b.len());
                self.history.sent(now, false, None, Vec::new());
                (true, b)
            }
            Err(w) => (false, w.cancel()),
        }
    }

    /// Leaves room for a PING.
    fn put_ack(&mut self, now: u64, writer: &mut DataWriter, draft: &mut Draft)
        requires old(self).wf(), old(writer).wf(),
        ensures final(self).wf(), final(writer).wf(), final(writer).prefix() == old(writer).prefix(),
    {
        let mut bytes = Vec::new();
        let room = writer.room().saturating_sub(1);
        let Some(head) = self.received.ack(now, room, &mut bytes) else { return };
        let Some(pairs) = AckPairs::from_bytes(&bytes) else { return };
        let frame = Frame::Ack { largest: to_wire(head.largest), delay: head.delay, first: head.first, pairs };
        if writer.push(&frame).is_ok() {
            draft.ack = Some(head.largest);
        }
    }

    /// Control frames, those of a higher level first.
    fn put_control(&mut self, now: u64, writer: &mut DataWriter, draft: &mut Draft)
        requires old(self).wf(), old(writer).wf(),
        ensures final(self).wf(), final(writer).wf(), final(writer).prefix() == old(writer).prefix(),
    {
        let mut level = 0;
        while level < 3
            invariant self.wf(), writer.wf(), level <= 3, writer.prefix() == old(writer).prefix(),
            decreases 3 - level,
        {
            // Each turn takes a stream from the queue or fills the packet by at least a byte.
            let mut turns = self.control[level].len().saturating_add(writer.room());
            while turns > 0
                invariant self.wf(), writer.wf(), level < 3, writer.prefix() == old(writer).prefix(),
                decreases turns,
            {
                turns -= 1;
                let ghost before = self.control;
                let Some(key) = self.control[level].pop_front() else {
                    proof { the_same_queue(before, self.control); }
                    break;
                };
                proof { others_stay_queued(before, self.control, level as int); }
                let i = key as usize;
                if i >= self.entries.len() {
                    continue;
                }
                let Some((sent, frame)) = self.entries[i].channel.control() else {
                    self.entries[i].queued = false;
                    continue;
                };
                self.control[level].push_front(key);
                proof {
                    assert(self.control@[level as int]@ =~= before@[level as int]@);
                    the_same_queue(before, self.control);
                }
                if writer.push(&frame).is_err() {
                    return;
                }
                self.note(key, sent, now, draft);
            }
            level += 1;
        }
    }

    /// A frame of a stream is in the packet.
    fn note(&mut self, key: u16, sent: Sent, now: u64, draft: &mut Draft)
        requires old(self).wf_but(key as int), key < old(self).entries@.len(),
        ensures final(self).wf(), final(self).entries@.len() == old(self).entries@.len(),
    {
        draft.asks = true;
        draft.records.push(Record { key, sent });
        let mut told = Vec::new();
        self.entries[key as usize].channel.sent(sent, &mut told);
        self.settle(key as usize, false, now, told);
    }

    /// The oldest frames that have no acknowledgement, once more. Two probes take two packets.
    fn put_probe(&mut self, now: u64, writer: DataWriter, draft: &mut Draft) -> (r: Put)
        requires old(self).wf(), writer.wf(),
        ensures final(self).wf(), put_ok(r, writer),
    {
        let mut out = writer;
        let Some(p) = self.history.oldest(self.probe_from) else { return Put::Open(out) };
        self.probe_from = p.pn.saturating_add(1);
        let records = p.records.clone();
        let mut k = 0;
        while k < records.len()
            invariant self.wf(), out.wf(), out.prefix() == writer.prefix(),
            decreases records.len() - k,
        {
            let record = records[k];
            let (key, sent) = (record.key, record.sent);
            k += 1;
            let i = key as usize;
            if i >= self.entries.len() {
                continue;
            }
            if let Some(frame) = self.entries[i].channel.again(sent) {
                match put(out, &frame) {
                    Put::Open(w) => {
                        self.note(key, sent, now, draft);
                        out = w;
                    }
                    Put::Full(b) => {
                        self.note(key, sent, now, draft);
                        return Put::Full(b);
                    }
                    Put::NoRoom(w) => out = w,
                }
            } else {
                // A control frame is wanted again and comes with the others.
                self.entries[i].channel.send_again(sent);
                self.settle(i, false, now, Vec::new());
            }
        }
        Put::Open(out)
    }

    /// STREAM frames, in the order of the scheduler.
    fn put_data(&mut self, now: u64, free: usize, writer: DataWriter, draft: &mut Draft) -> (r: Put)
        requires old(self).wf(), writer.wf(),
        ensures final(self).wf(), put_ok(r, writer),
    {
        let mut out = writer;
        let mut turns = out.room();
        while turns > 0
            invariant self.wf(), out.wf(), out.prefix() == writer.prefix(),
            decreases turns,
        {
            turns -= 1;
            let Next::Send(key) = self.scheduler.next(now, free, out.room()) else { return Put::Open(out) };
            let i = key as usize;
            if i >= self.entries.len() {
                continue;
            }
            let Some((sent, frame)) = self.entries[i].channel.piece() else { continue };
            match put(out, &frame) {
                Put::Open(w) => {
                    self.note(key, sent, now, draft);
                    out = w;
                }
                Put::Full(b) => {
                    self.note(key, sent, now, draft);
                    return Put::Full(b);
                }
                Put::NoRoom(w) => {
                    // An offer is as large as its frame, so this does not happen.
                    self.settle(i, false, now, Vec::new());
                    return Put::Open(w);
                }
            }
        }
        Put::Open(out)
    }

    // ---- Time ----

    /// When [`Session::on_timer`] must be called, if [`Session::transmit`] has nothing more to send.
    pub fn deadline(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures self.in_time(r),
    {
        let end = self.connection.deadline();
        if !self.is_alive() {
            return end;
        }
        let packets = earlier(self.received.deadline(), self.history.deadline(self.rtt.probe_delay(self.peer_delay)));
        let streams = earlier(self.timer, self.scheduler.next_deadline());
        earlier(earlier(end, self.wake), earlier(packets, streams))
    }

    /// Does what is due. Ask [`Session::transmit`] afterwards.
    pub fn on_timer(&mut self, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        match self.connection.on_timer(now) {
            Some(Due::Ping) => self.ping = true,
            Some(Due::End(cause)) => self.finish(cause),
            None => {}
        }
        if !self.is_alive() {
            return;
        }
        let wait = self.rtt.probe_delay(self.peer_delay);
        let due = match self.history.deadline(wait) { Some(t) => t <= now, None => false };
        if due {
            let mut lost = Vec::new();
            if let Timeout::Probe = self.history.on_timer(now, &self.rtt, &mut lost, wait) {
                self.probes = 2;
                self.probe_from = 0;
            }
            self.on_lost(now, &lost);
        }
        let due = match self.timer { Some(t) => t <= now, None => false };
        if due {
            self.on_stream_timers(now);
        }
        self.check_drained(now);
    }

    fn on_stream_timers(&mut self, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let mut next = None;
        let mut i = 0;
        while i < self.entries.len()
            invariant
                self.wf(),
                forall|k: int| 0 <= k < i && k < self.entries@.len() ==>
                    covers(next, (#[trigger] self.entries@[k]).deadline, 0),
            decreases self.entries.len() - i,
        {
            let due = match self.entries[i].deadline { Some(t) => t <= now, None => false };
            if due {
                let mut told = Vec::new();
                let r = self.entries[i].channel.on_timer(&self.config.timeouts, self.fragment, now, &mut told);
                self.settle(i, false, now, told);
                if r.is_err() {
                    self.end(now, Cause::ProtocolError);
                    return;
                }
            }
            if i < self.entries.len() {
                next = earlier(next, self.entries[i].deadline);
            }
            i += 1;
        }
        // Later than now in any case, so this cannot become a busy loop (P21).
        self.late = Ghost(after_spec(now, 1));
        self.timer = match next { Some(t) if t <= now => Some(after(now, 1)), t => t };
    }

    // ---- Inside ----

    /// It has not ended.
    pub fn is_alive(&self) -> (r: bool)
        ensures r == self.spec_alive(),
    {
        self.connection.is_connected() || self.connection.is_draining()
    }

    /// A stream has a frame that could go out or that is on its way.
    fn is_busy(&self) -> bool {
        self.busy > 0 || self.flying > 0
    }

    fn find(&self, number: u16) -> (r: Option<usize>)
        requires self.wf(),
        ensures r matches Some(i) ==> i < self.entries@.len() && self.entries@[i as int].number == number,
    {
        if number as usize >= self.table.len() {
            return None;
        }
        let n = self.table[number as usize];
        if n == 0 { None } else { Some(n as usize - 1) }
    }

    fn find_alive(&self, number: u16) -> (r: Option<usize>)
        requires self.wf(),
        ensures r matches Some(i) ==> i < self.entries@.len() && self.entries@[i as int].number == number,
    {
        if self.is_alive() { self.find(number) } else { None }
    }

    fn find_or_add(&mut self, number: u16) -> (r: Option<usize>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r matches Some(i) ==> i < final(self).entries@.len() && final(self).entries@[i as int].number == number,
    {
        if let Some(i) = self.find(number) {
            return Some(i);
        }
        let i = self.entries.len();
        if i >= 0x1_0000 {
            return None;
        }
        self.entries.push(Entry {
            number, channel: Channel::new(number), scheduled: false, queued: false, busy: false, loud: false, waits: false,
            deadline: None,
        });
        if number as usize >= self.table.len() {
            self.table.resize(number as usize + 1, 0);
        }
        let ghost table = self.table@;
        self.table[number as usize] = i as u32 + 1;
        proof {
            assert forall|n: int| 0 <= n < self.table@.len() && #[trigger] self.table@[n] != 0 implies
                self.table@[n] - 1 < self.entries@.len() && self.entries@[self.table@[n] - 1].number == n by {
                if n != number {
                    assert(self.table@[n] == table[n]);
                    assert(n < old(self).table@.len());
                    assert(old(self).table@[n] == table[n]);
                    assert(self.entries@[table[n] - 1] == old(self).entries@[table[n] - 1]);
                }
            }
        }
        Some(i)
    }

    /// Brings everything that depends on a stream up to date. `progress`: see [`Channel::settle`].
    fn settle(&mut self, i: usize, progress: bool, now: u64, told: Vec<StreamEvent>)
        requires old(self).wf_but(i as int), i < old(self).entries@.len(),
        ensures final(self).wf(), final(self).same_deadlines(*old(self), i as int),
    {
        let mut told = told;
        let r = self.entries[i].channel.settle(progress, &self.config.timeouts, self.fragment, now, &mut told);
        let number = self.entries[i].number;
        self.tell(number, told);
        let Ok(status) = r else {
            self.stop(now, Cause::ProtocolError);
            return;
        };
        self.enroll(i, &status);
        self.tally(i, &status);
        let busy = self.is_busy();
        if progress || busy != self.connection.is_busy() {
            self.connection.progress(busy, now);
        }
    }

    /// Gives a stream its place in the scheduler and in the queue for control frames.
    fn enroll(&mut self, i: usize, status: &Status)
        requires old(self).base(), i < old(self).entries@.len(),
        ensures
            final(self).base(), final(self).entries@.len() == old(self).entries@.len(),
            final(self).connection == old(self).connection, final(self).config == old(self).config,
            forall|k: int| 0 <= k < final(self).entries@.len() && k != i ==>
                #[trigger] final(self).entries@[k] == old(self).entries@[k],
            final(self).scheduler.knows_the_same(old(self).scheduler, i as int),
            ({
                let (was, e) = (old(self).entries@[i as int], final(self).entries@[i as int]);
                &&& e == (Entry { scheduled: e.scheduled, queued: e.queued, ..was })
                &&& e.scheduled == was.channel.spec_live()
                &&& e.scheduled ==> final(self).scheduler.known(i as int) == Some(status.offer)
                &&& status.control ==> e.queued
            }),
    {
        let key = i as u16;
        let live = self.entries[i].channel.is_live();
        let level = self.entries[i].channel.level();
        if live != self.entries[i].scheduled {
            if live {
                self.scheduler.add(key, level, self.entries[i].channel.rate());
            } else {
                self.scheduler.remove(key);
            }
            self.entries[i].scheduled = live;
        }
        if live {
            self.scheduler.offer(key, status.offer);
        }
        if status.control && !self.entries[i].queued {
            self.entries[i].queued = true;
            let ghost before = self.control;
            let l = index_of(level);
            self.control[l].push_back(key);
            proof { all_stay_queued(before, self.control, l as int, key); }
        }
    }

    /// Notes what a stream told about itself.
    fn tally(&mut self, i: usize, status: &Status)
        requires old(self).base(), i < old(self).entries@.len(),
        ensures
            final(self).base(), final(self).same_deadlines(*old(self), i as int),
            final(self).connection == old(self).connection, final(self).config == old(self).config,
            final(self).scheduler == old(self).scheduler,
            final(self).entries@ == old(self).entries@.update(i as int, Entry {
                busy: status.busy, loud: status.loud, waits: status.waits, deadline: status.deadline,
                ..old(self).entries@[i as int]
            }),
    {
        let ghost (t, k, most) = (self.tallies@, i as int, self.entries@.len() as int);
        self.busy = count(self.busy, self.entries[i].busy, status.busy, Ghost(t.busy), Ghost(k), Ghost(most));
        self.loud = count(self.loud, self.entries[i].loud, status.loud, Ghost(t.loud), Ghost(k), Ghost(most));
        self.waits = count(self.waits, self.entries[i].waits, status.waits, Ghost(t.waits), Ghost(k), Ghost(most));
        self.tallies = Ghost(Tallies {
            busy: recount(t.busy, k, status.busy),
            loud: recount(t.loud, k, status.loud),
            waits: recount(t.waits, k, status.waits),
        });
        self.entries[i].busy = status.busy;
        self.entries[i].loud = status.loud;
        self.entries[i].waits = status.waits;
        self.entries[i].deadline = status.deadline;
        self.timer = earlier(self.timer, status.deadline);
    }

    fn tell(&mut self, number: u16, told: Vec<StreamEvent>)
        ensures *final(self) == (Session { events: final(self).events, ..*old(self) }),
    {
        let mut k = 0;
        while k < told.len()
            invariant *self == (Session { events: self.events, ..*old(self) }),
            decreases told.len() - k,
        {
            self.events.push_back((number, told[k]));
            k += 1;
        }
    }

    /// A connection that closes ends when every stream ended and every control frame arrived.
    fn check_drained(&mut self, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        if self.loud == 0 {
            proof {
                let t = self.tallies@.loud;
                assert(t =~= Set::empty());
                assert forall|i: int| 0 <= i < self.entries@.len() && self.connection.alive() implies
                    !(#[trigger] self.entries@[i]).channel.status(self.config.timeouts).loud by {
                    assert(!t.contains(i));
                }
                assert(self.connection.alive() ==> self.all_quiet());
            }
            if let Some(cause) = self.connection.drained(now) {
                self.finish(cause);
            }
        }
    }

    /// The connection ended: every stream ends with the same cause.
    fn finish(&mut self, cause: Cause)
        requires old(self).base(), !old(self).connection.alive(),
        ensures
            final(self).wf(), !final(self).connection.alive(), final(self).same_deadlines(*old(self), -1),
    {
        self.ended = Some(cause);
        self.close = cause.close();
        let mut i = 0;
        while i < self.entries.len()
            invariant self.wf(), !self.connection.alive(), self.same_deadlines(*old(self), -1),
            decreases self.entries.len() - i,
        {
            let mut told = Vec::new();
            self.entries[i].channel.cut(cause, &mut told);
            let number = self.entries[i].number;
            self.tell(number, told);
            i += 1;
        }
    }
}

/// The packet is within the buffer of `writer`.
spec fn put_ok(r: Put, writer: DataWriter) -> bool {
    match r {
        Put::Open(w) | Put::NoRoom(w) => w.wf() && w.prefix() == writer.prefix(),
        Put::Full(_) => true,
    }
}

/// Writes a STREAM frame, without its length if it only fits like this.
fn put(writer: DataWriter, frame: &StreamFrame<'_>) -> (r: Put)
    requires writer.wf(),
    ensures put_ok(r, writer),
{
    let mut writer = writer;
    if writer.push(&Frame::Stream(*frame)).is_ok() {
        return Put::Open(writer);
    }
    match writer.finish_with(frame) {
        Ok(b) => Put::Full(b),
        Err(w) => Put::NoRoom(w),
    }
}

/// How fast a packet needs an acknowledgement, and if it has a CLOSE.
fn survey(frames: Frames<'_>) -> (r: (Need, bool)) {
    let mut frames = frames;
    let mut asks = Need::Nothing;
    let mut has_close = false;
    while let Some(frame) = frames.next_frame()
        decreases frames.left().len(),
    {
        asks = match (asks, need(&frame)) {
            (Need::AtOnce, _) | (_, Need::AtOnce) => Need::AtOnce,
            (Need::Later, _) | (_, Need::Later) => Need::Later,
            _ => Need::Nothing,
        };
        has_close = has_close || matches!(frame, Frame::Close { .. });
    }
    (asks, has_close)
}

fn translate(r: Result<(), OpenError>) -> Result<(), StreamError> {
    match r {
        Ok(()) => Ok(()),
        Err(OpenError::NumberBusy) => Err(StreamError::NumberBusy),
        Err(OpenError::NothingWaits) => Err(StreamError::NothingWaits),
        Err(OpenError::ZeroWindow) => Err(StreamError::BadConfig),
    }
}

} // verus!
