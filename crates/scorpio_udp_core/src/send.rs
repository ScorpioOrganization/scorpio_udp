//! What one stream does with messages that the application sends: the queue, cutting, the send limit of the peer, and
//! sending again.
//!
//! A number is given to a message when it starts to be sent. A started message always goes out to its end. In the
//! reliable modes each fragment stays here until the packet with it was acknowledged. In the best-effort modes it
//! counts as done when it is in a packet.

// Verus has no contract for `VecDeque::is_empty`.
#![allow(clippy::len_zero)]

use crate::fragment::*;
#[cfg(verus_only)]
use crate::reassembly::cut;
use crate::reassembly::SlotV;
#[cfg(verus_only)]
use crate::receive::{lossless, reliable};
use crate::wire::Qos;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use vstd::prelude::*;
use vstd::slice::slice_subrange;

verus! {

/// A message that is sent. It is shared, so it can go to several peers without a copy.
pub type Payload = Arc<Vec<u8>>;

/// Why `send` did not accept a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// There is no room now.
    Full,
    /// It could never leave: it has more fragments than the window of the peer.
    TooLarge,
    /// The stream was closed.
    Closed,
}

/// What a STREAM frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece<'a> {
    /// Its number.
    pub seq: u64,
    /// It is the first fragment of its message.
    pub first: bool,
    /// It is the last fragment of its message.
    pub last: bool,
    /// The bytes.
    pub data: &'a [u8],
}

/// What the stream wants to send next, for the choice between streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    /// Payload bytes of the next fragment.
    pub bytes: usize,
    /// The next fragment starts a new message of this many bytes.
    pub message: Option<usize>,
}

/// A message and how it is cut.
struct Queued {
    data: Payload,
    cut: Fragmentation,
}

/// A message that has numbers.
struct Started {
    start: u64,
    m: Queued,
}

#[derive(Clone, Copy)]
enum Mark {
    OnWay,
    Lost,
    Done,
}

enum Step {
    Again(u64),
    Continue,
    Start,
    Nothing,
}

/// The sending side of one stream.
pub struct Send {
    qos: Qos,
    /// Window of the peer.
    window: u64,
    /// The most fragments that wait or are not acknowledged, in the reliable modes.
    room: u64,
    /// The most fragments that wait for the first time they are sent, in the modes that lose nothing.
    unsent: u64,
    /// The most messages that wait, in the other modes.
    depth: usize,
    payload: usize,
    waiting: VecDeque<Queued>,
    /// Fragments of all waiting messages.
    behind: u64,
    /// Messages with a number that are not done yet.
    started: VecDeque<Started>,
    /// All fragments below are done.
    low: u64,
    /// The next fragment that goes out for the first time.
    cursor: u64,
    /// The number after the last started message.
    next: u64,
    /// The fragments from `low` to `cursor`.
    marks: VecDeque<Mark>,
    /// Numbers of lost fragments. The first one is still lost.
    again: VecDeque<u64>,
    /// The peer allows numbers below this.
    limit: u64,
    /// For each started message that the application of the peer may not have yet, the number after it.
    unconfirmed: VecDeque<u64>,
    closed: bool,
    /// What the stream sends under each number. For the proof only.
    stream: Ghost<spec_fn(int) -> SlotV>,
    /// Every message that was started, with its first number. For the proof only.
    log: Ghost<Seq<(int, Seq<u8>)>>,
    /// Every message that was accepted, without those that [`Send::drop_waiting`] dropped. For the proof only.
    accepted: Ghost<Seq<Seq<u8>>>,
}

impl Queued {
    spec fn count(self) -> int { count_spec(self.data@.len() as int, self.cut.spec_payload()) }

    spec fn wf(self, payload: usize) -> bool {
        self.cut.spec_payload() == payload && self.cut.spec_len() == self.data@.len() && 1 <= self.count() <= usize::MAX
    }
}

/// Fragment `i` of a message.
#[doc(hidden)]
pub open spec fn fragment_of(message: Seq<u8>, payload: int, i: int) -> SlotV {
    SlotV::Held { first: i == 0, last: i + 1 == count_spec(message.len() as int, payload), payload: cut(message, payload, i) }
}

/// Ends of messages, each higher than the one before, that the limit did not confirm yet.
spec fn unconfirmed_ok(ends: Seq<u64>, taken: int, next: int) -> bool {
    &&& forall|i: int| 0 <= i < ends.len() ==> taken < #[trigger] ends[i] <= next
    &&& forall|i: int, j: int| 0 <= i < j < ends.len() ==> #[trigger] ends[i] < #[trigger] ends[j]
}

/// The logs and the queue agree.
spec fn logs_ok(log: Seq<(int, Seq<u8>)>, accepted: Seq<Seq<u8>>, waiting: Seq<Queued>, qos: Qos) -> bool {
    &&& lossless(qos) ==> accepted == sent_part(log) + waiting_part(waiting)
    &&& waiting.len() > 0 ==> accepted.len() > 0 && accepted.last() == waiting.last().data@
    &&& waiting.len() == 0 && accepted.len() > 0 ==> log.len() > 0 && accepted.last() == log.last().1
}

spec fn total(q: Seq<Queued>) -> int
    decreases q.len(),
{
    if q.len() == 0 { 0 } else { total(q.drop_last()) + q.last().count() }
}

/// The started messages follow each other without a gap, and the stream has their fragments.
spec fn started_ok(s: Seq<Started>, low: int, next: int, payload: usize, stream: spec_fn(int) -> SlotV) -> bool {
    &&& s.len() == 0 ==> low == next
    &&& s.len() > 0 ==> s[0].start <= low < s[0].start + s[0].m.count()
    &&& s.len() > 0 ==> s.last().start + s.last().m.count() == next
    &&& forall|i: int| 0 <= i < s.len() ==> (#[trigger] s[i]).m.wf(payload)
    &&& forall|i: int, j: int| 0 <= i < j < s.len() ==>
        (#[trigger] s[i]).start + s[i].m.count() <= (#[trigger] s[j]).start
    &&& forall|i: int| 0 <= i < s.len() - 1 ==> (#[trigger] s[i]).start + s[i].m.count() == s[i + 1].start
    &&& forall|i: int, k: int| 0 <= i < s.len() && 0 <= k < s[i].m.count() ==>
        stream(s[i].start + k) == #[trigger] fragment_of(s[i].m.data@, payload as int, k)
}

spec fn again_ok(again: Seq<u64>, marks: Seq<Mark>, low: int) -> bool {
    &&& again.len() > 0 ==> low <= again[0] && marks[again[0] - low] is Lost
    &&& all_known(again, marks, low)
}

/// Every lost fragment is in `again`. Others can be there too, if their acknowledgement came late.
spec fn all_known(again: Seq<u64>, marks: Seq<Mark>, low: int) -> bool {
    &&& forall|j: int| 0 <= j < again.len() ==> #[trigger] again[j] < low + marks.len()
    &&& forall|k: int| 0 <= k < marks.len() && #[trigger] marks[k] is Lost ==> again.contains((low + k) as u64)
}

/// Message `i` starts where the one before ended, the first one at 0.
#[doc(hidden)]
pub open spec fn continues(log: Seq<(int, Seq<u8>)>, payload: int, i: int) -> bool {
    log[i].0 == if i == 0 { 0 } else { log[i - 1].0 + count_spec(log[i - 1].1.len() as int, payload) }
}

/// The log is what the stream sends: whole messages, one behind the other.
#[doc(hidden)]
pub open spec fn log_matches(log: Seq<(int, Seq<u8>)>, stream: spec_fn(int) -> SlotV, payload: int, next: int) -> bool {
    &&& forall|i: int| 0 <= i < log.len() ==> #[trigger] continues(log, payload, i)
    &&& next == if log.len() == 0 { 0 } else { log.last().0 + count_spec(log.last().1.len() as int, payload) }
    &&& forall|i: int, k: int| 0 <= i < log.len() && 0 <= k < count_spec(log[i].1.len() as int, payload) ==>
        stream(log[i].0 + k) == #[trigger] fragment_of(log[i].1, payload, k)
    &&& forall|q: int| q < 0 || q >= next ==> #[trigger] stream(q) is Empty
}

impl Send {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.wf_inside()
        &&& self.marks@.len() > 0 ==> !(self.marks@[0] is Done)
        &&& !reliable(self.qos) ==> self.low == self.cursor
    }

    /// What holds while `low` still has to move.
    spec fn wf_inside(self) -> bool {
        &&& self.payload > 0 && self.depth >= 1 && self.window >= 1
        &&& self.low <= self.cursor <= self.next
        &&& self.marks@.len() == self.cursor - self.low
        &&& started_ok(self.started@, self.low as int, self.next as int, self.payload, self.stream@)
        // Only the last started message is not out completely.
        &&& self.started@.len() > 0 ==> self.started@.last().start <= self.cursor
        &&& again_ok(self.again@, self.marks@, self.low as int)
        &&& forall|i: int| 0 <= i < self.waiting@.len() ==> (#[trigger] self.waiting@[i]).wf(self.payload)
        &&& self.behind == total(self.waiting@)
        &&& self.next + self.behind <= u64::MAX
        &&& reliable(self.qos) ==> self.cursor <= self.limit
        // What the peer announces is never more than a correct peer can. So `unconfirmed` stays small.
        &&& self.window <= self.limit <= self.cursor + self.window
        &&& unconfirmed_ok(self.unconfirmed@, self.limit - self.window, self.next as int)
        // P3 needs this: `room` is less than 2^30.
        &&& self.room < 0x4000_0000
        &&& self.window < 0x4000_0000
        &&& reliable(self.qos) ==> self.next - self.low <= self.most() && self.behind <= self.most()
        &&& lossless(self.qos) ==> self.next - self.low + self.behind <= self.most()
        &&& !lossless(self.qos) ==> self.waiting@.len() <= self.depth
        &&& self.qos is ReliableLatestOnly ==> self.depth == 1
        &&& log_matches(self.log@, self.stream@, self.payload as int, self.next as int)
        &&& logs_ok(self.log@, self.accepted@, self.waiting@, self.qos)
    }

    /// One message can be larger than `room`, but not larger than the window.
    spec fn most(self) -> int { if self.room > self.window { self.room as int } else { self.window as int } }

    #[doc(hidden)]
    pub closed spec fn spec_qos(self) -> Qos { self.qos }

    #[doc(hidden)]
    pub closed spec fn spec_limit(self) -> int { self.limit as int }

    #[doc(hidden)]
    pub closed spec fn spec_next(self) -> int { self.next as int }

    #[doc(hidden)]
    pub closed spec fn spec_low(self) -> int { self.low as int }

    #[doc(hidden)]
    pub closed spec fn spec_cursor(self) -> int { self.cursor as int }

    #[doc(hidden)]
    pub closed spec fn spec_window(self) -> int { self.window as int }

    /// The value for FIN.
    #[doc(hidden)]
    pub closed spec fn spec_final(self) -> Option<int> {
        if self.closed { Some(self.next + self.behind) } else { None }
    }

    #[doc(hidden)]
    pub closed spec fn spec_payload(self) -> int { self.payload as int }

    /// What goes out under each number. It never changes once it is set, so a resend is the same fragment.
    #[doc(hidden)]
    pub closed spec fn stream(self) -> spec_fn(int) -> SlotV { self.stream@ }

    #[doc(hidden)]
    pub closed spec fn log(self) -> Seq<(int, Seq<u8>)> { self.log@ }

    #[doc(hidden)]
    pub closed spec fn accepted(self) -> Seq<Seq<u8>> { self.accepted@ }

    #[doc(hidden)]
    pub closed spec fn is_empty(self) -> bool { self.waiting@.len() == 0 }

    /// Fragment `q` was sent and is not acknowledged, so its data is still here (P9).
    #[doc(hidden)]
    pub closed spec fn pending(self, q: int) -> bool {
        self.low <= q < self.cursor && !(self.marks@[q - self.low] is Done)
    }

    /// Fragment `q` has to be sent again.
    #[doc(hidden)]
    pub closed spec fn is_lost(self, q: int) -> bool {
        self.low <= q < self.cursor && self.marks@[q - self.low] is Lost
    }

    /// What no event changes and what only grows.
    #[doc(hidden)]
    pub closed spec fn follows(self, old: Self) -> bool {
        &&& self.qos == old.qos
        &&& self.payload == old.payload
        &&& self.next >= old.next
        &&& self.low >= old.low
        &&& self.limit >= old.limit
        // `final` in a FIN stays right.
        &&& old.closed ==> self.closed && self.next + self.behind == old.next + old.behind
        &&& old.log@.is_prefix_of(self.log@)
        &&& forall|q: int| q < old.next ==> #[trigger] self.stream@(q) == old.stream@(q)
    }

    #[doc(hidden)]
    pub proof fn keeps_stream(self, old: Self)
        requires self.follows(old),
        ensures forall|q: int| q < old.spec_next() ==> #[trigger] self.stream()(q) == old.stream()(q),
    {
    }

    #[doc(hidden)]
    pub proof fn keeps_all(self, old: Self)
        requires self.follows(old),
        ensures
            self.spec_qos() == old.spec_qos(), self.spec_payload() == old.spec_payload(),
            old.spec_final() is Some ==> self.spec_final() == old.spec_final(),
    {
    }

    #[doc(hidden)]
    pub proof fn next_is_natural(self)
        ensures self.spec_next() >= 0,
    {
    }

    /// What was sent keeps to the limit of the peer, and a number always fits into 64 bits.
    #[doc(hidden)]
    pub proof fn keeps_to_limit(self)
        requires self.wf(),
        ensures
            reliable(self.spec_qos()) ==> self.spec_cursor() <= self.spec_limit(),
            self.spec_cursor() <= self.spec_next() <= u64::MAX,
    {
    }

    /// When the FIN covers only what has a number, nothing waits.
    #[doc(hidden)]
    pub proof fn final_is_all(self)
        requires self.wf(), self.spec_final() is Some,
        ensures self.spec_final()->0 >= self.spec_next(), self.spec_final()->0 == self.spec_next() ==> self.is_empty(),
    {
        totals(self.waiting@);
        if self.waiting@.len() > 0 { assert(self.waiting@[0].count() >= 1); }
    }

    /// What the messages mean for the peer: together with the promises of [`crate::receive`] this gives P4 and P6 from
    /// one application to the other.
    pub proof fn promises(self)
        requires self.wf(),
        ensures
            log_matches(self.log(), self.stream(), self.spec_payload(), self.spec_next()),
            // Nothing that was accepted is lost or reordered.
            lossless(self.spec_qos()) && self.is_empty() ==> self.accepted() == sent_part(self.log()),
            // The newest message is never dropped, except by `drop_waiting`.
            self.is_empty() && self.accepted().len() > 0 ==>
                self.log().len() > 0 && self.accepted().last() == self.log().last().1,
    {
        if self.waiting@.len() == 0 {
            assert(waiting_part(self.waiting@) =~= Seq::<Seq<u8>>::empty());
            assert(sent_part(self.log@) + waiting_part(self.waiting@) =~= sent_part(self.log@));
        }
    }

    /// `window` is the receive window of the peer, `room` the size of the own buffer in fragments and
    /// `unsent` the most that wait there to be sent for the first time (RELIABLE_UNORDERED and RELIABLE_ORDERED),
    /// `depth` the most waiting messages (UNRELIABLE), `payload` the most bytes in one fragment. `None` if
    /// one of them other than `unsent` is 0 or `room` is 2^30 or more.
    ///
    /// A message for which `room` or `unsent` is too small is taken when nothing else is in the way.
    pub fn new(qos: Qos, window: u16, room: u32, unsent: u32, depth: u16, payload: usize) -> (r: Option<Self>)
        ensures
            r matches Some(s) ==> {
                &&& s.wf() && s.spec_qos() == qos && s.spec_payload() == payload && s.spec_next() == 0
                &&& s.log().len() == 0 && s.accepted().len() == 0 && s.spec_limit() == window && payload > 0
            },
    {
        if window == 0 || room == 0 || room >= 0x4000_0000 || depth == 0 || payload == 0 {
            return None;
        }
        let depth = match qos {
            Qos::LatestOnly | Qos::ReliableLatestOnly => 1,
            _ => depth as usize,
        };
        let r = Send {
            qos,
            window: window as u64,
            room: room as u64,
            unsent: unsent as u64,
            depth,
            payload,
            waiting: VecDeque::new(),
            behind: 0,
            started: VecDeque::new(),
            low: 0,
            cursor: 0,
            next: 0,
            marks: VecDeque::new(),
            again: VecDeque::new(),
            limit: window as u64,
            unconfirmed: VecDeque::new(),
            closed: false,
            stream: Ghost(|q: int| SlotV::Empty),
            log: Ghost(Seq::empty()),
            accepted: Ghost(Seq::empty()),
        };
        proof { assert(r.accepted@ =~= sent_part(r.log@) + waiting_part(r.waiting@)); }
        Some(r)
    }

    fn is_reliable(&self) -> (r: bool)
        ensures r == reliable(self.qos),
    {
        matches!(self.qos, Qos::ReliableUnordered | Qos::ReliableOrdered | Qos::ReliableLatestOnly)
    }

    fn is_lossless(&self) -> (r: bool)
        ensures r == lossless(self.qos),
    {
        matches!(self.qos, Qos::ReliableUnordered | Qos::ReliableOrdered)
    }

    /// There is room for `count` more fragments.
    fn has_room(&self, count: u64) -> (r: bool)
        requires self.wf(),
        ensures
            !lossless(self.qos) ==> r,
            r && lossless(self.qos) && count <= self.window ==> self.next - self.low + self.behind + count <= self.most(),
    {
        if !self.is_lossless() {
            return true;
        }
        let unsent = self.next - self.cursor + self.behind;
        let held = self.next - self.low + self.behind;
        (held == 0 || count <= self.room.saturating_sub(held)) && (unsent == 0 || count <= self.unsent.saturating_sub(unsent))
    }

    /// `send` would not answer Full for a message of `size` bytes.
    pub fn fits(&self, size: usize) -> (r: bool)
        requires self.wf(),
    {
        match Fragmentation::new(size, self.payload) {
            Some(cut) => self.has_room(cut.count() as u64),
            None => true,
        }
    }

    /// Accepts a message as a whole, or gives it back. In the modes that lose messages this can drop the oldest one
    /// that waits.
    pub fn send(&mut self, data: Payload) -> (r: Result<(), (SendError, Payload)>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)),
            r is Ok ==> final(self).accepted() == old(self).accepted().push(data@),
            r matches Err((e, back)) ==> back == data && *final(self) == *old(self)
                && (!lossless(old(self).spec_qos()) ==> !(e is Full)),
            forall|q: int| old(self).pending(q) ==> #[trigger] final(self).pending(q),
    {
        if self.closed {
            return Err((SendError::Closed, data));
        }
        let Some(cut) = Fragmentation::new(data.len(), self.payload) else { return Err((SendError::Closed, data)); };
        let count = cut.count() as u64;
        if count > self.window || count > u64::MAX - self.next - self.behind {
            return Err((SendError::TooLarge, data));
        }
        if !self.has_room(count) {
            return Err((SendError::Full, data));
        }
        proof { totals(self.waiting@); }
        if !self.is_lossless() && self.waiting.len() >= self.depth {
            if let Some(old_one) = self.waiting.pop_front() {
                self.behind -= old_one.cut.count() as u64;
            }
        }
        let m = Queued { data, cut };
        let ghost kept = self.waiting@;
        let ghost gm = m;
        self.waiting.push_back(m);
        self.behind += count;
        self.accepted = Ghost(self.accepted@.push(data@));
        proof {
            let q = old(self).waiting@;
            assert(self.waiting@.drop_last() =~= kept);
            totals(self.waiting@);
            assert(gm.wf(self.payload));
            if lossless(self.qos) {
                assert(self.accepted@ =~= sent_part(self.log@) + waiting_part(self.waiting@));
            }
            assert(forall|i: int| 0 <= i < self.waiting@.len() ==> (#[trigger] self.waiting@[i]).wf(self.payload));
        }
        Ok(())
    }

    /// This stream may use the next number.
    spec fn is_open(self) -> bool { !reliable(self.qos) || self.cursor < self.limit }

    spec fn spec_step(self) -> Step {
        if self.again@.len() > 0 { Step::Again(self.again@[0]) }
        else if !self.is_open() { Step::Nothing }
        else if self.cursor < self.next { Step::Continue }
        else if self.waiting@.len() > 0 && (self.qos is ReliableLatestOnly ==> self.low == self.next) { Step::Start }
        else { Step::Nothing }
    }

    /// What has to go out next: lost fragments, then the rest of the started message, then a new one.
    fn step(&self) -> (r: Step)
        ensures r == self.spec_step(),
    {
        if self.again.len() > 0 {
            Step::Again(self.again[0])
        } else if self.is_reliable() && self.cursor >= self.limit {
            Step::Nothing
        } else if self.cursor < self.next {
            Step::Continue
        } else if self.waiting.len() > 0 && (self.low == self.next || !matches!(self.qos, Qos::ReliableLatestOnly)) {
            Step::Start
        } else {
            Step::Nothing
        }
    }

    /// The number and the content of the fragment that goes out next.
    #[doc(hidden)]
    pub closed spec fn coming(self) -> Option<(int, SlotV)> {
        match self.spec_step() {
            Step::Again(q) => Some((q as int, self.stream@(q as int))),
            Step::Continue => Some((self.cursor as int, self.stream@(self.cursor as int))),
            Step::Start => Some((self.next as int, fragment_of(self.waiting@[0].data@, self.payload as int, 0))),
            Step::Nothing => None,
        }
    }

    /// The fragment that goes out next. Call `sent` when it is in a packet.
    pub fn next(&self) -> (r: Option<Piece<'_>>)
        requires self.wf(),
        ensures
            r is Some <==> self.coming() is Some,
            r is Some <==> self.spec_ready() is Some,
            r matches Some(p) ==> {
                &&& self.coming() == Some((p.seq as int, SlotV::Held { first: p.first, last: p.last, payload: p.data@ }))
                &&& reliable(self.spec_qos()) ==> p.seq < self.spec_limit()
                &&& p.data@.len() <= self.spec_payload()
            },
            // Everything lost goes out again, no matter what else waits.
            r is None ==> forall|q: int| !#[trigger] self.is_lost(q),
    {
        match self.step() {
            Step::Again(q) => self.stored(q),
            Step::Continue => self.stored(self.cursor),
            Step::Start => {
                assert(self.waiting@[0].wf(self.payload));
                self.waiting[0].piece(self.next, 0)
            }
            Step::Nothing => {
                proof {
                    assert forall|q: int| !#[trigger] self.is_lost(q) by {
                        if self.is_lost(q) {
                            assert(self.marks@[q - self.low] is Lost);
                            assert(self.again@.contains((self.low + (q - self.low)) as u64));
                        }
                    }
                }
                None
            }
        }
    }

    #[doc(hidden)]
    pub closed spec fn spec_ready(self) -> Option<Ready> {
        match self.coming() {
            Some((_, piece)) => Some(Ready {
                bytes: piece->payload.len() as usize,
                message: if self.spec_step() is Start { Some(self.waiting@[0].data@.len() as usize) } else { None },
            }),
            None => None,
        }
    }

    /// Size of the fragment that `next` gives, and if it starts a message.
    pub fn ready(&self) -> (r: Option<Ready>)
        requires self.wf(),
        ensures r is Some <==> self.coming() is Some, r == self.spec_ready(),
    {
        let piece = self.next()?;
        let message = match self.step() {
            Step::Start => Some(self.waiting[0].data.len()),
            _ => None,
        };
        Some(Ready { bytes: piece.data.len(), message })
    }

    /// A fragment that was sent and is not acknowledged, for a probe.
    pub fn again(&self, seq: u64) -> (r: Option<Piece<'_>>)
        requires self.wf(),
        ensures
            r is Some <==> self.pending(seq as int),
            r matches Some(p) ==> p.seq == seq && p.data@.len() <= self.spec_payload()
                && self.stream()(seq as int) == (SlotV::Held { first: p.first, last: p.last, payload: p.data@ }),
    {
        if seq < self.low || seq >= self.cursor {
            return None;
        }
        if let Mark::Done = self.marks[(seq - self.low) as usize] {
            return None;
        }
        self.stored(seq)
    }

    /// Finds the message of a number that is not done.
    fn stored(&self, seq: u64) -> (r: Option<Piece<'_>>)
        requires self.wf_inside(), self.low <= seq < self.next,
        ensures r matches Some(p) && p.seq == seq && p.data@.len() <= self.payload
            && self.stream@(seq as int) == (SlotV::Held { first: p.first, last: p.last, payload: p.data@ }),
    {
        hide(count_spec);
        hide(again_ok);
        hide(all_known);
        hide(logs_ok);
        hide(log_matches);
        hide(total);
        let mut a: usize = 0;
        let mut z: usize = self.started.len();
        while z - a > 1
            invariant
                self.wf_inside(), self.low <= seq < self.next, 0 <= a < z <= self.started@.len(),
                self.started@[a as int].start <= seq,
                z < self.started@.len() ==> seq < self.started@[z as int].start,
            decreases z - a,
        {
            let m = a + (z - a) / 2;
            if self.started[m].start <= seq {
                a = m;
            } else {
                z = m;
            }
        }
        let s = &self.started[a];
        proof {
            let k = seq - s.start;
            assert(self.started@.last() == self.started@[self.started@.len() - 1]);
            assert(self.started@[a as int].m.wf(self.payload));
            if z < self.started@.len() {
                assert(self.started@[a as int].start + self.started@[a as int].m.count() == self.started@[a + 1].start);
            }
            assert(self.stream@(s.start + k) == fragment_of(s.m.data@, self.payload as int, k));
        }
        s.m.piece(seq, (seq - s.start) as usize)
    }

    /// The fragment `seq` from `next` is in a packet. `false` if another one is next now, then nothing changes.
    ///
    /// Nothing else may happen to the stream between `next` and this. A message that was replaced in between has the
    /// same number as the new one, so this cannot notice it.
    pub fn sent(&mut self, seq: u64) -> (r: bool)
        requires old(self).wf(),
        ensures
            r <==> (old(self).coming() matches Some((q, _)) && q == seq),
            !r ==> *final(self) == *old(self),
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).spec_limit() == old(self).spec_limit(),
            r ==> (old(self).coming() matches Some((q, fragment)) ==> final(self).stream()(q) == fragment
                && (reliable(old(self).spec_qos()) ==> final(self).pending(q) && !final(self).is_lost(q))),
            forall|q: int| #[trigger] old(self).pending(q) ==> final(self).pending(q),
    {
        hide(started_ok);
        hide(logs_ok);
        hide(log_matches);
        match self.step() {
            Step::Again(q) => {
                if q != seq {
                    return false;
                }
                assert(again_ok(self.again@, self.marks@, self.low as int));
                let i = (q - self.low) as usize;
                let ghost marks = self.marks@;
                self.marks[i] = Mark::OnWay;
                self.clean(Ghost(marks), Ghost(i as int));
            }
            Step::Continue => {
                if self.cursor != seq {
                    return false;
                }
                self.advance_cursor();
            }
            Step::Start => {
                if self.next != seq {
                    return false;
                }
                self.start();
                let ghost middle = *self;
                self.advance_cursor();
                proof {
                    assert forall|q: int| #[trigger] old(self).pending(q) implies self.pending(q) by {
                        assert(middle.pending(q));
                    }
                }
            }
            Step::Nothing => return false,
        }
        true
    }

    /// Gives numbers to the oldest waiting message.
    fn start(&mut self)
        requires old(self).wf(), old(self).spec_step() is Start,
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted@ == old(self).accepted@,
            final(self).limit == old(self).limit, final(self).cursor == old(self).cursor, final(self).low == old(self).low,
            final(self).marks == old(self).marks, final(self).again == old(self).again,
            final(self).cursor < final(self).next,
            final(self).stream@(old(self).next as int)
                == fragment_of(old(self).waiting@[0].data@, old(self).payload as int, 0),
    {
        hide(started_ok);
        hide(logs_ok);
        hide(log_matches);
        hide(again_ok);
        let ghost q = self.waiting@;
        proof {
            totals(q);
            assert(q[0].wf(self.payload));
        }
        let Some(m) = self.waiting.pop_front() else { return; };
        let count = m.cut.count() as u64;
        let ghost data = m.data@;
        let ghost started = self.started@;
        let ghost (next, payload) = (self.next as int, self.payload as int);
        let ghost stream = |q: int| if next <= q < next + count { fragment_of(data, payload, q - next) } else { self.stream@(q) };
        self.started.push_back(Started { start: self.next, m });
        self.behind -= count;
        self.next += count;
        if self.is_reliable() {
            self.unconfirmed.push_back(self.next);
        }
        self.log = Ghost(self.log@.push((next, data)));
        self.stream = Ghost(stream);
        proof {
            let o = *old(self);
            assert(self.waiting@ =~= q.drop_first());
            totals(self.waiting@);
            started_push(started, self.started@.last(), o.low as int, next, o.payload, o.stream@, stream);
            assert(self.started@ =~= started.push(self.started@.last()));
            log_push(o.log@, o.stream@, stream, payload, next, data);
            logs_start(o.log@, o.accepted@, q, self.qos, next);
            started_last(self.started@, o.low as int, self.next as int, self.payload, self.stream@);
            assert forall|i: int| 0 <= i < self.waiting@.len() implies (#[trigger] self.waiting@[i]).wf(self.payload) by {
                assert(self.waiting@[i] == q[i + 1]);
            }
        }
    }

    /// One more fragment is out.
    fn advance_cursor(&mut self)
        requires old(self).wf(), old(self).is_open(), old(self).cursor < old(self).next, old(self).again@.len() == 0,
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted@ == old(self).accepted@,
            final(self).stream == old(self).stream, final(self).limit == old(self).limit,
            reliable(old(self).qos) ==> final(self).pending(old(self).cursor as int)
                && !final(self).is_lost(old(self).cursor as int),
            forall|q: int| #[trigger] old(self).pending(q) ==> final(self).pending(q),
    {
        hide(started_ok);
        hide(logs_ok);
        hide(log_matches);
        let mark = if self.is_reliable() { Mark::OnWay } else { Mark::Done };
        self.marks.push_back(mark);
        self.cursor += 1;
        proof {
            assert(again_ok(self.again@, self.marks@, self.low as int)) by {
                assert forall|k: int| 0 <= k < self.marks@.len() && #[trigger] self.marks@[k] is Lost implies
                    self.again@.contains((self.low + k) as u64) by {
                    assert(old(self).marks@[k] is Lost);
                }
            }
            assert(self.wf_inside());
        }
        let ghost middle = *self;
        self.advance();
        proof {
            let c = old(self).cursor as int;
            assert(self.pending(c) == middle.pending(c) && self.is_lost(c) == middle.is_lost(c));
            assert forall|q: int| #[trigger] old(self).pending(q) implies self.pending(q) by {
                assert(middle.pending(q));
            }
        }
    }

    /// Moves `low` over everything done and frees the messages below.
    fn advance(&mut self)
        requires old(self).wf_inside(),
        ensures
            final(self).wf_inside(), final(self).follows(*old(self)),
            final(self).marks@.len() > 0 ==> !(final(self).marks@[0] is Done),
            final(self).same_but_low(*old(self)),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
            forall|q: int| #[trigger] final(self).is_lost(q) == old(self).is_lost(q),
    {
        hide(started_ok);
        hide(again_ok);
        hide(logs_ok);
        hide(log_matches);
        loop
            invariant
                self.wf_inside(), self.follows(*old(self)), self.same_but_low(*old(self)),
                forall|q: int| #[trigger] self.pending(q) == old(self).pending(q),
                forall|q: int| #[trigger] self.is_lost(q) == old(self).is_lost(q),
            ensures self.marks@.len() > 0 ==> !(self.marks@[0] is Done),
            decreases self.marks@.len(),
        {
            let done = self.marks.len() > 0 && matches!(self.marks[0], Mark::Done);
            if !done {
                break;
            }
            let ghost before = *self;
            self.marks.pop_front();
            self.low += 1;
            proof { started_first(self.started@, before.low as int, self.next as int, self.payload, self.stream@); }
            let end = self.started[0].start + self.started[0].m.cut.count() as u64;
            if self.low == end {
                self.started.pop_front();
            }
            proof {
                again_shift(self.again@, before.marks@, self.marks@, before.low as int);
                started_shift(before.started@, self.started@, before.low as int, self.next as int, self.payload, self.stream@);
                assert(forall|k: int| 0 <= k < self.marks@.len() ==> #[trigger] self.marks@[k] == before.marks@[k + 1]);
                assert forall|q: int| #[trigger] self.pending(q) == old(self).pending(q) by {
                    assert(self.pending(q) == before.pending(q));
                }
                assert forall|q: int| #[trigger] self.is_lost(q) == old(self).is_lost(q) by {
                    assert(self.is_lost(q) == before.is_lost(q));
                }
            }
        }
    }

    /// Only `low` and what is stored for it differ.
    spec fn same_but_low(self, old: Self) -> bool {
        &&& self == (Send { low: self.low, marks: self.marks, started: self.started, ..old })
    }

    /// Drops numbers from the front of `again` that are not lost any more. Mark `i` just changed to something else.
    fn clean(&mut self, Ghost(marks): Ghost<Seq<Mark>>, Ghost(i): Ghost<int>)
        requires
            0 <= i < marks.len(), old(self).marks@.len() == marks.len(), !(old(self).marks@[i] is Lost),
            forall|k: int| 0 <= k < marks.len() && k != i ==> #[trigger] old(self).marks@[k] == marks[k],
            again_ok(old(self).again@, marks, old(self).low as int),
            old(self).low + marks.len() == old(self).cursor,
        ensures
            *final(self) == (Send { again: final(self).again, ..*old(self) }),
            again_ok(final(self).again@, final(self).marks@, final(self).low as int),
    {
        loop
            invariant
                *self == (Send { again: self.again, ..*old(self) }),
                self.low + self.marks@.len() == self.cursor,
                all_known(self.again@, self.marks@, self.low as int),
            ensures again_ok(self.again@, self.marks@, self.low as int),
            decreases self.again@.len(),
        {
            if self.again.len() == 0 {
                break;
            }
            let seq = self.again[0];
            if seq >= self.low && matches!(self.marks[(seq - self.low) as usize], Mark::Lost) {
                break;
            }
            let ghost before = self.again@;
            self.again.pop_front();
            proof {
                assert forall|k: int| 0 <= k < self.marks@.len() && #[trigger] self.marks@[k] is Lost implies
                    self.again@.contains((self.low + k) as u64) by {
                    let j = choose|j: int| 0 <= j < before.len() && before[j] == (self.low + k) as u64;
                    assert(before[0] == seq);
                    assert(j != 0);
                    assert(self.again@[j - 1] == before[j]);
                }
            }
        }
    }

    /// A packet with this fragment was acknowledged. The only way that a fragment is forgotten (P9).
    pub fn acked(&mut self, seq: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).log() == old(self).log(), final(self).spec_limit() == old(self).spec_limit(),
            forall|q: int| #[trigger] final(self).pending(q) == (old(self).pending(q) && q != seq),
            forall|q: int| #[trigger] final(self).is_lost(q) == (old(self).is_lost(q) && q != seq),
    {
        hide(started_ok);
        hide(again_ok);
        hide(logs_ok);
        hide(log_matches);
        if seq < self.low || seq >= self.cursor {
            return;
        }
        let i = (seq - self.low) as usize;
        let ghost marks = self.marks@;
        self.marks[i] = Mark::Done;
        self.clean(Ghost(marks), Ghost(i as int));
        let ghost middle = *self;
        self.advance();
        proof {
            assert forall|q: int| #[trigger] self.pending(q) == (old(self).pending(q) && q != seq) by {
                assert(self.pending(q) == middle.pending(q));
            }
            assert forall|q: int| #[trigger] self.is_lost(q) == (old(self).is_lost(q) && q != seq) by {
                assert(self.is_lost(q) == middle.is_lost(q));
            }
        }
    }

    /// A packet with this fragment was lost.
    pub fn lost(&mut self, seq: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).log() == old(self).log(), final(self).spec_limit() == old(self).spec_limit(),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
            old(self).pending(seq as int) ==> final(self).is_lost(seq as int),
    {
        hide(started_ok);
        hide(again_ok);
        hide(logs_ok);
        hide(log_matches);
        if seq < self.low || seq >= self.cursor {
            return;
        }
        let i = (seq - self.low) as usize;
        let ghost before = *self;
        if let Mark::OnWay = self.marks[i] {
            self.marks[i] = Mark::Lost;
            self.again.push_back(seq);
            proof { again_push(before.again@, before.marks@, self.marks@, self.low as int, i as int); }
        }
    }

    /// A WINDOW frame arrived.
    pub fn on_limit(&mut self, limit: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).log() == old(self).log(),
            final(self).spec_limit() <= if limit > old(self).spec_limit() { limit as int } else { old(self).spec_limit() },
            final(self).spec_limit() == limit || limit <= old(self).spec_limit()
                || limit > old(self).spec_cursor() + old(self).spec_window(),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
    {
        if limit <= self.limit {
            return;
        }
        // Nobody took a fragment that was not sent, so more than this is a lie.
        let most = self.cursor.saturating_add(self.window);
        let limit = if limit > most { most } else { limit };
        if limit <= self.limit {
            return;
        }
        self.limit = limit;
        // The application of the peer took everything below this number.
        let taken = limit.saturating_sub(self.window);
        while self.unconfirmed.len() > 0 && self.unconfirmed[0] <= taken
            invariant
                *self == (Send { limit, unconfirmed: self.unconfirmed, ..*old(self) }),
                limit >= old(self).limit, old(self).limit >= self.window, taken == limit - self.window,
                unconfirmed_ok(self.unconfirmed@, old(self).limit - self.window, self.next as int),
            ensures unconfirmed_ok(self.unconfirmed@, taken as int, self.next as int),
            decreases self.unconfirmed@.len(),
        {
            self.unconfirmed.pop_front();
        }
    }

    /// The peer allows numbers below this. A WINDOW is restored against it.
    pub fn limit(&self) -> (r: u64)
        ensures r == self.spec_limit(),
    {
        self.limit
    }

    /// Accepts no more messages. What was accepted still goes out.
    pub fn close(&mut self)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).log() == old(self).log(), final(self).spec_limit() == old(self).spec_limit(),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
    {
        self.closed = true;
    }

    /// Drops the messages that wait, in the best-effort modes. One that is started goes on. Without effect in the reliable
    /// modes and after `close`.
    pub fn drop_waiting(&mut self)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)),
            final(self).log() == old(self).log(), final(self).spec_limit() == old(self).spec_limit(),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
            reliable(old(self).spec_qos()) || old(self).spec_final() is Some ==>
                final(self).accepted() == old(self).accepted(),
            !reliable(old(self).spec_qos()) && old(self).spec_final() is None ==>
                final(self).is_empty() && final(self).accepted() == sent_part(old(self).log()),
    {
        if self.closed || self.is_reliable() {
            return;
        }
        self.waiting.clear();
        self.behind = 0;
        self.accepted = Ghost(sent_part(self.log@));
    }

    /// `final` for FIN: the number of fragments of the whole stream. `None` before `close`.
    pub fn last(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures
            r is Some <==> self.spec_final() is Some,
            r matches Some(l) ==> self.spec_final() == Some(l as int) && l >= self.spec_next(),
    {
        if self.closed { Some(self.next + self.behind) } else { None }
    }

    /// Every fragment was in a packet at least once. A best-effort stream sends its FIN after that.
    pub fn all_sent(&self) -> bool {
        self.cursor == self.next && self.waiting.len() == 0
    }

    /// Nothing waits and nothing is on its way.
    pub fn idle(&self) -> (r: bool)
        requires self.wf(),
        ensures r ==> self.is_empty() && forall|q: int| !#[trigger] self.pending(q),
    {
        self.low == self.next && self.waiting.len() == 0
    }

    /// How many accepted messages the application of the peer may not have. It can be too high, never too low. In the
    /// best-effort modes only what waits is counted.
    pub fn unconfirmed(&self) -> usize {
        self.unconfirmed.len().saturating_add(self.waiting.len())
    }

    /// A DONE of the peer arrived.
    pub fn confirm_all(&mut self)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).follows(*old(self)), final(self).accepted() == old(self).accepted(),
            final(self).log() == old(self).log(), final(self).spec_limit() == old(self).spec_limit(),
            forall|q: int| #[trigger] final(self).pending(q) == old(self).pending(q),
    {
        self.unconfirmed = VecDeque::new();
    }
}

impl Queued {
    /// Fragment `index` with the number `seq`.
    fn piece(&self, seq: u64, index: usize) -> (r: Option<Piece<'_>>)
        requires self.wf(self.cut.spec_payload() as usize), 0 < self.cut.spec_payload() <= usize::MAX,
        ensures
            r is Some <==> index < self.count(),
            r matches Some(p) ==> p.seq == seq && p.data@.len() <= self.cut.spec_payload()
                && fragment_of(self.data@, self.cut.spec_payload(), index as int)
                    == (SlotV::Held { first: p.first, last: p.last, payload: p.data@ }),
    {
        let f = self.cut.get(index)?;
        let data = slice_subrange(self.data.as_slice(), f.start, f.end);
        Some(Piece { seq, first: f.first, last: f.last, data })
    }
}

proof fn logs_start(log: Seq<(int, Seq<u8>)>, accepted: Seq<Seq<u8>>, q: Seq<Queued>, qos: Qos, next: int)
    requires logs_ok(log, accepted, q, qos), q.len() > 0,
    ensures logs_ok(log.push((next, q[0].data@)), accepted, q.drop_first(), qos),
{
    let new = log.push((next, q[0].data@));
    if lossless(qos) {
        assert(accepted =~= sent_part(new) + waiting_part(q.drop_first()));
    }
}

proof fn started_last(s: Seq<Started>, low: int, next: int, payload: usize, stream: spec_fn(int) -> SlotV)
    requires started_ok(s, low, next, payload, stream),
    ensures s.len() > 0 ==> s.last().start + s.last().m.count() == next && s.last().m.wf(payload), s.len() == 0 ==> low == next,
{
    if s.len() > 0 { assert(s[s.len() - 1].m.wf(payload)); }
}

proof fn again_push(again: Seq<u64>, old_marks: Seq<Mark>, marks: Seq<Mark>, low: int, i: int)
    requires
        again_ok(again, old_marks, low), 0 <= i < old_marks.len(), old_marks[i] is OnWay, marks == old_marks.update(i, Mark::Lost),
        0 <= low, low + marks.len() <= u64::MAX,
    ensures again_ok(again.push((low + i) as u64), marks, low),
{
    let new = again.push((low + i) as u64);
    assert(new.last() == (low + i) as u64);
    if again.len() > 0 { assert(new[0] == again[0]); }
    assert forall|k: int| 0 <= k < marks.len() && #[trigger] marks[k] is Lost implies new.contains((low + k) as u64) by {
        if k != i {
            assert(old_marks[k] is Lost);
            let j = choose|j: int| 0 <= j < again.len() && again[j] == (low + k) as u64;
            assert(new[j] == again[j]);
        }
    }
}

proof fn again_shift(again: Seq<u64>, a: Seq<Mark>, b: Seq<Mark>, low: int)
    requires again_ok(again, a, low), a.len() > 0, a[0] is Done, b =~= a.drop_first(),
    ensures again_ok(again, b, low + 1),
{
    assert forall|k: int| 0 <= k < b.len() && #[trigger] b[k] is Lost implies again.contains((low + 1 + k) as u64) by {
        assert(a[k + 1] is Lost);
        assert(low + (k + 1) == low + 1 + k);
    }
}

proof fn started_first(s: Seq<Started>, low: int, next: int, payload: usize, stream: spec_fn(int) -> SlotV)
    requires started_ok(s, low, next, payload, stream), low < next,
    ensures
        s.len() > 0, s[0].m.wf(payload), s[0].start <= low < s[0].start + s[0].m.count() <= next,
{
    assert(s[0].m.wf(payload));
    if s.len() > 1 { assert(s[s.len() - 1].m.wf(payload)); }
}

/// `low` moved by one, and the first message is gone if that was its last fragment.
proof fn started_shift(s: Seq<Started>, t: Seq<Started>, low: int, next: int, payload: usize, stream: spec_fn(int) -> SlotV)
    requires
        started_ok(s, low, next, payload, stream), low < next,
        t =~= if low + 1 == s[0].start + s[0].m.count() { s.drop_first() } else { s },
    ensures
        started_ok(t, low + 1, next, payload, stream),
        t.len() > 0 ==> t.last() == s.last(),
{
    if low + 1 == s[0].start + s[0].m.count() {
        assert(forall|i: int| 0 <= i < t.len() ==> #[trigger] t[i] == s[i + 1]);
        if t.len() > 0 {
            assert(s[1].m.wf(payload));
            assert(s[0].start + s[0].m.count() == s[1].start);
        }
        assert forall|i: int, k: int| 0 <= i < t.len() && 0 <= k < t[i].m.count() implies
            stream(t[i].start + k) == #[trigger] fragment_of(t[i].m.data@, payload as int, k) by {
            assert(t[i] == s[i + 1]);
        }
    }
}

/// The first message counts in the total, and no total is negative.
proof fn totals(q: Seq<Queued>)
    requires forall|i: int| 0 <= i < q.len() ==> (#[trigger] q[i]).count() >= 1,
    ensures
        total(q) >= 0,
        q.len() > 0 ==> total(q) == total(q.drop_first()) + q[0].count() && total(q.drop_first()) >= 0,
        q.len() > 0 ==> total(q) == total(q.drop_last()) + q.last().count(),
        q.len() == 0 ==> total(q) == 0,
    decreases q.len(),
{
    reveal_with_fuel(total, 2);
    if q.len() > 0 {
        assert(q[q.len() - 1].count() >= 1);
        assert forall|i: int| 0 <= i < q.len() - 1 implies (#[trigger] q.drop_last()[i]).count() >= 1 by { assert(q[i].count() >= 1); }
        assert forall|i: int| 0 <= i < q.len() - 1 implies (#[trigger] q.drop_first()[i]).count() >= 1 by { assert(q[i + 1].count() >= 1); }
        totals(q.drop_last());
        if q.len() > 1 {
            totals(q.drop_first());
            assert(q.drop_first().drop_last() =~= q.drop_last().drop_first());
            assert(q.drop_first().last() == q.last());
        } else {
            assert(q.drop_first() =~= q.drop_last());
        }
    }
}

proof fn started_push(s: Seq<Started>, m: Started, low: int, next: int, payload: usize,
    old_stream: spec_fn(int) -> SlotV, stream: spec_fn(int) -> SlotV)
    requires
        started_ok(s, low, next, payload, old_stream), m.start == next, m.m.wf(payload), low <= next,
        forall|q: int| q < next ==> #[trigger] stream(q) == old_stream(q),
        forall|k: int| 0 <= k < m.m.count() ==>
            stream(next + k) == #[trigger] fragment_of(m.m.data@, payload as int, k),
    ensures started_ok(s.push(m), low, next + m.m.count(), payload, stream),
{
    let t = s.push(m);
    assert(forall|i: int| 0 <= i < s.len() ==> #[trigger] t[i] == s[i]);
    assert forall|i: int, j: int| 0 <= i < j < t.len() implies
        (#[trigger] t[i]).start + t[i].m.count() <= (#[trigger] t[j]).start by {
        if j == s.len() && i < s.len() - 1 {
            assert(s[i].start + s[i].m.count() <= s[s.len() - 1].start);
            assert(s[s.len() - 1].m.wf(payload));
        }
    }
    assert forall|i: int, k: int| 0 <= i < t.len() && 0 <= k < t[i].m.count() implies
        stream(t[i].start + k) == #[trigger] fragment_of(t[i].m.data@, payload as int, k) by {
        if i < s.len() {
            assert(old_stream(s[i].start + k) == fragment_of(s[i].m.data@, payload as int, k));
            assert(t[i].start + t[i].m.count() <= t[s.len() as int].start);
        }
    }
}

proof fn log_push(log: Seq<(int, Seq<u8>)>, old_stream: spec_fn(int) -> SlotV, stream: spec_fn(int) -> SlotV,
    payload: int, next: int, data: Seq<u8>)
    requires
        log_matches(log, old_stream, payload, next), payload > 0,
        forall|q: int| #[trigger] stream(q) == if next <= q < next + count_spec(data.len() as int, payload) {
            fragment_of(data, payload, q - next)
        } else { old_stream(q) },
        next >= 0,
    ensures log_matches(log.push((next, data)), stream, payload, next + count_spec(data.len() as int, payload)),
{
    let t = log.push((next, data));
    assert(forall|i: int| 0 <= i < log.len() ==> #[trigger] t[i] == log[i]);
    assert forall|i: int, k: int| 0 <= i < t.len() && 0 <= k < count_spec(t[i].1.len() as int, payload) implies
        stream(t[i].0 + k) == #[trigger] fragment_of(t[i].1, payload, k) by {
        if i < log.len() {
            assert(old_stream(log[i].0 + k) == fragment_of(log[i].1, payload, k));
            assert(!(old_stream(log[i].0 + k) is Empty));
        }
    }
    assert forall|i: int| 0 <= i < t.len() implies #[trigger] continues(t, payload, i) by {
        if i < log.len() { assert(continues(log, payload, i)); }
    }
    counts_positive(data.len() as int, payload);
}

proof fn counts_positive(len: int, payload: int)
    requires payload > 0, len >= 0,
    ensures count_spec(len, payload) >= 1,
{
    if len > 0 {
        assert((len - 1) / payload >= 0) by (nonlinear_arith) requires len > 0, payload > 0;
    }
}

/// The data of all started messages.
#[doc(hidden)]
pub open spec fn sent_part(log: Seq<(int, Seq<u8>)>) -> Seq<Seq<u8>> { Seq::new(log.len(), |i: int| log[i].1) }

spec fn waiting_part(q: Seq<Queued>) -> Seq<Seq<u8>> { Seq::new(q.len(), |i: int| q[i].data@) }

} // verus!
