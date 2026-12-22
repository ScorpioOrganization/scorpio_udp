//! Which packets arrived, and when to tell the peer (spec section 8, properties P12, P15 and P20).

use crate::wire::{push_ack_pair, AckPair};
use alloc::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::wire::model::{b16, pairs_ok, u16_at};

verus! {

/// How many ranges of received numbers are remembered.
const RANGES: usize = 32;

/// How fast a packet needs an acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// It has only ACK or CLOSE.
    Nothing,
    /// Data can wait for a second packet.
    Later,
    /// OPEN, REFUSE, FIN, DONE, RESET and PING.
    AtOnce,
}

/// The numbers `low..=high`.
struct Range {
    low: u64,
    high: u64,
}

/// The start of an ACK frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckHead {
    /// Highest number received.
    pub largest: u64,
    /// Time since it arrived in 0.1 ms.
    pub delay: u16,
    /// Received numbers up to and including `largest`.
    pub first: u16,
}

/// The packets that arrived on one connection.
pub struct Received {
    /// From old to new, with a gap between any two.
    ranges: Vec<Range>,
    /// Numbers below are forgotten. They count as duplicates.
    floor: u64,
    /// When the highest number arrived.
    newest_at: u64,
    max_ack_delay: u64,
    /// Packets that wait for an acknowledgement, up to 2.
    waiting: u8,
    /// When the next ACK has to go out.
    due: Option<u64>,
}

/// The lowest number that the first `i` pairs of an ACK name.
#[doc(hidden)]
pub open spec fn ack_low(pairs: Seq<u8>, largest: int, first: int, i: int) -> int
    decreases i,
{
    if i <= 0 { largest - first + 1 } else {
        ack_low(pairs, largest, first, i - 1) - u16_at(pairs, 4 * (i - 1)) - u16_at(pairs, 4 * (i - 1) + 2)
    }
}

/// The highest number of range `i`. Range 0 ends at `largest`.
#[doc(hidden)]
pub open spec fn ack_high(pairs: Seq<u8>, largest: int, first: int, i: int) -> int {
    if i <= 0 { largest } else { ack_low(pairs, largest, first, i - 1) - u16_at(pairs, 4 * (i - 1)) - 1 }
}

/// Range `i` of an ACK has the number `q`.
#[doc(hidden)]
pub open spec fn ack_range_has(pairs: Seq<u8>, largest: int, first: int, i: int, q: int) -> bool {
    ack_low(pairs, largest, first, i) <= q <= ack_high(pairs, largest, first, i)
}

/// An ACK says that packet `q` arrived.
#[doc(hidden)]
pub open spec fn ack_covers(pairs: Seq<u8>, largest: int, first: int, q: int) -> bool {
    exists|i: int| 0 <= i <= pairs.len() / 4 && #[trigger] ack_range_has(pairs, largest, first, i, q)
}

spec fn within(r: Range, q: int) -> bool { r.low <= q <= r.high }

spec fn ordered(r: Seq<Range>, floor: int) -> bool {
    &&& forall|i: int| 0 <= i < r.len() ==> floor <= (#[trigger] r[i]).low <= r[i].high < u64::MAX
    &&& forall|i: int, j: int| 0 <= i < j < r.len() ==> (#[trigger] r[i]).high + 1 < (#[trigger] r[j]).low
}

#[verifier::opaque]
spec fn among(r: Seq<Range>, q: int) -> bool { exists|i: int| 0 <= i < r.len() && within(#[trigger] r[i], q) }

/// Taking out range `i` takes out its numbers.
proof fn has_without(s: Seq<Range>, i: int)
    requires 0 <= i < s.len(),
    ensures
        s.remove(i).len() == s.len() - 1,
        forall|q: int| #![trigger among(s, q)] #![trigger among(s.remove(i), q)]
            among(s, q) == (among(s.remove(i), q) || within(s[i], q)),
{
    reveal(among);
    let t = s.remove(i);
    assert forall|q: int| among(s, q) == (#[trigger] among(t, q) || within(s[i], q)) by {
        if among(s, q) {
            let j = choose|j: int| 0 <= j < s.len() && within(#[trigger] s[j], q);
            if j < i { assert(within(t[j], q)); } else if j > i { assert(within(t[j - 1], q)); }
        }
        if among(t, q) {
            let j = choose|j: int| 0 <= j < t.len() && within(#[trigger] t[j], q);
            if j < i { assert(within(s[j], q)); } else { assert(within(s[j + 1], q)); }
        }
    }
}

/// Putting in a range adds its numbers.
proof fn has_with(s: Seq<Range>, i: int, r: Range)
    requires 0 <= i <= s.len(),
    ensures
        forall|q: int| #![trigger among(s, q)] #![trigger among(s.insert(i, r), q)]
            among(s.insert(i, r), q) == (among(s, q) || within(r, q)),
{
    let t = s.insert(i, r);
    assert(t.remove(i) =~= s);
    has_without(t, i);
    assert forall|q: int| #[trigger] among(t, q) == (among(s, q) || within(r, q)) by {
        assert(among(t.remove(i), q) == among(s, q));
    }
}

/// Changing a range swaps its numbers.
proof fn has_changed(s: Seq<Range>, i: int, r: Range)
    requires 0 <= i < s.len(),
    ensures
        forall|q: int| #[trigger] among(s.update(i, r), q) ==> among(s, q) || within(r, q),
        forall|q: int| #[trigger] among(s, q) ==> among(s.update(i, r), q) || within(s[i], q),
        forall|q: int| within(r, q) ==> #[trigger] among(s.update(i, r), q),
{
    reveal(among);
    let t = s.update(i, r);
    assert forall|q: int| #[trigger] among(t, q) implies among(s, q) || within(r, q) by {
        let j = choose|j: int| 0 <= j < t.len() && within(#[trigger] t[j], q);
        if j != i { assert(within(s[j], q)); }
    }
    assert forall|q: int| #[trigger] among(s, q) implies among(t, q) || within(s[i], q) by {
        let j = choose|j: int| 0 <= j < s.len() && within(#[trigger] s[j], q);
        if j != i { assert(within(t[j], q)); }
    }
    assert forall|q: int| within(r, q) implies #[trigger] among(t, q) by { assert(within(t[i], q)); }
}

/// `pn` has a place between the ranges `i - 1` and `i`.
spec fn fits(s: Seq<Range>, floor: int, i: int, pn: int) -> bool {
    &&& ordered(s, floor) && 0 <= i <= s.len() && floor <= pn < u64::MAX
    &&& i > 0 ==> s[i - 1].high < pn
    &&& i < s.len() ==> pn < s[i].low
}

/// `t` is `s` with `pn` added.
spec fn added(s: Seq<Range>, t: Seq<Range>, floor: int, i: int, pn: int) -> bool {
    &&& ordered(t, floor) && t.len() > 0
    &&& t.last().high == if i == s.len() { pn } else { s.last().high as int }
    &&& forall|q: int| #![trigger among(s, q)] #![trigger among(t, q)] among(t, q) == (among(s, q) || q == pn)
}

/// Two ranges with only `pn` between them become one.
proof fn add_joins(s: Seq<Range>, floor: int, i: int, pn: int, r: Range)
    requires
        fits(s, floor, i, pn), 0 < i < s.len(), s[i - 1].high + 1 == pn, pn + 1 == s[i].low,
        r == (Range { low: s[i - 1].low, high: s[i].high }),
    ensures added(s, s.remove(i).update(i - 1, r), floor, i, pn),
{
    let m = s.remove(i);
    let t = m.update(i - 1, r);
    has_without(s, i);
    has_changed(m, i - 1, r);
    assert forall|q: int| #![trigger among(s, q)] #![trigger among(t, q)] among(t, q) == (among(s, q) || q == pn) by {
        if within(r, q) {
            assert(among(t, q));
            if q != pn {
                assert(within(s[i - 1], q) || within(s[i], q));
                assert(among(s, q)) by { reveal(among); }
            }
        } else {
            assert(among(m, q) == among(s, q));
        }
    }
}

/// `pn` makes a range longer.
proof fn add_grows(s: Seq<Range>, floor: int, i: int, pn: int, k: int, r: Range)
    requires
        fits(s, floor, i, pn), 0 <= k < s.len(),
        k == i - 1 && s[k].high + 1 == pn && r == (Range { low: s[k].low, high: r.high }) && r.high == pn
            && (i < s.len() ==> pn + 1 < s[i].low)
        || k == i && s[k].low == pn + 1 && r == (Range { low: r.low, high: s[k].high }) && r.low == pn
            && (i > 0 ==> s[i - 1].high + 1 < pn),
    ensures added(s, s.update(k, r), floor, i, pn),
{
    let t = s.update(k, r);
    has_changed(s, k, r);
    assert(ordered(s, floor));
    assert(floor <= s[k].low <= s[k].high < u64::MAX);
    assert(r.low <= pn <= r.high);
    assert forall|q: int| #![trigger among(s, q)] #![trigger among(t, q)] among(t, q) == (among(s, q) || q == pn) by {
        if within(r, q) {
            assert(among(t, q));
            if q != pn { assert(among(s, q)) by { reveal(among); assert(within(s[k], q)); } }
        } else {
            assert(q != pn && !within(s[k], q));
        }
    }
}

/// `pn` is a range of its own.
proof fn add_puts(s: Seq<Range>, floor: int, i: int, pn: int, r: Range)
    requires
        fits(s, floor, i, pn), r.low == pn, r.high == pn,
        i > 0 ==> s[i - 1].high + 1 < pn, i < s.len() ==> pn + 1 < s[i].low,
    ensures added(s, s.insert(i, r), floor, i, pn),
{
    has_with(s, i, r);
    let t = s.insert(i, r);
    assert forall|j: int, k: int| 0 <= j < k < t.len() implies (#[trigger] t[j]).high + 1 < (#[trigger] t[k]).low by {
        let a = if j < i { s[j] } else { s[j - 1] };
        let b = if k < i { s[k] } else { s[k - 1] };
        if j < i && i < k { assert(s[j].high < s[k - 1].low); }
        if j < i && k == i && j < i - 1 { assert(s[j].high < s[i - 1].low); }
        if j == i && i < k - 1 { assert(s[i].high < s[k - 1].low); }
    }
}

/// Without the oldest range.
proof fn drops_first(s: Seq<Range>, floor: int)
    requires ordered(s, floor), s.len() > 1,
    ensures
        ordered(s.remove(0), s[0].high + 1), s.remove(0).last() == s.last(),
        forall|q: int| #[trigger] among(s.remove(0), q) ==> among(s, q),
        forall|q: int| #[trigger] among(s, q) ==> among(s.remove(0), q) || q <= s[0].high,
{
    has_without(s, 0);
    let t = s.remove(0);
    assert forall|j: int| 0 <= j < t.len() implies s[0].high + 1 <= (#[trigger] t[j]).low <= t[j].high < u64::MAX by {
        assert(t[j] == s[j + 1]);
        assert(s[0].high + 1 < s[j + 1].low);
    }
}

impl Received {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.ranges@.len() <= RANGES
        &&& ordered(self.ranges@, self.floor as int)
        &&& self.floor > 0 ==> self.ranges@.len() > 0
        &&& self.waiting <= 2
    }

    /// `q` is remembered as received.
    #[doc(hidden)]
    pub closed spec fn has(self, q: int) -> bool { among(self.ranges@, q) }

    #[doc(hidden)]
    pub closed spec fn spec_floor(self) -> int { self.floor as int }

    #[doc(hidden)]
    pub closed spec fn spec_expected(self) -> int {
        if self.ranges@.len() == 0 { 0 } else { self.ranges@.last().high + 1 }
    }

    #[doc(hidden)]
    pub closed spec fn spec_due(self) -> Option<u64> { self.due }

    /// Nothing received. `max_ack_delay` is how long a single packet waits.
    pub fn new(max_ack_delay: u64) -> (r: Self)
        ensures r.wf(), r.spec_expected() == 0, r.spec_due() is None, forall|q: int| !#[trigger] r.has(q),
    {
        proof { reveal(among); }
        Received { ranges: Vec::new(), floor: 0, newest_at: 0, max_ack_delay, waiting: 0, due: None }
    }

    /// The number after the highest received one. Numbers on the wire are restored against it.
    pub fn expected(&self) -> (r: u64)
        requires self.wf(),
        ensures r == self.spec_expected(),
    {
        let n = self.ranges.len();
        if n == 0 { 0 } else { self.ranges[n - 1].high + 1 }
    }

    /// Packet `pn` is a duplicate, or too old to tell.
    pub fn is_known(&self, pn: u64) -> (r: bool)
        requires self.wf(),
        ensures r == (pn < self.spec_floor() || self.has(pn as int)),
    {
        if pn < self.floor {
            return true;
        }
        let i = self.place(pn);
        i > 0 && pn <= self.ranges[i - 1].high
    }

    /// The number of ranges that start at or below `pn`. New packets are at the end, so this is short.
    fn place(&self, pn: u64) -> (i: usize)
        requires self.wf(),
        ensures
            i <= self.ranges@.len(),
            i > 0 ==> self.ranges@[i - 1].low <= pn,
            i < self.ranges@.len() ==> pn < self.ranges@[i as int].low,
            self.has(pn as int) == (i > 0 && pn <= self.ranges@[i - 1].high),
    {
        let mut i = self.ranges.len();
        while i > 0 && self.ranges[i - 1].low > pn
            invariant
                self.wf(), i <= self.ranges@.len(),
                i < self.ranges@.len() ==> pn < self.ranges@[i as int].low,
            decreases i,
        {
            i -= 1;
        }
        proof {
            reveal(among);
            if i > 0 && pn <= self.ranges@[i - 1].high { assert(within(self.ranges@[i - 1], pn as int)); }
        }
        i
    }

    /// Notes packet `pn` after all its frames were handled (P20). `false` if it was known already.
    pub fn record(&mut self, now: u64, pn: u64, need: Need) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r == (pn < u64::MAX && pn >= old(self).spec_floor() && !old(self).has(pn as int)),
            !r ==> *final(self) == *old(self),
            // P20: nothing but this packet is new.
            forall|q: int| #[trigger] final(self).has(q) ==> old(self).has(q) || q == pn,
            // What is not remembered any more counts as a duplicate.
            r ==> forall|q: int| #[trigger] old(self).has(q) || q == pn ==>
                final(self).has(q) || q < final(self).spec_floor(),
            final(self).spec_floor() >= old(self).spec_floor(),
            r ==> final(self).spec_expected()
                == if pn >= old(self).spec_expected() { pn + 1 } else { old(self).spec_expected() },
            // P15: an ACK causes no ACK.
            need is Nothing ==> final(self).spec_due() == old(self).spec_due(),
            r && !(need is Nothing) ==> final(self).spec_due() is Some,
    {
        if pn < self.floor || pn == u64::MAX {
            return false;
        }
        let i = self.place(pn);
        if i > 0 && pn <= self.ranges[i - 1].high {
            return false;
        }
        let in_order = pn == self.expected();
        if pn >= self.expected() {
            self.newest_at = now;
        }
        self.add(i, pn);
        self.ask(now, need, in_order);
        true
    }

    /// Adds `pn` between the ranges `i - 1` and `i`.
    fn add(&mut self, i: usize, pn: u64)
        requires old(self).wf(), fits(old(self).ranges@, old(self).floor as int, i as int, pn as int),
        ensures
            final(self).wf(),
            forall|q: int| #[trigger] among(final(self).ranges@, q) ==> among(old(self).ranges@, q) || q == pn,
            forall|q: int| #[trigger] among(old(self).ranges@, q) ==>
                among(final(self).ranges@, q) || q < final(self).floor,
            among(final(self).ranges@, pn as int) || pn < final(self).floor,
            final(self).floor >= old(self).floor,
            final(self).ranges@.len() > 0,
            final(self).ranges@.last().high
                == if i == old(self).ranges@.len() { pn } else { old(self).ranges@.last().high },
            final(self).due == old(self).due, final(self).waiting == old(self).waiting,
            final(self).max_ack_delay == old(self).max_ack_delay, final(self).newest_at == old(self).newest_at,
    {
        let ghost s = self.ranges@;
        let ghost floor = self.floor as int;
        let n = self.ranges.len();
        let below = i > 0 && self.ranges[i - 1].high + 1 == pn;
        let above = i < n && self.ranges[i].low == pn + 1;
        if below && above {
            let r = Range { low: self.ranges[i - 1].low, high: self.ranges[i].high };
            proof { add_joins(s, floor, i as int, pn as int, r); }
            self.ranges.remove(i);
            self.ranges[i - 1] = r;
            assert(self.ranges@ =~= s.remove(i as int).update(i - 1, r));
        } else if below || above {
            let k = if below { i - 1 } else { i };
            let r = if below { Range { low: self.ranges[k].low, high: pn } }
                else { Range { low: pn, high: self.ranges[k].high } };
            proof { add_grows(s, floor, i as int, pn as int, k as int, r); }
            self.ranges[k] = r;
            assert(self.ranges@ =~= s.update(k as int, r));
        } else {
            let r = Range { low: pn, high: pn };
            proof { add_puts(s, floor, i as int, pn as int, r); }
            self.ranges.insert(i, r);
            assert(self.ranges@ =~= s.insert(i as int, r));
            if n == RANGES {
                let ghost m = self.ranges@;
                assert(among(m, pn as int));
                proof { drops_first(m, floor); }
                self.floor = self.ranges[0].high + 1;
                self.ranges.remove(0);
                assert(self.ranges@ =~= m.remove(0));
            }
        }
        assert(among(self.ranges@, pn as int) || pn < self.floor);
    }

    /// A duplicate came. It changes only when the next ACK goes out.
    pub fn repeated(&mut self, now: u64, need: Need)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            forall|q: int| #[trigger] final(self).has(q) == old(self).has(q),
            final(self).spec_floor() == old(self).spec_floor(),
            final(self).spec_expected() == old(self).spec_expected(),
            need is Nothing ==> *final(self) == *old(self),
            !(need is Nothing) ==> final(self).spec_due() is Some,
    {
        self.ask(now, need, false);
    }

    fn ask(&mut self, now: u64, need: Need, in_order: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).ranges == old(self).ranges, final(self).floor == old(self).floor,
            need is Nothing ==> *final(self) == *old(self),
            !(need is Nothing) ==> final(self).due is Some,
            old(self).due is Some && !(need is Nothing) ==> final(self).due->0 <= old(self).due->0,
    {
        if let Need::Nothing = need {
            return;
        }
        if self.waiting < 2 {
            self.waiting += 1;
        }
        let at_once = if let Need::AtOnce = need { true } else { !in_order || self.waiting == 2 };
        let at = if at_once { now } else { now.saturating_add(self.max_ack_delay) };
        self.due = match self.due {
            Some(d) if d <= at => Some(d),
            _ => Some(at),
        };
    }

    /// When an ACK must go out, `None` if nothing waits for one.
    pub fn deadline(&self) -> (r: Option<u64>)
        ensures r == self.spec_due(),
    {
        self.due
    }

    /// An ACK was sent.
    pub fn answered(&mut self)
        requires old(self).wf(),
        ensures
            final(self).wf(), final(self).spec_due() is None,
            forall|q: int| #[trigger] final(self).has(q) == old(self).has(q),
            final(self).spec_floor() == old(self).spec_floor(),
            final(self).spec_expected() == old(self).spec_expected(),
    {
        self.waiting = 0;
        self.due = None;
    }

    /// The peer has an ACK whose `largest` was `pn`, so older numbers need not be repeated.
    pub fn forget_below(&mut self, pn: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_floor() >= old(self).spec_floor(),
            final(self).spec_expected() == old(self).spec_expected(),
            final(self).spec_due() == old(self).spec_due(),
            forall|q: int| #[trigger] final(self).has(q) ==> old(self).has(q),
            forall|q: int| #[trigger] old(self).has(q) ==> final(self).has(q) || q < final(self).spec_floor(),
    {
        let n = self.ranges.len();
        if n == 0 {
            return;
        }
        let newest = self.ranges[n - 1].high;
        let pn = if pn < newest { pn } else { newest };
        if pn <= self.floor {
            return;
        }
        while self.ranges[0].high < pn
            invariant
                old(self).wf(), self.wf(), self.floor == old(self).floor, self.due == old(self).due,
                self.ranges@.len() > 0, self.ranges@.last().high == newest, pn <= newest,
                old(self).ranges@.len() > 0, old(self).ranges@.last().high == newest,
                forall|q: int| #[trigger] among(self.ranges@, q) ==> among(old(self).ranges@, q),
                forall|q: int| #[trigger] among(old(self).ranges@, q) ==> among(self.ranges@, q) || q < pn,
            decreases self.ranges@.len(),
        {
            let ghost s = self.ranges@;
            self.ranges.remove(0);
            proof {
                has_without(s, 0);
                assert(self.ranges@ =~= s.remove(0));
                assert(s.last() == self.ranges@.last());
            }
        }
        if self.ranges[0].low < pn {
            let ghost s = self.ranges@;
            let r = Range { low: pn, high: self.ranges[0].high };
            self.ranges[0] = r;
            proof {
                has_changed(s, 0, r);
                assert(self.ranges@ =~= s.update(0, r));
                assert forall|q: int| within(r, q) implies #[trigger] among(s, q) by {
                    reveal(among);
                    assert(within(s[0], q));
                }
            }
        }
        self.floor = pn;
    }

    /// Writes an ACK of at most `room` bytes: the head is returned, the ranges for
    /// [`crate::wire::AckPairs::from_bytes`] replace the content of `pairs`. `None` if nothing was received or `room`
    /// is too small. The newest ranges come first.
    pub fn ack(&self, now: u64, room: usize, pairs: &mut Vec<u8>) -> (r: Option<AckHead>)
        requires self.wf(),
        ensures
            r is Some <==> self.spec_expected() > 0 && room >= 10,
            r matches Some(h) ==> {
                &&& h.largest == self.spec_expected() - 1
                &&& h.first >= 1
                &&& pairs_ok(final(pairs)@)
                &&& 10 + final(pairs)@.len() <= room
                // P20: it names only what was recorded.
                &&& forall|q: int| #[trigger] ack_covers(final(pairs)@, h.largest as int, h.first as int, q)
                    ==> self.has(q)
            },
    {
        pairs.clear();
        let n = self.ranges.len();
        if n == 0 || room < 10 {
            return None;
        }
        let newest = &self.ranges[n - 1];
        let largest = newest.high;
        let (mut low, first) = cut(newest);
        let since = now.saturating_sub(self.newest_at) / 100;
        let delay = if since > 0xFFFF { 0xFFFF } else { since as u16 };
        let mut i = n - 1;
        let mut whole = low == newest.low;
        proof {
            assert forall|q: int| #[trigger] ack_range_has(pairs@, largest as int, first as int, 0, q)
                implies self.has(q) by {
                reveal(among);
                assert(within(self.ranges@[n - 1], q));
            }
        }
        while whole && i > 0 && room - 10 - pairs.len() >= 4
            invariant
                self.wf(), n == self.ranges@.len(), i < n, 10 + pairs@.len() <= room,
                pairs@.len() == 4 * (n - 1 - i), pairs_ok(pairs@),
                low == ack_low(pairs@, largest as int, first as int, pairs@.len() as int / 4),
                whole ==> low == self.ranges@[i as int].low,
                forall|k: int, q: int| 0 <= k <= pairs@.len() / 4
                    && #[trigger] ack_range_has(pairs@, largest as int, first as int, k, q) ==> self.has(q),
            decreases i,
        {
            let older = &self.ranges[i - 1];
            let missing = low - older.high - 1;
            if missing > 0xFFFF {
                break;
            }
            let (next_low, received) = cut(older);
            let ghost p = pairs@;
            let ghost m = p.len() as int / 4;
            push_ack_pair(pairs, AckPair { missing: missing as u16, received });
            proof {
                let t = pairs@;
                pair_added(p, missing as u16, received, largest as int, first as int);
                assert forall|k: int, q: int| 0 <= k <= t.len() / 4
                    && #[trigger] ack_range_has(t, largest as int, first as int, k, q) implies self.has(q) by {
                    if k <= m {
                        assert(ack_range_has(p, largest as int, first as int, k, q));
                    } else {
                        reveal(among);
                        assert(within(self.ranges@[i - 1], q));
                    }
                }
            }
            whole = next_low == older.low;
            low = next_low;
            i -= 1;
        }
        Some(AckHead { largest, delay, first })
    }
}

/// The newest numbers of a range that fit into 16 bits: the lowest of them and how many.
fn cut(r: &Range) -> (c: (u64, u16))
    requires r.low <= r.high < u64::MAX,
    ensures r.low <= c.0 <= r.high, c.1 == r.high - c.0 + 1, c.1 >= 1,
{
    let n = r.high - r.low;
    if n >= 0xFFFF { (r.high - 0xFFFE, 0xFFFF) } else { (r.low, n as u16 + 1) }
}

/// One more pair names one more range and leaves the others as they were.
proof fn pair_added(p: Seq<u8>, missing: u16, received: u16, largest: int, first: int)
    requires p.len() % 4 == 0, pairs_ok(p), p.len() <= 1016, missing != 0, received != 0,
    ensures ({
        let t = p + b16(missing) + b16(received);
        let m = p.len() as int / 4;
        &&& pairs_ok(t)
        &&& t.len() == p.len() + 4
        &&& forall|k: int, q: int| k <= m ==>
            #[trigger] ack_range_has(t, largest, first, k, q) == ack_range_has(p, largest, first, k, q)
        &&& ack_high(t, largest, first, m + 1) == ack_low(p, largest, first, m) - missing - 1
        &&& ack_low(t, largest, first, m + 1) == ack_low(p, largest, first, m) - missing - received
    }),
{
    let t = p + b16(missing) + b16(received);
    let m = p.len() as int / 4;
    let k = 4 * m;
    assert(t[k] == b16(missing)[0] && t[k + 1] == b16(missing)[1]);
    assert(t[k + 2] == b16(received)[0] && t[k + 3] == b16(received)[1]);
    assert(u16_at(t, 4 * m) == missing && u16_at(t, 4 * m + 2) == received);
    assert forall|i: int| 0 <= i < t.len() / 2 implies #[trigger] u16_at(t, 2 * i) != 0 by {
        if i < p.len() / 2 { assert(u16_at(t, 2 * i) == u16_at(p, 2 * i)); }
        else if i == p.len() / 2 { assert(2 * i == 4 * m); } else { assert(2 * i == 4 * m + 2); }
    }
    assert forall|k: int| k <= m implies #[trigger] ack_low(t, largest, first, k) == ack_low(p, largest, first, k) by {
        low_same(p, t, largest, first, k);
    }
    assert forall|k: int, q: int| k <= m implies
        #[trigger] ack_range_has(t, largest, first, k, q) == ack_range_has(p, largest, first, k, q) by {
        assert(ack_low(t, largest, first, k) == ack_low(p, largest, first, k));
        if k > 0 {
            assert(ack_low(t, largest, first, k - 1) == ack_low(p, largest, first, k - 1));
            assert(u16_at(t, 4 * (k - 1)) == u16_at(p, 4 * (k - 1)));
        }
    }
    assert(ack_low(t, largest, first, m) == ack_low(p, largest, first, m));
}

proof fn low_same(p: Seq<u8>, t: Seq<u8>, largest: int, first: int, k: int)
    requires k <= p.len() / 4, p.len() <= t.len(), forall|i: int| 0 <= i < p.len() ==> t[i] == p[i],
    ensures ack_low(t, largest, first, k) == ack_low(p, largest, first, k),
    decreases k,
{
    if k > 0 {
        low_same(p, t, largest, first, k - 1);
        assert(u16_at(t, 4 * (k - 1)) == u16_at(p, 4 * (k - 1)));
        assert(u16_at(t, 4 * (k - 1) + 2) == u16_at(p, 4 * (k - 1) + 2));
    }
}

} // verus!
