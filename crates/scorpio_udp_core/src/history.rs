//! Sent packets: which arrived, which are lost, when to probe (spec section 8, properties P9, P10 and P12).
//!
//! Each packet carries records of type `R` that say what was in it. When the packet is decided, they come back to the
//! caller, who tells the streams. So a loss costs only the frames of that packet and not a look at all streams.

use crate::acks::AckHead;
use crate::rtt::RoundTrip;
use crate::wire::AckPairs;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::acks::{ack_covers, ack_high, ack_low, ack_range_has};

verus! {

/// Packets that need an acknowledgement may be at most this far above the oldest undecided one. SPEC-GUESS section 4.
pub const MAX_AHEAD: usize = 32768;

/// Packets that need no acknowledgement are remembered up to this many while nothing else waits.
const QUIET: usize = 1024;

/// One sent packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet<R> {
    /// Its number.
    pub pn: u64,
    /// When it was sent.
    pub sent_at: u64,
    /// It has a frame that needs an acknowledgement.
    pub asks: bool,
    /// `largest` of the ACK in it. When this packet arrived, [`crate::acks::Received::forget_below`] can be called.
    pub ack: Option<u64>,
    /// What it held.
    pub records: Vec<R>,
}

/// Why an ACK is an error of the peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckError {
    /// It names a packet that was never sent.
    NeverSent,
    /// It names numbers below 0.
    BelowZero,
}

/// What to do when the time of [`History::deadline`] has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeout {
    /// It was too early, or packets were found lost.
    Nothing,
    /// Send up to two packets with the oldest records, see [`History::oldest`], or a PING. Window and pacing do not
    /// count for them.
    Probe,
}

/// The packets sent on one connection that may still be on their way.
pub struct History<R> {
    /// Packet `first + i` is in slot `i`. `None`: it was decided.
    slots: VecDeque<Option<Packet<R>>>,
    first: u64,
    /// Undecided packets that need an acknowledgement.
    in_flight: usize,
    /// One more than the highest acknowledged number.
    acked_end: u64,
    /// When the oldest packets count as lost.
    lost_at: Option<u64>,
    /// The probe timer counts from here.
    asked_at: u64,
    /// Probes since the last acknowledgement.
    probes: u32,
}

/// The slots as mathematics.
spec fn asking<R>(s: Option<Packet<R>>) -> bool { s is Some && s->0.asks }

spec fn count<R>(s: Seq<Option<Packet<R>>>) -> nat
    decreases s.len(),
{
    if s.len() == 0 { 0 } else { count(s.drop_last()) + if asking(s.last()) { 1nat } else { 0 } }
}

/// `out` got exactly the packets that left the history between two states, and those that asked for an
/// acknowledgement all of them.
#[doc(hidden)]
pub open spec fn handed_over<R>(
    before: spec_fn(int) -> Option<Packet<R>>,
    after: spec_fn(int) -> Option<Packet<R>>,
    old_out: Seq<Packet<R>>,
    out: Seq<Packet<R>>,
) -> bool {
    &&& old_out.len() <= out.len() && forall|k: int| 0 <= k < old_out.len() ==> out[k] == old_out[k]
    &&& forall|q: int| #[trigger] after(q) is Some ==> after(q) == before(q)
    &&& forall|k: int| old_out.len() <= k < out.len() ==>
        before((#[trigger] out[k]).pn as int) == Some(out[k]) && after(out[k].pn as int) is None
    &&& forall|q: int| #[trigger] before(q) is Some && before(q)->0.asks && after(q) is None ==>
        exists|k: int| old_out.len() <= k < out.len() && #[trigger] out[k] == before(q)->0
}

impl<R> History<R> {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.first + self.slots@.len() <= u64::MAX
        &&& self.slots@.len() <= 2 * MAX_AHEAD
        &&& self.in_flight == count(self.slots@)
        &&& self.acked_end <= self.first + self.slots@.len()
        &&& forall|i: int| 0 <= i < self.slots@.len() && (#[trigger] self.slots@[i]) is Some ==>
            self.slots@[i]->0.pn == self.first + i
    }

    /// Packet `q`, if it is undecided.
    #[doc(hidden)]
    pub closed spec fn packet(self, q: int) -> Option<Packet<R>> {
        if self.first <= q < self.first + self.slots@.len() { self.slots@[q - self.first] } else { None }
    }

    #[doc(hidden)]
    pub open spec fn at(self) -> spec_fn(int) -> Option<Packet<R>> { |q: int| self.packet(q) }

    #[doc(hidden)]
    pub closed spec fn spec_next(self) -> int { self.first + self.slots@.len() }

    #[doc(hidden)]
    pub closed spec fn spec_acked_end(self) -> int { self.acked_end as int }

    /// No packet sent.
    pub fn new() -> (r: Self)
        ensures r.wf(), r.spec_next() == 0, forall|q: int| #[trigger] r.packet(q) is None,
    {
        History {
            slots: VecDeque::new(), first: 0, in_flight: 0, acked_end: 0, lost_at: None, asked_at: 0, probes: 0,
        }
    }

    /// The number of the next packet. `largest` of an ACK is restored against it.
    pub fn next(&self) -> (r: u64)
        requires self.wf(),
        ensures r == self.spec_next(),
    {
        self.first + self.slots.len() as u64
    }

    /// Undecided packets that need an acknowledgement.
    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// The limit of section 4 for packets that need an acknowledgement and are no probes.
    pub fn has_room(&self) -> bool {
        self.slots.len() < MAX_AHEAD
    }

    /// Notes that packet [`History::next`] was sent. `false` if the peer has acknowledged nothing for so long that
    /// the packet cannot be remembered. The connection is dead then.
    pub fn sent(&mut self, now: u64, asks: bool, ack: Option<u64>, records: Vec<R>) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            !r ==> *final(self) == *old(self),
            r ==> {
                let pn = old(self).spec_next();
                &&& final(self).spec_next() == pn + 1
                &&& final(self).packet(pn) == Some(Packet { pn: pn as u64, sent_at: now, asks, ack, records })
                &&& forall|q: int| q != pn && #[trigger] final(self).packet(q) is Some ==>
                    final(self).packet(q) == old(self).packet(q)
                &&& forall|q: int| q != pn && #[trigger] old(self).packet(q) is Some && old(self).packet(q)->0.asks ==>
                    final(self).packet(q) is Some
            },
            final(self).spec_acked_end() == old(self).spec_acked_end(),
    {
        let n = self.slots.len();
        if n >= 2 * MAX_AHEAD || self.first >= u64::MAX - n as u64 {
            return false;
        }
        let pn = self.first + n as u64;
        self.slots.push_back(Some(Packet { pn, sent_at: now, asks, ack, records }));
        proof { assert(self.slots@.drop_last() =~= old(self).slots@); }
        if asks {
            proof { count_max(old(self).slots@); }
            self.in_flight += 1;
            self.asked_at = now;
        }
        let ghost middle = *self;
        self.trim(if n >= QUIET { n - QUIET + 1 } else { 0 });
        proof {
            assert(middle.packet(pn as int) == self.packet(pn as int));
            assert forall|q: int| q != pn && #[trigger] self.packet(q) is Some implies
                self.packet(q) == old(self).packet(q) by { assert(middle.packet(q) == old(self).packet(q)); }
            assert forall|q: int| q != pn && #[trigger] old(self).packet(q) is Some && old(self).packet(q)->0.asks
                implies self.packet(q) is Some by { assert(middle.packet(q) == old(self).packet(q)); }
        }
        true
    }

    /// Lets go of decided packets at the front, and of up to `quiet` that need no acknowledgement. The last packet
    /// stays.
    fn trim(&mut self, quiet: usize)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_next() == old(self).spec_next(),
            final(self).acked_end == old(self).acked_end,
            forall|q: int| #[trigger] final(self).packet(q) is Some ==> final(self).packet(q) == old(self).packet(q),
            forall|q: int| #[trigger] old(self).packet(q) is Some && final(self).packet(q) is None ==>
                !old(self).packet(q)->0.asks,
            old(self).slots@.len() > 0 ==> final(self).packet(old(self).spec_next() - 1)
                == old(self).packet(old(self).spec_next() - 1),
            final(self).in_flight == old(self).in_flight,
            final(self).lost_at == old(self).lost_at, final(self).asked_at == old(self).asked_at,
            final(self).probes == old(self).probes,
    {
        let mut quiet = quiet;
        while self.slots.len() > 1
            invariant
                old(self).wf(), self.wf(), self.spec_next() == old(self).spec_next(),
                self.first >= old(self).first, self.acked_end == old(self).acked_end,
                forall|q: int| #[trigger] self.packet(q) is Some ==> self.packet(q) == old(self).packet(q),
                forall|q: int| #[trigger] old(self).packet(q) is Some && self.packet(q) is None ==>
                    !old(self).packet(q)->0.asks,
                old(self).slots@.len() > 0 ==> self.slots@.len() > 0 && self.packet(old(self).spec_next() - 1)
                    == old(self).packet(old(self).spec_next() - 1),
                self.in_flight == old(self).in_flight,
                self.lost_at == old(self).lost_at, self.asked_at == old(self).asked_at,
                self.probes == old(self).probes,
            decreases self.slots@.len(),
        {
            match &self.slots[0] {
                None => {}
                Some(p) => {
                    if p.asks || quiet == 0 {
                        break;
                    }
                    quiet -= 1;
                }
            }
            let ghost before = *self;
            self.slots.pop_front();
            self.first += 1;
            proof {
                count_front(before.slots@);
                assert(self.slots@ =~= before.slots@.drop_first());
                assert forall|q: int| q >= self.first implies #[trigger] self.packet(q) == before.packet(q) by {}
                assert forall|q: int| #[trigger] old(self).packet(q) is Some && self.packet(q) is None implies
                    !old(self).packet(q)->0.asks by {
                    if before.packet(q) is Some { assert(q == before.first); }
                }
            }
        }
    }

    /// Handles an ACK. `pairs` are its older ranges. Packets that arrived are added to `acked`, lost ones to `lost`.
    /// On an error the connection ends.
    #[allow(clippy::too_many_arguments)]
    pub fn on_ack(
        &mut self, now: u64, head: AckHead, pairs: &AckPairs<'_>, peer_delay: u64, rtt: &mut RoundTrip,
        acked: &mut Vec<Packet<R>>, lost: &mut Vec<Packet<R>>,
    ) -> (r: Result<(), AckError>)
        requires old(self).wf(), old(rtt).wf(),
        ensures
            final(self).wf(), final(rtt).wf(),
            final(self).spec_next() == old(self).spec_next(),
            // P12
            final(self).spec_acked_end() >= old(self).spec_acked_end(),
            // P10: an ACK for a packet that was never sent has no effect.
            head.largest >= old(self).spec_next() ==> r is Err && *final(self) == *old(self)
                && final(acked)@ == old(acked)@ && final(lost)@ == old(lost)@,
            // P9: a packet leaves only as acknowledged or lost, and it is named by the ACK in the first case.
            exists|middle: spec_fn(int) -> Option<Packet<R>>| {
                &&& #[trigger] handed_over(old(self).at(), middle, old(acked)@, final(acked)@)
                &&& handed_over(middle, final(self).at(), old(lost)@, final(lost)@)
            },
            forall|k: int| old(acked)@.len() <= k < final(acked)@.len() ==>
                ack_covers(pairs@, head.largest as int, head.first as int, (#[trigger] final(acked)@[k]).pn as int),
            r is Ok ==> forall|q: int| ack_covers(pairs@, head.largest as int, head.first as int, q) ==>
                #[trigger] final(self).packet(q) is None,
            forall|k: int| old(lost)@.len() <= k < final(lost)@.len() ==>
                (#[trigger] final(lost)@[k]).pn < final(self).spec_acked_end(),
    {
        if head.largest >= self.next() {
            proof {
                same_is_handed_over(self.at(), acked@);
                same_is_handed_over(self.at(), lost@);
                assert(handed_over(old(self).at(), self.at(), old(acked)@, acked@));
            }
            return Err(AckError::NeverSent);
        }
        let had = acked.len();
        self.sample(now, &head, peer_delay, rtt);
        let r = self.take_ranges(&head, pairs, acked);
        let ghost middle = self.at();
        if acked.len() > had {
            self.probes = 0;
        }
        self.note_late(now, acked, had, rtt);
        if head.largest >= self.acked_end {
            self.acked_end = head.largest + 1;
        }
        assert(self.at() =~= middle);
        self.find_lost(now, rtt.loss_delay(), lost);
        proof {
            assert(handed_over(old(self).at(), middle, old(acked)@, acked@));
            assert(handed_over(middle, self.at(), old(lost)@, lost@));
            assert forall|q: int| r is Ok && ack_covers(pairs@, head.largest as int, head.first as int, q) implies
                #[trigger] self.packet(q) is None by {
                assert(self.at()(q) == self.packet(q));
                assert(middle(q) is None);
            }
        }
        r
    }

    /// One packet gives one sample of the round trip time.
    fn sample(&self, now: u64, head: &AckHead, peer_delay: u64, rtt: &mut RoundTrip)
        requires self.wf(), old(rtt).wf(), head.largest < self.spec_next(),
        ensures final(rtt).wf(),
    {
        if head.largest < self.first {
            return;
        }
        if let Some(p) = &self.slots[(head.largest - self.first) as usize] {
            if p.asks {
                let delay = head.delay as u64 * 100;
                rtt.sample(now, now.saturating_sub(p.sent_at), if delay < peer_delay { delay } else { peer_delay });
            }
        }
    }

    /// Packets `acked[from..]` are new. Those that a later one had overtaken show how long to wait for the others.
    fn note_late(&self, now: u64, acked: &[Packet<R>], from: usize, rtt: &mut RoundTrip)
        requires old(rtt).wf(),
        ensures final(rtt).wf(),
    {
        let mut i = from;
        while i < acked.len()
            invariant rtt.wf(),
            decreases acked.len() - i,
        {
            let p = &acked[i];
            if p.asks && p.pn < self.acked_end {
                rtt.late(now.saturating_sub(p.sent_at));
            }
            i += 1;
        }
    }

    fn take_ranges(&mut self, head: &AckHead, pairs: &AckPairs<'_>, acked: &mut Vec<Packet<R>>)
        -> (r: Result<(), AckError>)
        requires old(self).wf(), head.largest < old(self).spec_next(),
        ensures
            final(self).wf(), final(self).spec_next() == old(self).spec_next(),
            final(self).acked_end == old(self).acked_end,
            handed_over(old(self).at(), final(self).at(), old(acked)@, final(acked)@),
            forall|k: int| old(acked)@.len() <= k < final(acked)@.len() ==>
                ack_covers(pairs@, head.largest as int, head.first as int, (#[trigger] final(acked)@[k]).pn as int),
            r is Ok ==> forall|q: int| ack_covers(pairs@, head.largest as int, head.first as int, q) ==>
                #[trigger] final(self).packet(q) is None,
    {
        let ghost (l, f, start) = (head.largest as int, head.first as int, self.at());
        proof { same_is_handed_over(self.at(), acked@); }
        let mut high = head.largest;
        let mut received = head.first;
        let mut i: usize = 0;
        let _n = pairs.count();
        loop
            invariant
                _n == pairs@.len() / 4,
                self.wf(), self.spec_next() == old(self).spec_next(), self.acked_end == old(self).acked_end,
                i <= pairs@.len() / 4, high < self.spec_next(), start == old(self).at(),
                l == head.largest, f == head.first,
                high == ack_high(pairs@, l, f, i as int),
                high - received + 1 == ack_low(pairs@, l, f, i as int),
                handed_over(start, self.at(), old(acked)@, acked@),
                forall|k: int| old(acked)@.len() <= k < acked@.len() ==>
                    ack_covers(pairs@, l, f, (#[trigger] acked@[k]).pn as int),
                forall|j: int, q: int| 0 <= j < i && #[trigger] ack_range_has(pairs@, l, f, j, q) ==>
                    self.packet(q) is None,
            decreases pairs@.len() / 4 - i,
        {
            if received as u64 > high + 1 {
                return Err(AckError::BelowZero);
            }
            let low = high + 1 - received as u64;
            let ghost (had, before) = (acked@, self.at());
            self.take(low, high, acked);
            proof {
                handed_over_twice(start, before, self.at(), old(acked)@, had, acked@);
                assert forall|k: int| old(acked)@.len() <= k < acked@.len() implies
                    ack_covers(pairs@, l, f, (#[trigger] acked@[k]).pn as int) by {
                    if k >= had.len() { assert(ack_range_has(pairs@, l, f, i as int, acked@[k].pn as int)); }
                    else { assert(acked@[k] == had[k]); }
                }
                assert forall|j: int, q: int| 0 <= j < i + 1 && #[trigger] ack_range_has(pairs@, l, f, j, q) implies
                    self.packet(q) is None by {
                    assert(self.at()(q) == self.packet(q));
                    if j < i { assert(before(q) is None); }
                }
            }
            let next = match pairs.get(i) {
                None => return Ok(()),
                Some(p) => p,
            };
            if next.missing as u64 + 1 > low {
                return Err(AckError::BelowZero);
            }
            high = low - next.missing as u64 - 1;
            received = next.received;
            i += 1;
        }
    }

    /// Takes the packets `low..=high`.
    fn take(&mut self, low: u64, high: u64, out: &mut Vec<Packet<R>>)
        requires old(self).wf(), high < old(self).spec_next(), low <= high + 1,
        ensures
            final(self).wf(), final(self).spec_next() == old(self).spec_next(),
            final(self).acked_end == old(self).acked_end,
            handed_over(old(self).at(), final(self).at(), old(out)@, final(out)@),
            forall|k: int| old(out)@.len() <= k < final(out)@.len() ==> low <= (#[trigger] final(out)@[k]).pn <= high,
            forall|q: int| low <= q <= high ==> #[trigger] final(self).packet(q) is None,
    {
        proof { same_is_handed_over(self.at(), out@); }
        if high < self.first {
            return;
        }
        let mut i = if low > self.first { (low - self.first) as usize } else { 0 };
        let end = (high - self.first) as usize;
        while i <= end
            invariant
                self.wf(), self.first == old(self).first, self.slots@.len() == old(self).slots@.len(),
                self.acked_end == old(self).acked_end,
                end == high - self.first, end < self.slots@.len(), i >= low - self.first,
                handed_over(old(self).at(), self.at(), old(out)@, out@),
                forall|k: int| old(out)@.len() <= k < out@.len() ==> low <= (#[trigger] out@[k]).pn <= high,
                forall|q: int| low <= q < self.first + i && q <= high ==> #[trigger] self.packet(q) is None,
            decreases end + 1 - i,
        {
            let ghost (before, had) = (*self, out@);
            if let Some(p) = self.remove(i) {
                out.push(p);
            }
            proof {
                removed_is_handed_over(before.at(), self.at(), before.first + i, had, out@);
                handed_over_twice(old(self).at(), before.at(), self.at(), old(out)@, had, out@);
                assert forall|q: int| low <= q < self.first + i + 1 && q <= high implies
                    #[trigger] self.packet(q) is None by { assert(before.packet(q) is None || q == self.first + i); }
            }
            i += 1;
        }
    }

    /// Empties slot `i`.
    fn remove(&mut self, i: usize) -> (r: Option<Packet<R>>)
        requires old(self).wf(), i < old(self).slots@.len(),
        ensures
            final(self).wf(), final(self).first == old(self).first,
            final(self).slots@ == old(self).slots@.update(i as int, None),
            r == old(self).slots@[i as int],
            final(self).acked_end == old(self).acked_end, final(self).lost_at == old(self).lost_at,
            final(self).asked_at == old(self).asked_at, final(self).probes == old(self).probes,
    {
        let mut p = None;
        core::mem::swap(&mut self.slots[i], &mut p);
        proof {
            assert(self.slots@ =~= old(self).slots@.update(i as int, None));
            count_without(old(self).slots@, i as int);
        }
        if let Some(q) = &p {
            if q.asks {
                self.in_flight -= 1;
            }
        }
        p
    }

    /// A packet is lost when a later one arrived and it was sent `delay` ago.
    ///
    /// It stops at the first one that has time left, because the packets behind it were sent later. Otherwise each
    /// ACK would cost a look at the whole window.
    fn find_lost(&mut self, now: u64, delay: u64, lost: &mut Vec<Packet<R>>)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_next() == old(self).spec_next(),
            final(self).acked_end == old(self).acked_end,
            handed_over(old(self).at(), final(self).at(), old(lost)@, final(lost)@),
            forall|k: int| old(lost)@.len() <= k < final(lost)@.len() ==>
                (#[trigger] final(lost)@[k]).pn < final(self).acked_end,
            // P21
            final(self).lost_at is Some ==> final(self).lost_at->0 > now,
            final(self).probes == old(self).probes, final(self).asked_at == old(self).asked_at,
    {
        proof { same_is_handed_over(self.at(), lost@); }
        self.lost_at = None;
        let mut i: usize = 0;
        while i < self.slots.len() && self.first + (i as u64) < self.acked_end
            invariant_except_break
                self.lost_at is None,
            invariant
                self.wf(), self.first == old(self).first, self.slots@.len() == old(self).slots@.len(),
                self.acked_end == old(self).acked_end, i <= self.slots@.len(),
                handed_over(old(self).at(), self.at(), old(lost)@, lost@),
                forall|k: int| old(lost)@.len() <= k < lost@.len() ==> (#[trigger] lost@[k]).pn < self.acked_end,
                self.lost_at is Some ==> self.lost_at->0 > now,
                self.probes == old(self).probes, self.asked_at == old(self).asked_at,
            decreases self.slots@.len() - i,
        {
            let gone = match &self.slots[i] {
                None => false,
                Some(p) => {
                    let at = p.sent_at.saturating_add(delay);
                    if at <= now {
                        true
                    } else {
                        self.lost_at = Some(at);
                        break;
                    }
                }
            };
            if gone {
                let ghost (before, had) = (*self, lost@);
                if let Some(p) = self.remove(i) {
                    lost.push(p);
                }
                proof {
                    removed_is_handed_over(before.at(), self.at(), before.first + i, had, lost@);
                    handed_over_twice(old(self).at(), before.at(), self.at(), old(lost)@, had, lost@);
                }
            }
            i += 1;
        }
        let ghost before = *self;
        self.trim(0);
        proof {
            assert forall|q: int| #[trigger] old(self).at()(q) is Some && old(self).at()(q)->0.asks
                && self.at()(q) is None implies
                exists|k: int| old(lost)@.len() <= k < lost@.len() && #[trigger] lost@[k] == old(self).at()(q)->0 by {
                assert(before.packet(q) == before.at()(q) && self.packet(q) == self.at()(q));
            }
            assert forall|k: int| old(lost)@.len() <= k < lost@.len() implies
                old(self).at()((#[trigger] lost@[k]).pn as int) == Some(lost@[k])
                && self.at()(lost@[k].pn as int) is None by {
                let q = lost@[k].pn as int;
                assert(before.at()(q) is None);
                assert(self.packet(q) == self.at()(q) && before.packet(q) == before.at()(q));
            }
            assert forall|q: int| #[trigger] self.at()(q) is Some implies self.at()(q) == old(self).at()(q) by {
                assert(self.packet(q) is Some);
                assert(before.at()(q) == self.at()(q));
            }
        }
    }

    #[doc(hidden)]
    pub closed spec fn spec_deadline(self, wait: u64) -> Option<u64> {
        if self.lost_at is Some { self.lost_at }
        else if self.in_flight == 0 { None }
        else {
            let at = self.asked_at + spec_backoff(wait, self.probes);
            Some(if at > u64::MAX { u64::MAX } else { at as u64 })
        }
    }

    /// When [`History::on_timer`] must be called, `None` if nothing is on its way. `wait` is
    /// [`RoundTrip::probe_delay`].
    pub fn deadline(&self, wait: u64) -> (r: Option<u64>)
        ensures r == self.spec_deadline(wait),
    {
        if self.lost_at.is_some() {
            return self.lost_at;
        }
        if self.in_flight == 0 {
            return None;
        }
        Some(self.asked_at.saturating_add(backoff(wait, self.probes)))
    }

    /// The time of [`History::deadline`] has come.
    pub fn on_timer(&mut self, now: u64, rtt: &RoundTrip, lost: &mut Vec<Packet<R>>, wait: u64) -> (r: Timeout)
        requires old(self).wf(), rtt.wf(),
        ensures
            final(self).wf(), final(self).spec_next() == old(self).spec_next(),
            final(self).spec_acked_end() == old(self).spec_acked_end(),
            handed_over(old(self).at(), final(self).at(), old(lost)@, final(lost)@),
            forall|k: int| old(lost)@.len() <= k < final(lost)@.len() ==>
                (#[trigger] final(lost)@[k]).pn < final(self).spec_acked_end(),
            // No busy loop (P21).
            wait > 0 ==> (final(self).spec_deadline(wait) matches Some(d) ==> d > now || now == u64::MAX),
    {
        proof { same_is_handed_over(self.at(), lost@); }
        if let Some(at) = self.lost_at {
            if at > now {
                return Timeout::Nothing;
            }
            self.find_lost(now, rtt.loss_delay(), lost);
            if self.lost_at.is_some() {
                return Timeout::Nothing;
            }
        }
        if self.in_flight == 0 || self.asked_at.saturating_add(backoff(wait, self.probes)) > now {
            return Timeout::Nothing;
        }
        self.asked_at = now;
        self.probes = self.probes.saturating_add(1);
        Timeout::Probe
    }

    /// The oldest undecided packet that needs an acknowledgement and has number `from` or higher.
    pub fn oldest(&self, from: u64) -> (r: Option<&Packet<R>>)
        requires self.wf(),
        ensures
            r matches Some(p) ==> p.pn >= from && p.asks && self.packet(p.pn as int) == Some(*p),
            r is None ==> forall|q: int| q >= from && #[trigger] self.packet(q) is Some ==> !self.packet(q)->0.asks,
    {
        let mut i: usize = 0;
        if from > self.first {
            if from - self.first >= self.slots.len() as u64 {
                return None;
            }
            i = (from - self.first) as usize;
        }
        while i < self.slots.len()
            invariant
                self.wf(), i <= self.slots@.len(), self.first + i >= from,
                forall|q: int| from <= q < self.first + i && #[trigger] self.packet(q) is Some ==>
                    !self.packet(q)->0.asks,
            decreases self.slots@.len() - i,
        {
            if let Some(p) = &self.slots[i] {
                if p.asks {
                    assert(self.packet(p.pn as int) == Some(*p));
                    return Some(p);
                }
            }
            i += 1;
        }
        None
    }
}

impl<R> Default for History<R> {
    fn default() -> Self {
        Self::new()
    }
}

spec fn longest(wait: u64) -> int { if wait > 1_000_000 { wait as int } else { 1_000_000 } }

spec fn spec_backoff(wait: u64, times: u32) -> int
    decreases times,
{
    if times == 0 {
        wait as int
    } else {
        let r = spec_backoff(wait, (times - 1) as u32);
        if r >= longest(wait) { r } else if r > longest(wait) / 2 { longest(wait) } else { 2 * r }
    }
}

proof fn backoff_ends(wait: u64, i: u32, times: u32)
    requires i <= times, spec_backoff(wait, i) >= longest(wait),
    ensures spec_backoff(wait, times) == spec_backoff(wait, i),
    decreases times - i,
{
    if i < times { backoff_ends(wait, i, (times - 1) as u32); }
}

/// `wait` doubled `times` times, but at most 1 s or `wait`, whichever is longer.
fn backoff(wait: u64, times: u32) -> (r: u64)
    ensures r >= wait, r == spec_backoff(wait, times),
{
    let most = if wait > 1_000_000 { wait } else { 1_000_000 };
    let mut r = wait;
    let mut i = 0;
    while i < times && r < most
        invariant
            wait <= r <= most, most == longest(wait), i <= times, r == spec_backoff(wait, i),
        decreases times - i,
    {
        r = if r > most / 2 { most } else { 2 * r };
        i += 1;
    }
    proof { if i < times { backoff_ends(wait, i, times); } }
    r
}

proof fn same_is_handed_over<R>(at: spec_fn(int) -> Option<Packet<R>>, out: Seq<Packet<R>>)
    ensures handed_over(at, at, out, out),
{
}

proof fn removed_is_handed_over<R>(
    before: spec_fn(int) -> Option<Packet<R>>, after: spec_fn(int) -> Option<Packet<R>>, q: int,
    had: Seq<Packet<R>>, out: Seq<Packet<R>>)
    requires
        after(q) is None, forall|p: int| p != q ==> #[trigger] after(p) == before(p),
        before(q) is Some ==> before(q)->0.pn == q && out == had.push(before(q)->0),
        before(q) is None ==> out == had,
    ensures handed_over(before, after, had, out),
{
    if before(q) is Some { assert(out[had.len() as int] == before(q)->0); }
    assert forall|p: int| #[trigger] before(p) is Some && before(p)->0.asks && after(p) is None implies
        exists|k: int| had.len() <= k < out.len() && #[trigger] out[k] == before(p)->0 by {
        if p != q { assert(after(p) == before(p)); }
    }
}

proof fn handed_over_twice<R>(
    a: spec_fn(int) -> Option<Packet<R>>, b: spec_fn(int) -> Option<Packet<R>>, c: spec_fn(int) -> Option<Packet<R>>,
    x: Seq<Packet<R>>, y: Seq<Packet<R>>, z: Seq<Packet<R>>)
    requires handed_over(a, b, x, y), handed_over(b, c, y, z),
    ensures handed_over(a, c, x, z),
{
    assert forall|q: int| #[trigger] c(q) is Some implies c(q) == a(q) by { assert(b(q) is Some); }
    assert forall|k: int| x.len() <= k < z.len() implies
        a((#[trigger] z[k]).pn as int) == Some(z[k]) && c(z[k].pn as int) is None by {
        let q = z[k].pn as int;
        if k < y.len() {
            assert(z[k] == y[k]);
            if c(q) is Some { assert(b(q) is Some); }
        } else {
            assert(b(q) == Some(z[k]));
        }
    }
    assert forall|q: int| #[trigger] a(q) is Some && a(q)->0.asks && c(q) is None implies
        exists|k: int| x.len() <= k < z.len() && #[trigger] z[k] == a(q)->0 by {
        if b(q) is None {
            let k = choose|k: int| x.len() <= k < y.len() && #[trigger] y[k] == a(q)->0;
            assert(z[k] == a(q)->0);
        } else {
            let k = choose|k: int| y.len() <= k < z.len() && #[trigger] z[k] == b(q)->0;
            assert(z[k] == a(q)->0);
        }
    }
}

proof fn count_max<R>(s: Seq<Option<Packet<R>>>)
    ensures count(s) <= s.len(),
    decreases s.len(),
{
    if s.len() > 0 { count_max(s.drop_last()); }
}

proof fn count_front<R>(s: Seq<Option<Packet<R>>>)
    requires s.len() > 0,
    ensures count(s) == count(s.drop_first()) + if asking(s[0]) { 1nat } else { 0 },
    decreases s.len(),
{
    reveal_with_fuel(count, 2);
    if s.len() > 1 {
        count_front(s.drop_last());
        assert(s.drop_first().last() == s.last() && s.drop_last()[0] == s[0]);
        assert(s.drop_first().drop_last() =~= s.drop_last().drop_first());
    } else {
        assert(s.drop_first().len() == 0 && s.drop_last().len() == 0);
    }
}

proof fn count_without<R>(s: Seq<Option<Packet<R>>>, i: int)
    requires 0 <= i < s.len(),
    ensures count(s) == count(s.update(i, None)) + if asking(s[i]) { 1nat } else { 0 },
    decreases s.len(),
{
    let t = s.update(i, None);
    if i == s.len() - 1 {
        assert(t.drop_last() =~= s.drop_last());
    } else {
        count_without(s.drop_last(), i);
        assert(t.drop_last() =~= s.drop_last().update(i, None));
    }
}

} // verus!
