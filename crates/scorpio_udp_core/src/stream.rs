//! The life of one stream number: opening, closing and resetting (spec sections 6.1 and 6.4).
//!
//! A [`Stream`] knows no data. It is told how many fragments its own side sends in total and how many of the peer have
//! arrived, and it decides which control frames must go out. Each of them is either clear, wanted or on its way. It
//! stays with the stream until it is acknowledged, so a resend needs no copy of it.
//!
//! An *incarnation* is one life of the number, named by an epoch of each side.

use crate::seq::Epoch;
use crate::time::{after, MS};
#[cfg(verus_only)]
use crate::time::{after_spec, later};
use crate::wire::{Frame, Qos, Reason};
use vstd::prelude::*;

verus! {

/// The control frames that are sent until they are acknowledged. WINDOW is not one of them, see [`crate::flow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Opens or accepts.
    Open,
    /// Turns down.
    Refuse,
    /// No more messages.
    Fin,
    /// Everything of the peer arrived.
    Done,
    /// Ends at once.
    Reset,
}

/// Why a stream ended or an `open` failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Both sides sent everything and know that it arrived.
    Closed,
    /// The peer turned the stream down.
    Refused(Reason),
    /// The peer ended it at once.
    PeerReset(Reason),
    /// This side ended it at once, or gave up an `open`.
    Reset,
    /// The two sides opened it with different modes.
    QosMismatch,
    /// The peer did nothing for too long.
    Timeout,
    /// The peer sent something that is not allowed.
    ProtocolError,
}

/// What the application, or the part of the core that holds the data, must know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The peer wants to open the stream. Answer with [`Stream::accept`] or [`Stream::refuse`].
    Asked {
        /// Mode of the stream.
        qos: Qos,
        /// Receive window of the peer.
        window: u16,
    },
    /// The peer does not want the stream any more that it asked for.
    Withdrawn,
    /// An `open` worked.
    Opened {
        /// Receive window of the peer.
        window: u16,
    },
    /// The peer closes. No new messages may be queued, and [`Stream::finish`] is due as if this side had closed.
    PeerCloses,
    /// The stream is over, or an `open` failed.
    Ended(End),
    /// Two correct sides never get here. The connection must end with ProtocolError.
    Broken,
}

/// Why `open` or `accept` did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// The number is in use.
    NumberBusy,
    /// There is nothing to accept, the peer may have withdrawn it.
    NothingWaits,
    /// A receive window of 0.
    ZeroWindow,
}

/// What to do with a fragment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fragment {
    /// It belongs to another incarnation or to none.
    Ignore,
    /// It belongs to this stream.
    Take,
    /// It lies behind the end that the peer announced, so the stream was reset.
    Ended(End),
}

/// How long the peer may do nothing (spec section 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// After the OPEN was acknowledged.
    pub open: u64,
    /// While the stream closes.
    pub close: u64,
}

/// What the stream does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum Phase {
    /// No live incarnation. Frames of the last one may still be on their way.
    Idle,
    /// This side sent OPEN.
    Opening,
    /// Both sides sent OPEN.
    Open,
}

/// Where a control frame is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub enum Out {
    /// Not used, or acknowledged.
    Clear,
    /// It must go into a packet.
    Wanted,
    /// It is in a packet that is neither acknowledged nor lost.
    Flying,
}

/// An OPEN of the peer that has no answer yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct Waiting {
    pub epoch: Epoch,
    pub qos: Qos,
    pub window: u16,
    /// The answer is no, as soon as the number is free.
    pub refuse: Option<Reason>,
    /// The application knows about it.
    pub asked: bool,
}

/// An `open` that waits until the number is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct Want {
    pub qos: Qos,
    pub window: u16,
}

/// The state, visible to proofs only.
#[doc(hidden)]
pub ghost struct StreamV {
    pub next: Epoch,
    pub peer_next: Epoch,
    pub me: Epoch,
    pub peer: Epoch,
    pub phase: Phase,
    pub qos: Qos,
    pub closing: bool,
    pub end: Option<u64>,
    pub fin_given: bool,
    pub peer_end: Option<u64>,
    pub here: u64,
    pub done_given: bool,
    pub done_got: bool,
    pub open: Out,
    pub refuse: Out,
    pub fin: Out,
    pub done: Out,
    pub reset: Out,
    pub reset_later: bool,
    pub waiting: Option<Waiting>,
    pub want: Option<Want>,
    pub opened_at: Option<u64>,
    pub number: u16,
    pub window: u16,
    pub reset_reason: Reason,
    pub refuse_reason: Reason,
}

/// Who caused a step.
#[doc(hidden)]
pub ghost enum By {
    /// REFUSE of the peer for the epoch of this side.
    Refuse,
    /// RESET of the peer for the OPEN that waits.
    Reset,
    /// Anything else.
    Other,
}

/// One stream number of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stream {
    number: u16,
    /// Epoch of the next OPEN of this side.
    next: Epoch,
    /// Epoch of the next OPEN of the peer.
    peer_next: Epoch,
    /// Epoch of this side in the current or last incarnation. OPEN, FIN and RESET carry it.
    me: Epoch,
    /// Epoch of the peer in it, or in the OPEN that was turned down last. DONE and REFUSE carry it.
    peer: Epoch,
    phase: Phase,
    qos: Qos,
    /// Receive window of this side, for the OPEN.
    window: u16,
    /// No new messages are accepted.
    closing: bool,
    /// Number of fragments of this side, once it is known.
    end: Option<u64>,
    fin_given: bool,
    /// Number of fragments of the peer, once it is known.
    peer_end: Option<u64>,
    /// One more than the highest fragment that arrived.
    peer_high: u64,
    /// All fragments below arrived or were given up.
    here: u64,
    done_given: bool,
    done_got: bool,
    open: Out,
    refuse: Out,
    fin: Out,
    done: Out,
    reset: Out,
    /// A RESET that waits until the OPEN is acknowledged (R3).
    reset_later: bool,
    reset_reason: Reason,
    refuse_reason: Reason,
    waiting: Option<Waiting>,
    want: Option<Want>,
    /// When the last OPEN was given out.
    opened_at: Option<u64>,
    /// This side has data that it could send or that is on its way.
    busy: bool,
    /// When something of this stream last arrived or was acknowledged.
    since: u64,
}

/// Shortest time between two OPEN of the same number, so 256 epochs take longer than any packet lives (section 4).
pub const REOPEN_WAIT: u64 = 125 * MS;

impl StreamV {
    /// R1: every OPEN, REFUSE, FIN, DONE and RESET of this side is acknowledged, and there is no live incarnation.
    pub open spec fn free(self) -> bool {
        &&& self.phase is Idle
        &&& self.all_clear()
    }

    pub open spec fn all_clear(self) -> bool {
        self.open is Clear && self.refuse is Clear && self.fin is Clear && self.done is Clear && self.reset is Clear
            && !self.reset_later
    }

    /// The last OPEN is long enough ago.
    pub open spec fn rested(self, now: u64) -> bool {
        self.opened_at matches Some(t) ==> now >= after_spec(t, REOPEN_WAIT)
    }

    /// Something happens as soon as the number is free.
    pub open spec fn has_plan(self) -> bool {
        self.want is Some || self.waiting is Some && (self.waiting->0.refuse is Some || !self.waiting->0.asked)
    }

    /// What holds between any two calls.
    pub open spec fn wf(self) -> bool {
        &&& self.phase is Opening ==> {
            &&& self.refuse is Clear && self.fin is Clear && self.done is Clear && self.reset is Clear
            &&& !self.reset_later && self.waiting is None && !self.closing
            &&& self.end is None && !self.fin_given && self.peer_end is None && !self.done_given && !self.done_got
        }
        &&& self.phase is Open ==> {
            &&& self.refuse is Clear && self.reset is Clear && !self.reset_later
            &&& !(self.fin is Clear) ==> self.fin_given
            &&& !(self.done is Clear) ==> self.done_given
            &&& self.end is Some ==> self.closing && (self.open is Clear ==> self.fin_given)
            &&& self.peer_end is Some ==> self.closing
            &&& self.peer_end matches Some(e) ==> (self.here >= e ==> self.done_given)
            &&& !(self.fin_given && self.done_given && self.done_got)
        }
        // R2 and R3: FIN and RESET exist only after the OPEN was acknowledged.
        &&& !(self.phase is Idle) && self.fin_given ==> self.open is Clear && self.end is Some
        &&& !(self.phase is Idle) && self.done_given ==> self.peer_end is Some && self.here >= self.peer_end->0
        &&& !(self.phase is Idle) && self.done_got ==> self.fin_given
        &&& !(self.fin is Clear) || !(self.reset is Clear) ==> self.open is Clear
        &&& !(self.fin is Clear) ==> self.end is Some
        &&& self.reset_later ==> !(self.open is Clear) && self.reset is Clear
        // R1 for REFUSE.
        &&& !(self.refuse is Clear) ==> self.phase is Idle && self.open is Clear && self.fin is Clear
            && self.done is Clear && self.reset is Clear && !self.reset_later
        &&& self.want matches Some(w) ==> self.phase is Idle && w.window != 0
        &&& self.waiting matches Some(w) ==> (w.asked ==> self.free() && self.want is None && w.refuse is None)
    }

    /// The number has a live incarnation that the two epochs name.
    pub open spec fn live(self, peer: Epoch) -> bool {
        self.phase is Open && self.peer == peer
    }

    /// This side sent and received both FIN and DONE.
    pub open spec fn complete(self) -> bool {
        &&& self.fin_given && self.end is Some && self.open is Clear
        &&& self.done_given && self.peer_end is Some && self.here >= self.peer_end->0
        &&& self.done_got
    }
}

/// The epoch after `e`.
#[doc(hidden)]
pub open spec fn next_epoch(e: Epoch) -> Epoch { Epoch(((e.0 + 1) % 256) as u8) }

/// A frame starts its way.
#[doc(hidden)]
pub open spec fn starts(a: Out, b: Out) -> bool { a is Clear && !(b is Clear) }

/// The rules of section 6.1 for one step from `a` to `b`. Every method keeps them.
#[doc(hidden)]
pub open spec fn step(a: StreamV, b: StreamV, now: u64, by: By) -> bool {
    // R1 and section 4: an OPEN takes the next epoch, and only when the number is free and has rested.
    &&& (b.next != a.next || b.me != a.me || b.opened_at != a.opened_at || starts(a.open, b.open)) ==> {
        &&& a.free() && a.rested(now)
        &&& b.me == a.next && b.next == next_epoch(a.next) && b.opened_at == Some(now)
        &&& b.open is Wanted && !(b.phase is Idle)
    }
    &&& a.phase is Idle && !(b.phase is Idle) ==> b.next != a.next
    // R1: so does a REFUSE.
    &&& starts(a.refuse, b.refuse) ==> {
        &&& a.free() && b.phase is Idle && b.waiting is None
        &&& a.waiting is Some || b.peer_next != a.peer_next
    }
    // R2: both sides sent OPEN and the peer has the one of this side.
    &&& starts(a.fin, b.fin) ==> b.open is Clear && !(a.phase is Idle) && b.phase is Open
    // R3.
    &&& starts(a.reset, b.reset) ==> b.open is Clear && b.phase is Idle && (!(a.phase is Idle) || a.reset_later)
    // R4: an incarnation ends with FIN and DONE both ways, with a RESET of this side, or with a REFUSE of the peer.
    &&& !(a.phase is Idle) && b.phase is Idle ==> b.reset is Wanted || b.reset_later || a.phase is Opening && by is Refuse
        || a.phase is Open && b.complete()
    &&& starts(a.done, b.done) ==> a.phase is Open
    // Each frame is given once in an incarnation. Only its loss brings it back.
    &&& !(a.phase is Idle) && !(b.phase is Idle) && a.fin_given ==> b.fin_given && b.end == a.end && !starts(a.fin, b.fin)
    &&& !(a.phase is Idle) && !(b.phase is Idle) && a.done_given ==> b.done_given && !starts(a.done, b.done)
    // The peer opens in order, one epoch after the other, and no OPEN that was taken gets lost.
    &&& b.peer_next != a.peer_next ==> b.peer_next == next_epoch(a.peer_next) && {
        ||| waits(b, a.peer_next)
        ||| answered(a, b, a.peer_next)
        // Another mode: the RESET of this side is the answer.
        ||| a.phase is Opening && b.phase is Idle && (b.reset is Wanted || b.reset_later)
    }
    // R4 for an OPEN that waits: it is accepted, turned down, or the peer withdraws it.
    &&& a.waiting matches Some(w) ==> {
        ||| waits(b, w.epoch) && b.waiting->0.qos == w.qos && b.waiting->0.window == w.window
        ||| answered(a, b, w.epoch)
        ||| by is Reset && b.waiting is None
    }
}

/// The OPEN of the peer with this epoch has no answer yet.
#[doc(hidden)]
pub open spec fn waits(v: StreamV, epoch: Epoch) -> bool { v.waiting matches Some(w) && w.epoch == epoch }

/// In this step it became the live stream, or got a REFUSE.
#[doc(hidden)]
pub open spec fn answered(a: StreamV, b: StreamV, epoch: Epoch) -> bool {
    &&& b.waiting is None && b.peer == epoch
    &&& !(a.phase is Open) && b.phase is Open || starts(a.refuse, b.refuse)
}

/// The application has a stream or waits for one.
#[doc(hidden)]
pub open spec fn used(v: StreamV) -> bool { !(v.phase is Idle) || v.want is Some }

/// The end of a stream or of an `open` is told, and told once.
#[doc(hidden)]
pub open spec fn tells_end(a: StreamV, b: StreamV, r: Option<Notice>) -> bool {
    r is Some && r->0 is Ended <==> used(a) && !used(b)
}

/// `v` after the application called `open`.
#[doc(hidden)]
pub open spec fn wanting(v: StreamV, qos: Qos, window: u16) -> StreamV {
    StreamV {
        want: Some(Want { qos, window }),
        waiting: match v.waiting { Some(w) => Some(Waiting { asked: false, ..w }), None => None },
        ..v
    }
}

/// The application is asked about an OPEN of the peer once.
#[doc(hidden)]
pub open spec fn tells_ask(a: StreamV, b: StreamV, r: Option<Notice>) -> bool {
    &&& r is Some && r->0 is Asked <==> !asked(a) && asked(b)
    &&& r is Some && r->0 is Opened <==> !(a.phase is Open) && b.phase is Open
}

#[doc(hidden)]
pub open spec fn asked(v: StreamV) -> bool { v.waiting is Some && v.waiting->0.asked }

/// Where a frame of this kind is.
#[doc(hidden)]
pub open spec fn out(v: StreamV, kind: Kind) -> Out {
    match kind { Kind::Open => v.open, Kind::Refuse => v.refuse, Kind::Fin => v.fin, Kind::Done => v.done, Kind::Reset => v.reset }
}

/// The epoch that a frame of this kind carries: its own for OPEN, FIN and RESET, that of the peer for the answers.
#[doc(hidden)]
pub open spec fn carries(v: StreamV, kind: Kind) -> Epoch {
    match kind { Kind::Refuse | Kind::Done => v.peer, _ => v.me }
}

/// `v` without the frame that was acknowledged.
#[doc(hidden)]
pub open spec fn cleared(v: StreamV, kind: Kind, epoch: Epoch) -> StreamV {
    if carries(v, kind) == epoch { with_out(v, kind, Out::Clear) } else { v }
}

#[doc(hidden)]
pub open spec fn with_out(v: StreamV, kind: Kind, to: Out) -> StreamV {
    match kind {
        Kind::Open => StreamV { open: to, ..v },
        Kind::Refuse => StreamV { refuse: to, ..v },
        Kind::Fin => StreamV { fin: to, ..v },
        Kind::Done => StreamV { done: to, ..v },
        Kind::Reset => StreamV { reset: to, ..v },
    }
}

/// FIN and DONE are given out when their time has come, and the incarnation ends when both sides have both.
spec fn advanced(v: StreamV) -> StreamV {
    let f = v.end is Some && v.open is Clear && !v.fin_given;
    let d = v.peer_end is Some && v.here >= v.peer_end->0 && !v.done_given;
    let w = StreamV {
        fin_given: v.fin_given || f, fin: if f { Out::Wanted } else { v.fin },
        done_given: v.done_given || d, done: if d { Out::Wanted } else { v.done },
        ..v
    };
    if w.fin_given && w.done_given && w.done_got { StreamV { phase: Phase::Idle, ..w } } else { w }
}

/// The incarnation ends with a RESET.
#[doc(hidden)]
pub open spec fn killed(v: StreamV, reason: Reason) -> StreamV {
    if v.open is Clear { StreamV { phase: Phase::Idle, reset: Out::Wanted, reset_reason: reason, ..v } }
    else { StreamV { phase: Phase::Idle, reset_later: true, reset_reason: reason, ..v } }
}

proof fn nothing_happens(v: StreamV, now: u64)
    ensures step(v, v, now, By::Other),
{
}

proof fn still_wf(v: StreamV, kind: Kind)
    requires v.wf(), !(kind is Open), !(out(v, kind) is Clear),
    ensures with_out(v, kind, Out::Clear).wf(),
{
}

/// A frame that is acknowledged comes back only as the answer to another OPEN.
proof fn stays_clear(a: StreamV, b: StreamV, now: u64, kind: Kind)
    requires step(a, b, now, By::Other), a.wf(), b.peer_next == a.peer_next, out(a, kind) is Clear, !(kind is Open),
        a.free() || b == a,
    ensures out(b, kind) is Clear || kind is Refuse && a.waiting is Some && b.waiting is None,
{
}

/// `frame` is the control frame of this kind with this epoch.
#[doc(hidden)]
pub open spec fn is_frame(frame: Frame<'_>, kind: Kind, v: StreamV) -> bool {
    match kind {
        Kind::Open => frame == Frame::Open { stream: v.number, epoch: v.me, qos: v.qos, window: v.window },
        Kind::Refuse => frame == Frame::Refuse { stream: v.number, epoch: v.peer, reason: v.refuse_reason },
        Kind::Fin => frame matches Frame::Fin { stream, epoch, end } && stream == v.number && epoch == v.me
            && v.end is Some && end == v.end->0 % 0x1_0000_0000,
        Kind::Done => frame == Frame::Done { stream: v.number, epoch: v.peer },
        Kind::Reset => frame == Frame::Reset { stream: v.number, epoch: v.me, reason: v.reset_reason },
    }
}

impl View for Stream {
    type V = StreamV;
    closed spec fn view(&self) -> StreamV {
        StreamV {
            next: self.next, peer_next: self.peer_next, me: self.me, peer: self.peer, phase: self.phase, qos: self.qos,
            closing: self.closing, end: self.end, fin_given: self.fin_given, peer_end: self.peer_end, here: self.here,
            done_given: self.done_given, done_got: self.done_got, open: self.open, refuse: self.refuse, fin: self.fin,
            done: self.done, reset: self.reset, reset_later: self.reset_later, waiting: self.waiting, want: self.want,
            opened_at: self.opened_at, number: self.number, window: self.window, reset_reason: self.reset_reason,
            refuse_reason: self.refuse_reason,
        }
    }
}

impl Stream {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        self@.wf() && (!(self.phase is Idle) ==> self.window != 0)
    }

    /// A number that was never used in this connection.
    pub fn new(number: u16) -> (r: Self)
        ensures
            r.wf(), r@.free(), r@.next == Epoch(0), r@.peer_next == Epoch(0), !r@.has_plan(), r@.opened_at is None,
            r@.waiting is None, forall|t: Timeouts| #[trigger] r.spec_deadline(t) is None,
    {
        Stream {
            number, next: Epoch(0), peer_next: Epoch(0), me: Epoch(0), peer: Epoch(0), phase: Phase::Idle,
            qos: Qos::Unreliable, window: 0, closing: false, end: None, fin_given: false, peer_end: None, peer_high: 0,
            here: 0, done_given: false, done_got: false, open: Out::Clear, refuse: Out::Clear, fin: Out::Clear,
            done: Out::Clear, reset: Out::Clear, reset_later: false, reset_reason: Reason::Reset,
            refuse_reason: Reason::Refused, waiting: None, want: None, opened_at: None, busy: false, since: 0,
        }
    }

    // ---- What the application does ----

    /// Opens the stream, or joins the peer if it asked for the same. Waits if the number is not free yet.
    pub fn open(&mut self, qos: Qos, window: u16, now: u64) -> (r: Result<Option<Notice>, OpenError>)
        requires old(self).wf(),
        ensures
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            r matches Ok(n) ==> tells_end(wanting(old(self)@, qos, window), final(self)@, n)
                && tells_ask(wanting(old(self)@, qos, window), final(self)@, n),
            r is Err ==> *final(self) == *old(self),
            r is Err <==> window == 0 || !(old(self)@.phase is Idle) || old(self)@.want is Some,
    {
        if window == 0 {
            return Err(OpenError::ZeroWindow);
        }
        if !self.is_idle() || self.want.is_some() {
            return Err(OpenError::NumberBusy);
        }
        self.want = Some(Want { qos, window });
        if let Some(w) = self.waiting {
            // The answer to a stream that the application was asked about is this `open`.
            self.waiting = Some(Waiting { asked: false, ..w });
        }
        Ok(self.serve(now))
    }

    /// Accepts the stream that the peer asked for.
    pub fn accept(&mut self, window: u16, now: u64) -> (r: Result<(), OpenError>)
        requires old(self).wf(),
        ensures
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            r is Err ==> *final(self) == *old(self),
            r is Ok ==> final(self)@.live(old(self)@.waiting->0.epoch) && final(self)@.qos == old(self)@.waiting->0.qos,
    {
        if window == 0 {
            return Err(OpenError::ZeroWindow);
        }
        match self.waiting {
            Some(w) if w.asked && self.is_free(now) => {
                self.join(w, window, now);
                Ok(())
            }
            _ => Err(OpenError::NothingWaits),
        }
    }

    /// Turns down the stream that the peer asked for, now or as soon as the number is free. Without one it does nothing.
    pub fn refuse(&mut self, reason: Reason, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
    {
        let w = self.waiting?;
        self.waiting = Some(Waiting { refuse: Some(reason), asked: false, ..w });
        self.serve(now)
    }

    /// Accepts no new messages. The stream ends when everything arrived in both directions.
    ///
    /// Call [`Stream::finish`] once it is known how many fragments this side sends. A stream that is not open yet ends
    /// at once.
    pub fn close(&mut self, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            old(self)@.phase is Open ==> final(self)@.closing && final(self)@.phase is Open && r is None,
            old(self)@.phase is Opening ==> r == Some(Notice::Ended(End::Closed)) && final(self)@.reset_reason is Closed,
    {
        if self.want.is_some() {
            self.want = None;
            return Some(Notice::Ended(End::Closed));
        }
        match self.phase {
            Phase::Idle => None,
            Phase::Opening => Some(self.kill(Reason::Closed, End::Closed)),
            Phase::Open => {
                if !self.closing {
                    self.closing = true;
                    self.since = now;
                }
                None
            }
        }
    }

    /// This side sends `end` fragments in total. In the reliable modes this is known when the stream closes, in the
    /// best-effort modes after the last queued fragment left.
    pub fn finish(&mut self, end: u64, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
    {
        if !self.is_open() || self.end.is_some() {
            return None;
        }
        self.closing = true;
        self.end = Some(end);
        self.since = now;
        self.advance()
    }

    /// Ends the stream at once, or gives up an `open`.
    pub fn reset(&mut self) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Other),
            final(self)@.phase is Idle, final(self)@.want is None,
            r is Some ==> r == Some(Notice::Ended(End::Reset)),
            old(self)@.phase is Opening ==> final(self)@.reset_reason is Closed,
            old(self)@.phase is Open ==> final(self)@.reset_reason is Reset,
    {
        // Section 6.1: giving up an `open` tells the peer Closed.
        let reason = if self.is_opening() { Reason::Closed } else { Reason::Reset };
        self.stop(reason, End::Reset)
    }

    /// The peer broke a rule that another part checks, such as the limit or the flags of a fragment (section 9).
    pub fn violation(&mut self) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Other),
            final(self)@.phase is Idle, final(self)@.want is None,
            r is Some ==> r == Some(Notice::Ended(End::ProtocolError)),
            !(old(self)@.phase is Idle) ==> final(self)@.reset_reason is ProtocolError,
    {
        self.stop(Reason::ProtocolError, End::ProtocolError)
    }

    fn stop(&mut self, reason: Reason, end: End) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Other),
            final(self)@.phase is Idle, final(self)@.want is None,
            r is Some ==> r == Some(Notice::Ended(end)),
            !(old(self)@.phase is Idle) ==> final(self)@.reset_reason == reason,
    {
        if self.want.is_some() {
            self.want = None;
            return Some(Notice::Ended(end));
        }
        if self.is_idle() { None } else { Some(self.kill(reason, end)) }
    }

    // ---- What the peer sends ----

    /// OPEN of the peer. With `turn_down` the application is not asked, because the connection closes or too many
    /// streams wait.
    pub fn on_open(&mut self, epoch: Epoch, qos: Qos, window: u16, turn_down: Option<Reason>, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            // S1: an epoch is taken once.
            epoch != old(self)@.peer_next ==> *final(self) == *old(self) && r is None,
            // P18: only a second OPEN while one waits is an error.
            r is Some && r->0 is Broken <==> epoch == old(self)@.peer_next && old(self)@.waiting is Some,
            r is Some && r->0 is Broken ==> *final(self) == *old(self),
            epoch == old(self)@.peer_next && old(self)@.waiting is None ==> final(self)@.peer_next == next_epoch(epoch),
            // Section 6.1: an own `open` with another mode ends with QosMismatch on both sides.
            epoch == old(self)@.peer_next && old(self)@.waiting is None && old(self)@.phase is Opening ==>
                if old(self)@.qos == qos {
                    r == Some(Notice::Opened { window }) && final(self)@.phase is Open && final(self)@.peer == epoch
                } else {
                    r == Some(Notice::Ended(End::QosMismatch)) && final(self)@.reset_reason is QosMismatch
                },
    {
        if epoch.0 != self.peer_next.0 {
            return None;
        }
        if self.waiting.is_some() {
            // SPEC-GAP 6.1: the spec does not say what a second OPEN means. A correct peer never sends it.
            return Some(Notice::Broken);
        }
        self.peer_next = epoch.next();
        match self.phase {
            Phase::Opening => {
                if self.qos.to_byte() != qos.to_byte() {
                    return Some(self.kill(Reason::QosMismatch, End::QosMismatch));
                }
                self.phase = Phase::Open;
                self.peer = epoch;
                self.since = now;
                Some(Notice::Opened { window })
            }
            _ => {
                let refuse = if self.want.is_some() { None } else { turn_down };
                self.waiting = Some(Waiting { epoch, qos, window, refuse, asked: false });
                self.serve(now)
            }
        }
    }

    /// REFUSE of the peer.
    pub fn on_refuse(&mut self, epoch: Epoch, reason: Reason) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Refuse),
            !(old(self)@.phase is Opening && old(self)@.me == epoch) ==> *final(self) == *old(self) && r is None,
    {
        if !self.is_opening() || self.me.0 != epoch.0 {
            return None;
        }
        self.phase = Phase::Idle;
        Some(Notice::Ended(End::Refused(reason)))
    }

    /// RESET of the peer.
    pub fn on_reset(&mut self, epoch: Epoch, reason: Reason) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Reset),
            !old(self)@.live(epoch) && !(old(self)@.waiting matches Some(w) && w.epoch == epoch) ==>
                *final(self) == *old(self) && r is None,
            old(self)@.waiting matches Some(w) && w.epoch == epoch ==>
                final(self)@ == (StreamV { waiting: None, ..old(self)@ }) && (r is Some <==> asked(old(self)@)),
            // R4: the answer to a RESET is an own RESET.
            old(self)@.live(epoch) && !(old(self)@.waiting matches Some(w) && w.epoch == epoch) ==>
                final(self)@ == killed(old(self)@, Reason::Reset) && r == Some(Notice::Ended(End::PeerReset(reason))),
    {
        if let Some(w) = self.waiting {
            if w.epoch.0 == epoch.0 {
                self.waiting = None;
                return if w.asked { Some(Notice::Withdrawn) } else { None };
            }
        }
        if !self.is_live(epoch) {
            return None;
        }
        // SPEC-GAP 6.1: the spec does not name the reason of the answer.
        Some(self.kill(Reason::Reset, End::PeerReset(reason)))
    }

    /// FIN of the peer, which sends `end` fragments in total.
    pub fn on_fin(&mut self, epoch: Epoch, end: u64, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            !old(self)@.live(epoch) ==> *final(self) == *old(self) && r is None,
            // The part that holds the data learns once that it must finish.
            r is Some && r->0 is PeerCloses <==>
                old(self)@.live(epoch) && !old(self)@.closing && final(self)@.phase is Open,
            final(self)@.phase is Open ==> !old(self)@.live(epoch) || final(self)@.peer_end == Some(end),
    {
        if !self.is_live(epoch) {
            return None;
        }
        if let Some(e) = self.peer_end {
            if e != end {
                return Some(self.kill(Reason::ProtocolError, End::ProtocolError));
            }
            self.since = now;
            return None;
        }
        if end < self.peer_high {
            // SPEC-GAP 6.4: a fragment at or above `end` arrived before.
            return Some(self.kill(Reason::ProtocolError, End::ProtocolError));
        }
        let news = !self.closing;
        self.peer_end = Some(end);
        self.closing = true;
        self.since = now;
        let r = self.advance();
        if r.is_none() && news { Some(Notice::PeerCloses) } else { r }
    }

    /// DONE of the peer: it has every fragment of this side.
    pub fn on_done(&mut self, epoch: Epoch, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            !(old(self)@.phase is Open && old(self)@.me == epoch && old(self)@.fin_given) ==>
                *final(self) == *old(self) && r is None,
    {
        if !self.is_open() || self.me.0 != epoch.0 || !self.fin_given {
            return None;
        }
        self.done_got = true;
        self.since = now;
        self.advance()
    }

    /// A fragment of the peer arrived.
    pub fn on_fragment(&mut self, epoch: Epoch, seq: u64, now: u64) -> (r: Fragment)
        requires old(self).wf(),
        ensures
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            r is Ignore <==> !old(self)@.live(epoch),
            r is Ignore ==> *final(self) == *old(self),
            r is Take ==> final(self)@ == old(self)@ && (old(self)@.peer_end matches Some(e) ==> seq < e),
            r is Ended ==> final(self)@.phase is Idle,
    {
        if !self.is_live(epoch) {
            return Fragment::Ignore;
        }
        if let Some(e) = self.peer_end {
            if seq >= e {
                self.kill(Reason::ProtocolError, End::ProtocolError);
                return Fragment::Ended(End::ProtocolError);
            }
        }
        if seq >= self.peer_high {
            self.peer_high = seq.saturating_add(1);
        }
        self.since = now;
        Fragment::Take
    }

    /// Every fragment of the peer below `base` arrived or was given up. `base` is that of the receive window. Call this
    /// after every fragment, and when a timer of the receive window gave something up.
    pub fn received_below(&mut self, base: u64, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
    {
        if !self.is_open() || base <= self.here {
            return None;
        }
        self.here = base;
        self.since = now;
        self.advance()
    }

    // ---- What becomes of the frames ----

    /// The next control frame that must go into a packet. Call [`Stream::sent`] when it is in one.
    pub fn wanted(&self) -> (r: Option<(Kind, Frame<'static>)>)
        requires self.wf(),
        ensures
            r is None <==> forall|k: Kind| !(#[trigger] out(self@, k) is Wanted),
            r matches Some((kind, frame)) ==> out(self@, kind) is Wanted && is_frame(frame, kind, self@),
    {
        let stream = self.number;
        if self.open.is_wanted() {
            return Some((Kind::Open, Frame::Open { stream, epoch: self.me, qos: self.qos, window: self.window }));
        }
        if self.refuse.is_wanted() {
            return Some((Kind::Refuse, Frame::Refuse { stream, epoch: self.peer, reason: self.refuse_reason }));
        }
        if self.fin.is_wanted() {
            return Some((Kind::Fin, Frame::Fin { stream, epoch: self.me, end: self.fin_value() }));
        }
        if self.done.is_wanted() {
            return Some((Kind::Done, Frame::Done { stream, epoch: self.peer }));
        }
        if self.reset.is_wanted() {
            return Some((Kind::Reset, Frame::Reset { stream, epoch: self.me, reason: self.reset_reason }));
        }
        None
    }

    /// The frame from [`Stream::wanted`] is in a packet now.
    pub fn sent(&mut self, kind: Kind)
        requires old(self).wf(),
        ensures
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Other),
            out(final(self)@, kind) == if out(old(self)@, kind) is Wanted { Out::Flying } else { out(old(self)@, kind) },
            forall|k: Kind| k != kind ==> #[trigger] out(final(self)@, k) == out(old(self)@, k),
    {
        if self.out(kind).is_wanted() {
            self.set(kind, Out::Flying);
        }
    }

    /// A packet with this frame was lost. Also right for a probe, which sends the frame a second time.
    pub fn lost(&mut self, kind: Kind, epoch: Epoch)
        requires old(self).wf(),
        ensures
            final(self).wf(), forall|now: u64| step(old(self)@, final(self)@, now, By::Other),
            // Nothing that was acknowledged comes back, and nothing of an earlier incarnation counts.
            out(old(self)@, kind) is Flying && carries(old(self)@, kind) == epoch ==> out(final(self)@, kind) is Wanted,
            !(out(old(self)@, kind) is Flying && carries(old(self)@, kind) == epoch) ==> *final(self) == *old(self),
    {
        if self.carries(kind).0 == epoch.0 && self.out(kind).is_flying() {
            self.set(kind, Out::Wanted);
        }
    }

    /// A packet with this frame was acknowledged.
    pub fn acknowledged(&mut self, kind: Kind, epoch: Epoch, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(cleared(old(self)@, kind, epoch), final(self)@, now, By::Other),
            // Late and repeated acknowledgements change nothing.
            carries(old(self)@, kind) != epoch || out(old(self)@, kind) is Clear ==> *final(self) == *old(self) && r is None,
            // R3: the RESET that waited for the OPEN goes out now.
            kind is Open && epoch == old(self)@.me && old(self)@.reset_later ==>
                final(self)@.reset is Wanted && !final(self)@.reset_later,
            final(self)@.peer_next == old(self)@.peer_next,
            !(r is Some && r->0 is Broken),
            // An acknowledged frame never comes back. What goes out now belongs to the next life.
            carries(old(self)@, kind) == epoch ==> out(final(self)@, kind) is Clear
                || kind is Open && final(self)@.next != old(self)@.next
                || kind is Refuse && old(self)@.waiting is Some && final(self)@.waiting is None,
    {
        hide(step);
        if self.carries(kind).0 != epoch.0 || self.out(kind).is_clear() {
            proof { nothing_happens(cleared(self@, kind, epoch), now); }
            return None;
        }
        self.since = now;
        if kind.is_open() {
            return self.open_acknowledged(now);
        }
        let ghost before = *self;
        self.set(kind, Out::Clear);
        let ghost after = self@;
        assert(self.wf()) by { still_wf(before@, kind); }
        let r = self.serve(now);
        proof { stays_clear(after, self@, now, kind); }
        r
    }

    fn open_acknowledged(&mut self, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(), !(old(self)@.open is Clear),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(StreamV { open: Out::Clear, ..old(self)@ }, final(self)@, now, By::Other),
            old(self)@.reset_later ==> final(self)@.reset is Wanted && !final(self)@.reset_later,
            final(self)@.peer_next == old(self)@.peer_next,
            !(r is Some && r->0 is Broken),
            final(self)@.open is Clear || final(self)@.next != old(self)@.next,
    {
        self.open = Out::Clear;
        if self.reset_later {
            self.reset_later = false;
            self.reset = Out::Wanted;
            return None;
        }
        if self.is_open() {
            // The FIN waited for this. The stream cannot end here, because DONE is an answer to the FIN.
            return self.advance();
        }
        self.serve(now)
    }

    /// Something of the data or the WINDOW frames of this stream was queued, sent, acknowledged or stopped by a limit.
    ///
    /// `busy`: there is data that could be sent, waits only for its turn, or is on its way, or
    /// [`crate::flow::ReceiveLimit::is_busy`].
    pub fn data(&mut self, busy: bool, now: u64)
        requires old(self).wf(),
        ensures final(self).wf(), final(self)@ == old(self)@,
    {
        self.busy = busy;
        self.since = now;
    }

    // ---- Time ----

    /// When [`Stream::on_timer`] must be called.
    pub fn deadline(&self, t: &Timeouts) -> (r: Option<u64>)
        requires self.wf(),
        ensures r == self.spec_deadline(*t),
    {
        match self.phase {
            Phase::Idle => if self.has_plan() && self.all_clear() {
                Some(match self.opened_at { Some(at) => after(at, REOPEN_WAIT), None => 0 })
            } else {
                None
            },
            Phase::Opening => if self.open.is_clear() { Some(after(self.since, t.open)) } else { None },
            Phase::Open => if self.closing && !self.busy && self.all_clear() {
                Some(after(self.since, t.close))
            } else {
                None
            },
        }
    }

    #[doc(hidden)]
    pub closed spec fn spec_deadline(self, t: Timeouts) -> Option<u64> {
        match self.phase {
            Phase::Idle => if self@.has_plan() && self@.all_clear() {
                Some(match self.opened_at { Some(at) => after_spec(at, REOPEN_WAIT), None => 0 })
            } else {
                None
            },
            Phase::Opening => if self.open is Clear { Some(after_spec(self.since, t.open)) } else { None },
            Phase::Open => if self.closing && !self.busy && self@.all_clear() {
                Some(after_spec(self.since, t.close))
            } else {
                None
            },
        }
    }

    /// Does what is due. Calling it too early or too often does no harm.
    pub fn on_timer(&mut self, t: &Timeouts, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            // P21: afterwards the next deadline is later than now.
            later(final(self).spec_deadline(*t), now),
            later(old(self).spec_deadline(*t), now) ==> *final(self) == *old(self) && r is None,
            !(old(self)@.phase is Idle) && r is Some ==>
                r == Some(Notice::Ended(End::Timeout)) && final(self)@ == killed(old(self)@, Reason::Timeout),
    {
        match self.deadline(t) {
            Some(at) if at <= now => {}
            _ => return None,
        }
        if self.is_idle() { self.serve(now) } else { Some(self.kill(Reason::Timeout, End::Timeout)) }
    }

    // ---- Questions ----

    /// The stream is open and new messages may be queued.
    pub fn accepts_messages(&self) -> (r: bool)
        requires self.wf(),
        ensures r <==> self@.phase is Open && !self@.closing,
    {
        self.is_open() && !self.closing
    }

    /// R2: STREAM frames may be sent. The result is the epoch that they carry.
    pub fn may_send_data(&self) -> (r: Option<Epoch>)
        requires self.wf(),
        ensures
            r is Some <==> self@.phase is Open && self@.open is Clear,
            r matches Some(e) ==> e == self@.me,
    {
        if self.is_open() && self.open.is_clear() { Some(self.me) } else { None }
    }

    /// The epoch that data and WINDOW frames of this stream are about, if it is open: this side and the peer.
    pub fn epochs(&self) -> (r: Option<(Epoch, Epoch)>)
        requires self.wf(),
        ensures
            r is Some <==> self@.phase is Open,
            r matches Some((me, peer)) ==> me == self@.me && peer == self@.peer,
    {
        if self.is_open() { Some((self.me, self.peer)) } else { None }
    }

    /// Number of fragments of the peer, once it closed. In the best-effort modes the receiver gives up what is missing
    /// below it, and not only up to the highest fragment that arrived.
    pub fn peer_end(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures r == if self@.phase is Open { self@.peer_end } else { None },
    {
        if self.is_open() { self.peer_end } else { None }
    }

    /// Mode of the live stream.
    pub fn qos(&self) -> (r: Option<Qos>)
        requires self.wf(),
        ensures r is Some <==> !(self@.phase is Idle), r matches Some(q) ==> q == self@.qos,
    {
        if self.is_idle() { None } else { Some(self.qos) }
    }

    /// An OPEN of the peer waits here. The connection counts these for its limit.
    pub fn peer_waits(&self) -> (r: bool)
        ensures r <==> self@.waiting is Some,
    {
        self.waiting.is_some()
    }

    /// Nothing is live, wanted, waiting or on its way. A connection that closes waits for this (section 5.4).
    pub fn is_quiet(&self) -> (r: bool)
        requires self.wf(),
        ensures r <==> self@.free() && self@.want is None && self@.waiting is None,
    {
        self.is_idle() && self.all_clear() && self.want.is_none() && self.waiting.is_none()
    }

    // ---- Steps ----

    /// Does what waits for the number to become free.
    ///
    /// SPEC-GAP 6.1: a REFUSE waits for it as well (R1), like in the model of the spec.
    fn serve(&mut self, now: u64) -> (r: Option<Notice>)
        requires old(self).wf(),
        ensures
            tells_end(old(self)@, final(self)@, r), tells_ask(old(self)@, final(self)@, r),
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other),
            old(self)@.waiting is Some && old(self)@.waiting->0.refuse is Some ==> r is None,
            final(self)@.peer_next == old(self)@.peer_next,
            !(r is Some && r->0 is Broken),
            old(self)@.free() && old(self)@.rested(now) ==> !(final(self)@.has_plan() && final(self)@.free()),
            !(old(self)@.free() && old(self)@.rested(now) && old(self)@.has_plan()) ==> *final(self) == *old(self),
    {
        if !self.is_free(now) {
            return None;
        }
        if let Some(w) = self.waiting {
            if let Some(reason) = w.refuse {
                self.turn_down(w, reason);
                return None;
            }
            if let Some(want) = self.want {
                if want.qos.to_byte() == w.qos.to_byte() {
                    self.join(w, want.window, now);
                    return Some(Notice::Opened { window: w.window });
                }
                self.turn_down(w, Reason::QosMismatch);
                self.want = None;
                return Some(Notice::Ended(End::QosMismatch));
            }
            if w.asked {
                return None;
            }
            self.waiting = Some(Waiting { asked: true, ..w });
            return Some(Notice::Asked { qos: w.qos, window: w.window });
        }
        if let Some(want) = self.want {
            self.start(want.qos, want.window, now);
            self.phase = Phase::Opening;
        }
        None
    }

    /// Sends OPEN as the answer to the one that waits.
    fn join(&mut self, w: Waiting, window: u16, now: u64)
        requires
            old(self).wf(), old(self)@.free(), old(self)@.rested(now), old(self)@.waiting == Some(w), window != 0,
        ensures
            final(self).wf(), step(old(self)@, final(self)@, now, By::Other), final(self)@.phase is Open,
            final(self)@.peer == w.epoch, final(self)@.qos == w.qos, final(self)@.open is Wanted,
            final(self)@.peer_next == old(self)@.peer_next, final(self)@.waiting is None,
    {
        self.start(w.qos, window, now);
        self.waiting = None;
        self.peer = w.epoch;
        self.phase = Phase::Open;
    }

    /// Gives out the next OPEN. The caller sets the phase.
    fn start(&mut self, qos: Qos, window: u16, now: u64)
        ensures
            final(self)@ == (StreamV {
                me: old(self)@.next, next: next_epoch(old(self)@.next), opened_at: Some(now), qos, open: Out::Wanted,
                closing: false, end: None, fin_given: false, peer_end: None, here: 0, done_given: false, done_got: false,
                want: None, window, ..old(self)@
            }),
            final(self).window == window,
    {
        self.me = self.next;
        self.next = self.next.next();
        self.opened_at = Some(now);
        self.qos = qos;
        self.window = window;
        self.open = Out::Wanted;
        self.closing = false;
        self.end = None;
        self.fin_given = false;
        self.peer_end = None;
        self.peer_high = 0;
        self.here = 0;
        self.done_given = false;
        self.done_got = false;
        self.want = None;
        self.busy = false;
        self.since = now;
    }

    fn turn_down(&mut self, w: Waiting, reason: Reason)
        ensures
            final(self)@ == (StreamV {
                waiting: None, peer: w.epoch, refuse: Out::Wanted, refuse_reason: reason, ..old(self)@
            }),
            final(self).window == old(self).window,
    {
        self.waiting = None;
        self.peer = w.epoch;
        self.refuse = Out::Wanted;
        self.refuse_reason = reason;
    }

    /// Ends the live incarnation with a RESET. FIN and DONE that are not acknowledged stay, as R1 needs them.
    fn kill(&mut self, reason: Reason, end: End) -> (r: Notice)
        requires
            old(self).wf(), !(old(self)@.phase is Idle),
        ensures
            final(self).wf(), r == Notice::Ended(end), final(self)@ == killed(old(self)@, reason),
    {
        self.phase = Phase::Idle;
        self.reset_reason = reason;
        if self.open.is_clear() {
            self.reset = Out::Wanted;
        } else {
            self.reset_later = true;
        }
        Notice::Ended(end)
    }

    /// Gives out FIN and DONE when their time has come, and ends the stream when both sides have both.
    fn advance(&mut self) -> (r: Option<Notice>)
        requires
            old(self)@.phase is Open, old(self).window != 0, advanced(old(self)@).wf(),
        ensures
            final(self).wf(), final(self)@ == advanced(old(self)@),
            r == if final(self)@.phase is Open { None } else { Some(Notice::Ended(End::Closed)) },
    {
        if self.end.is_some() && !self.fin_given && self.open.is_clear() {
            self.fin_given = true;
            self.fin = Out::Wanted;
        }
        if let Some(e) = self.peer_end {
            if self.here >= e && !self.done_given {
                self.done_given = true;
                self.done = Out::Wanted;
            }
        }
        if self.fin_given && self.done_given && self.done_got {
            self.phase = Phase::Idle;
            return Some(Notice::Ended(End::Closed));
        }
        None
    }

    // ---- Small helpers ----

    fn is_idle(&self) -> (r: bool)
        ensures r <==> self@.phase is Idle,
    {
        matches!(self.phase, Phase::Idle)
    }

    fn is_opening(&self) -> (r: bool)
        ensures r <==> self@.phase is Opening,
    {
        matches!(self.phase, Phase::Opening)
    }

    fn is_open(&self) -> (r: bool)
        ensures r <==> self@.phase is Open,
    {
        matches!(self.phase, Phase::Open)
    }

    fn is_live(&self, peer: Epoch) -> (r: bool)
        ensures r <==> self@.live(peer),
    {
        self.is_open() && self.peer.0 == peer.0
    }

    fn all_clear(&self) -> (r: bool)
        ensures r <==> self@.all_clear(),
    {
        self.open.is_clear() && self.refuse.is_clear() && self.fin.is_clear() && self.done.is_clear()
            && self.reset.is_clear() && !self.reset_later
    }

    fn is_free(&self, now: u64) -> (r: bool)
        ensures r <==> self@.free() && self@.rested(now),
    {
        self.is_idle() && self.all_clear()
            && match self.opened_at { Some(at) => now >= after(at, REOPEN_WAIT), None => true }
    }

    fn has_plan(&self) -> (r: bool)
        ensures r <==> self@.has_plan(),
    {
        self.want.is_some() || match self.waiting { Some(w) => w.refuse.is_some() || !w.asked, None => false }
    }

    fn fin_value(&self) -> (r: u32)
        ensures self@.end matches Some(e) ==> r == e % 0x1_0000_0000,
    {
        match self.end { Some(e) => crate::seq::to_wire(e), None => 0 }
    }

    fn out(&self, kind: Kind) -> (r: Out)
        ensures r == out(self@, kind),
    {
        match kind {
            Kind::Open => self.open,
            Kind::Refuse => self.refuse,
            Kind::Fin => self.fin,
            Kind::Done => self.done,
            Kind::Reset => self.reset,
        }
    }

    fn carries(&self, kind: Kind) -> (r: Epoch)
        ensures r == carries(self@, kind),
    {
        match kind { Kind::Refuse | Kind::Done => self.peer, _ => self.me }
    }

    // One function for each frame, because the solver does not get through all of them at once.
    fn set(&mut self, kind: Kind, to: Out)
        ensures final(self)@ == with_out(old(self)@, kind, to),
    {
        match kind {
            Kind::Open => self.set_open(to),
            Kind::Refuse => self.set_refuse(to),
            Kind::Fin => self.set_fin(to),
            Kind::Done => self.set_done(to),
            Kind::Reset => self.set_reset(to),
        }
    }

    fn set_open(&mut self, to: Out)
        ensures final(self)@ == with_out(old(self)@, Kind::Open, to),
    {
        self.open = to;
    }

    fn set_refuse(&mut self, to: Out)
        ensures final(self)@ == with_out(old(self)@, Kind::Refuse, to),
    {
        self.refuse = to;
    }

    fn set_fin(&mut self, to: Out)
        ensures final(self)@ == with_out(old(self)@, Kind::Fin, to),
    {
        self.fin = to;
    }

    fn set_done(&mut self, to: Out)
        ensures final(self)@ == with_out(old(self)@, Kind::Done, to),
    {
        self.done = to;
    }

    fn set_reset(&mut self, to: Out)
        ensures final(self)@ == with_out(old(self)@, Kind::Reset, to),
    {
        self.reset = to;
    }
}

impl Out {
    fn is_clear(self) -> (r: bool)
        ensures r <==> self is Clear,
    {
        matches!(self, Out::Clear)
    }

    fn is_wanted(self) -> (r: bool)
        ensures r <==> self is Wanted,
    {
        matches!(self, Out::Wanted)
    }

    fn is_flying(self) -> (r: bool)
        ensures r <==> self is Flying,
    {
        matches!(self, Out::Flying)
    }
}

impl Kind {
    fn is_open(self) -> (r: bool)
        ensures r <==> self is Open,
    {
        matches!(self, Kind::Open)
    }
}

} // verus!
