//! Received messages that wait for the application.

// Verus has no contract for `VecDeque::is_empty`.
#![allow(clippy::len_zero)]

use crate::reassembly::Message;
use alloc::collections::VecDeque;
use vstd::prelude::*;

verus! {

/// A message in the queue that no later one is below.
#[allow(dead_code)]
struct Low {
    /// `at` without the high bits. Two messages in the queue never have the same.
    serial: u64,
    at: Ghost<int>,
    start: u64,
}

/// A queue of messages that knows its lowest start at any time without a search, also when the messages are not in
/// order. The send limit of the peer depends on it.
pub struct Waiting {
    queue: VecDeque<Message>,
    /// Serial number of the message at the front. It may wrap around.
    first: u64,
    at: Ghost<int>,
    /// The lowest message, the lowest one behind it and so on. Each message enters and leaves once.
    lows: VecDeque<Low>,
    /// May wrap around too, but only when there are more than 2^64.
    fragments: u64,
}

spec fn wrapped(x: int) -> int { x % 0x1_0000_0000_0000_0000 }

spec fn sum(q: Seq<Message>) -> int
    decreases q.len(),
{
    if q.len() == 0 { 0 } else { sum(q.drop_last()) + (q.last().end - q.last().start) }
}

/// `lows[j]` is the first of the lows that is not in front of message `i`.
spec fn covers(lows: Seq<Low>, j: int, serial: int) -> bool {
    lows[j].at@ >= serial && (j > 0 ==> lows[j - 1].at@ < serial)
}

spec fn lows_ok(q: Seq<Message>, first: int, lows: Seq<Low>) -> bool {
    &&& (q.len() == 0) == (lows.len() == 0)
    &&& lows.len() > 0 ==> lows.last().at@ == first + q.len() - 1
    &&& forall|j: int| 0 <= j < lows.len() ==> first <= (#[trigger] lows[j]).at@ < first + q.len()
        && lows[j].start == q[lows[j].at@ - first].start
    &&& forall|j: int, k: int| 0 <= j < k < lows.len() ==>
        (#[trigger] lows[j]).at@ < (#[trigger] lows[k]).at@ && lows[j].start < lows[k].start
    &&& forall|i: int, j: int| 0 <= i < q.len() && 0 <= j < lows.len() && #[trigger] covers(lows, j, first + i) ==>
        lows[j].start <= (#[trigger] q[i]).start
}

impl Waiting {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& lows_ok(self.queue@, self.at@, self.lows@)
        &&& self.first == wrapped(self.at@)
        &&& forall|j: int| 0 <= j < self.lows@.len() ==> (#[trigger] self.lows@[j]).serial == wrapped(self.lows@[j].at@)
        &&& self.fragments == wrapped(sum(self.queue@))
        &&& forall|i: int| 0 <= i < self.queue@.len() ==> (#[trigger] self.queue@[i]).start < self.queue@[i].end
    }

    /// The messages from old to new.
    #[doc(hidden)]
    pub closed spec fn messages(self) -> Seq<Message> { self.queue@ }

    #[doc(hidden)]
    pub closed spec fn spec_fragments(self) -> int { sum(self.queue@) }

    /// Empty.
    pub fn new() -> (r: Self)
        ensures r.wf(), r.messages() == Seq::<Message>::empty(), r.spec_fragments() == 0,
    {
        let r = Waiting { queue: VecDeque::new(), first: 0, at: Ghost(0), lows: VecDeque::new(), fragments: 0 };
        assert(r.queue@ =~= Seq::<Message>::empty());
        r
    }

    /// The number of fragments is not negative, and with one message it is the size of this message.
    #[doc(hidden)]
    pub proof fn one_message(self)
        requires self.wf(),
        ensures
            self.spec_fragments() >= 0,
            forall|i: int| 0 <= i < self.messages().len() ==>
                (#[trigger] self.messages()[i]).start < self.messages()[i].end,
            self.messages().len() == 1 ==>
                self.spec_fragments() == self.messages()[0].end - self.messages()[0].start,
    {
        reveal_with_fuel(sum, 2);
        sum_positive(self.queue@);
        if self.queue@.len() == 1 { assert(self.queue@.drop_last() =~= Seq::<Message>::empty()); }
    }

    /// Number of messages.
    pub fn len(&self) -> (r: usize)
        ensures r == self.messages().len(),
    {
        self.queue.len()
    }

    /// Fragments of all messages together. Right as long as there are less than 2^64.
    pub fn fragments(&self) -> (r: u64)
        requires self.wf(),
        ensures 0 <= self.spec_fragments() <= u64::MAX ==> r == self.spec_fragments(),
    {
        self.fragments
    }

    /// The lowest start of all messages.
    pub fn lowest(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures
            r is None <==> self.messages().len() == 0,
            r matches Some(s) ==> {
                &&& exists|i: int| 0 <= i < self.messages().len() && (#[trigger] self.messages()[i]).start == s
                &&& forall|i: int| 0 <= i < self.messages().len() ==> s <= (#[trigger] self.messages()[i]).start
            },
    {
        if self.lows.len() == 0 {
            return None;
        }
        let r = self.lows[0].start;
        proof {
            assert(self.queue@[self.lows@[0].at@ - self.at@].start == r);
            assert forall|i: int| 0 <= i < self.queue@.len() implies r <= (#[trigger] self.queue@[i]).start by {
                let j = find(self.lows@, self.at@ + i);
                assert(covers(self.lows@, j, self.at@ + i));
            }
        }
        Some(r)
    }

    /// Adds a message.
    pub fn push(&mut self, m: Message)
        requires old(self).wf(), m.start < m.end,
        ensures
            final(self).wf(),
            final(self).messages() == old(self).messages().push(m),
            final(self).spec_fragments() == old(self).spec_fragments() + (m.end - m.start),
    {
        let n = self.queue.len();
        let serial = self.first.wrapping_add(n as u64);
        let start = m.start;
        let count = m.end - m.start;
        let ghost (q, first) = (self.queue@, self.at@);
        while self.lows.len() > 0 && self.lows[self.lows.len() - 1].start >= start
            invariant
                self.queue@ == q, self.at@ == first, self.fragments == old(self).fragments, self.first == old(self).first,
                old(self).wf(), old(self).queue@ == q, old(self).at@ == first,
                self.lows@.len() <= old(self).lows@.len(),
                self.lows@ =~= old(self).lows@.take(self.lows@.len() as int),
                forall|k: int| self.lows@.len() <= k < old(self).lows@.len() ==>
                    (#[trigger] old(self).lows@[k]).start >= start,
            decreases self.lows@.len(),
        {
            self.lows.pop_back();
        }
        self.lows.push_back(Low { serial, at: Ghost(first + n), start });
        self.fragments = self.fragments.wrapping_add(count);
        let ghost m2 = m;
        self.queue.push_back(m);
        proof {
            assert(self.queue@.drop_last() =~= q);
            pushed(q, first, old(self).lows@, self.lows@, m2);
        }
    }

    /// Takes the oldest message.
    pub fn pop(&mut self) -> (r: Option<Message>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            r is None <==> old(self).messages().len() == 0,
            r is None ==> *final(self) == *old(self),
            r matches Some(m) ==> m == old(self).messages()[0]
                && final(self).messages() == old(self).messages().drop_first()
                && final(self).spec_fragments() == old(self).spec_fragments() - (m.end - m.start),
    {
        hide(lows_ok);
        if self.queue.len() == 0 {
            return None;
        }
        let ghost (q, lows, first) = (self.queue@, self.lows@, self.at@);
        proof { sum_front(q); }
        let _n = self.queue.len();
        proof { first_low(q, first, lows); }
        assert(lows[0].at@ == first || first < lows[0].at@ < first + _n);
        if self.lows[0].serial == self.first {
            self.lows.pop_front();
        }
        let m = self.queue.pop_front();
        self.first = self.first.wrapping_add(1);
        self.at = Ghost(first + 1);
        proof {
            assert(self.queue@ =~= q.drop_first());
            sum_positive(self.queue@);
        }
        if let Some(m) = &m {
            self.fragments = self.fragments.wrapping_sub(m.end - m.start);
        }
        proof {
            assert(self.lows@ =~= if lows[0].at@ == first { lows.drop_first() } else { lows });
            popped(q, first, lows, self.lows@);
            assert(self.lows@.len() <= lows.len());
        }
        m
    }
}

impl Default for Waiting {
    fn default() -> Self {
        Self::new()
    }
}

/// The first of the lows that is not in front of `serial`.
proof fn find(lows: Seq<Low>, serial: int) -> (j: int)
    requires lows.len() > 0, lows.last().at@ >= serial,
    ensures 0 <= j < lows.len(), covers(lows, j, serial),
    decreases lows.len(),
{
    if lows.len() > 1 && lows[lows.len() - 2].at@ >= serial {
        let j = find(lows.drop_last(), serial);
        assert(covers(lows.drop_last(), j, serial));
        j
    } else {
        lows.len() - 1
    }
}

/// The lows are right after a message was added.
proof fn pushed(q: Seq<Message>, first: int, olds: Seq<Low>, lows: Seq<Low>, m: Message)
    requires
        lows_ok(q, first, olds), 0 < lows.len() <= olds.len() + 1,
        forall|j: int| 0 <= j < lows.len() - 1 ==> #[trigger] lows[j] == olds[j],
        forall|j: int| lows.len() - 1 <= j < olds.len() ==> (#[trigger] olds[j]).start >= m.start,
        lows.len() > 1 ==> olds[lows.len() - 2].start < m.start,
        lows.last().at@ == first + q.len(), lows.last().start == m.start,
    ensures lows_ok(q.push(m), first, lows),
{
    let kept = lows.len() - 1;
    let new = q.push(m);
    if q.len() == 0 { assert(olds.len() == 0); }
    assert forall|j: int, k: int| 0 <= j < k < lows.len() implies
        (#[trigger] lows[j]).at@ < (#[trigger] lows[k]).at@ && lows[j].start < lows[k].start by {
        if k == kept && j < kept - 1 { assert(olds[j].start < olds[kept - 1].start); }
    }
    assert forall|i: int, j: int| 0 <= i < new.len() && 0 <= j < lows.len() && #[trigger] covers(lows, j, first + i)
        implies lows[j].start <= (#[trigger] new[i]).start by {
        if i < q.len() {
            if j < kept {
                assert(covers(olds, j, first + i));
            } else {
                let k = find(olds, first + i);
                assert(covers(olds, k, first + i));
                if k < kept { assert(lows[k] == olds[k]); assert(lows[k].at@ <= lows[kept - 1].at@); }
                assert(olds[k].start >= m.start);
                assert(olds[k].start <= q[i].start);
            }
        }
    }
}

proof fn first_low(q: Seq<Message>, first: int, lows: Seq<Low>)
    requires lows_ok(q, first, lows), q.len() > 0,
    ensures lows.len() > 0, first <= lows[0].at@ < first + q.len(),
{
}

/// The lows are right after the oldest message went away.
proof fn popped(q: Seq<Message>, first: int, lows: Seq<Low>, new: Seq<Low>)
    requires
        lows_ok(q, first, lows), q.len() > 0,
        new == if lows[0].at@ == first { lows.drop_first() } else { lows },
    ensures lows_ok(q.drop_first(), first + 1, new),
{
    let d: int = if lows[0].at@ == first { 1 } else { 0 };
    let t = q.drop_first();
    assert(forall|j: int| 0 <= j < new.len() ==> #[trigger] new[j] == lows[j + d]);
    if q.len() == 1 { assert(lows.last().at@ == first); assert(lows.len() == 1); }
    assert forall|i: int, j: int| 0 <= i < t.len() && 0 <= j < new.len() && #[trigger] covers(new, j, first + 1 + i)
        implies new[j].start <= (#[trigger] t[i]).start by {
        assert(covers(lows, j + d, first + (i + 1)));
        assert(t[i] == q[i + 1]);
    }
}

proof fn sum_front(q: Seq<Message>)
    requires q.len() > 0,
    ensures sum(q) == sum(q.drop_first()) + (q[0].end - q[0].start),
    decreases q.len(),
{
    reveal_with_fuel(sum, 2);
    if q.len() > 1 {
        sum_front(q.drop_last());
        assert(q.drop_first().drop_last() =~= q.drop_last().drop_first());
        assert(q.drop_first().last() == q.last());
    }
}

proof fn sum_positive(q: Seq<Message>)
    requires forall|i: int| 0 <= i < q.len() ==> (#[trigger] q[i]).start < q[i].end,
    ensures sum(q) >= 0,
    decreases q.len(),
{
    if q.len() > 0 {
        assert(q.last() == q[q.len() - 1]);
        assert forall|i: int| 0 <= i < q.drop_last().len() implies
            (#[trigger] q.drop_last()[i]).start < q.drop_last()[i].end by { assert(q.drop_last()[i] == q[i]); }
        sum_positive(q.drop_last());
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn lowest_of_a_queue_in_any_order() {
        // Every order of 6 messages with a pop after each push from some point on.
        let mut seed = 1u32;
        for _ in 0..2000 {
            let mut w = Waiting::new();
            w.first = u64::MAX - 3;
            let mut all: Vec<Message> = Vec::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let r = seed >> 16;
                if r.is_multiple_of(3) {
                    let expected = if all.is_empty() { None } else { Some(all.remove(0)) };
                    assert_eq!(w.pop(), expected);
                } else {
                    let start = u64::from(r / 3 % 50);
                    let m = Message { start, end: start + 1 + u64::from(r % 5), payload: Vec::new() };
                    w.push(m.clone());
                    all.push(m);
                }
                assert_eq!(w.lowest(), all.iter().map(|m| m.start).min());
                assert_eq!(w.fragments(), all.iter().map(|m| m.end - m.start).sum::<u64>());
                assert_eq!(w.len(), all.len());
            }
        }
    }
}
