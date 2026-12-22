//! The receive window of a stream: puts fragments in order and joins them to messages (spec section 6.3).
//!
//! All QoS modes use it. They differ only in when they call [`Reassembly::take`] and [`Reassembly::skip_to`].
//!
//! The time of a fragment does not depend on the size of its message: neighbouring fragments form a *run*, and the two
//! ends of a run know each other. A gap costs one slot for each missing number. A peer that jumps a whole window with each
//! best-effort fragment pays with its own packets and costs us a window of slots each time: it knows the tag, so A4 of the
//! spec covers it. Memory follows the disorder and
//! not the size of the window, so hundreds of streams with large windows stay cheap while packets arrive in order.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use vstd::prelude::*;

#[cfg(verus_only)]
use crate::fragment::count_spec;

verus! {

/// A slot of the window, as mathematics.
#[doc(hidden)]
pub ghost enum SlotV {
    /// Nothing arrived yet.
    Empty,
    /// It was delivered or given up. A fragment for it is a duplicate.
    Finished,
    /// The fragment waits for the rest of its message.
    Held { first: bool, last: bool, payload: Seq<u8> },
}

enum Slot {
    Empty,
    /// `at` is the time when the fragment came.
    Finished { at: u64 },
    /// `far` is the number of the other end of the run. It is right only in the two end slots.
    Held { first: bool, last: bool, far: u64, at: u64, payload: Vec<u8> },
}

/// What happened to a fragment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insert {
    /// It was here before, or its message is finished. Nothing changed.
    Duplicate,
    /// Its number is `base + window` or higher. Nothing changed. An error of the peer in the reliable modes.
    /// `u64::MAX` never fits, but no stream gets that far.
    Ahead,
    /// It cannot belong to a correct sequence of messages. Nothing changed. An error of the peer.
    Invalid,
    /// It is stored and its message is still incomplete.
    Stored,
    /// The start of its message was given up with [`Reassembly::skip_to`], so it was given up too.
    Dropped,
    /// It is stored and completes the message that starts at this number, see [`Reassembly::take`].
    Complete(u64),
}

/// A message that arrived completely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Number of its first fragment.
    pub start: u64,
    /// Number after its last fragment.
    pub end: u64,
    /// Its bytes.
    pub payload: Vec<u8>,
}

/// The receive window of one stream.
pub struct Reassembly {
    window: usize,
    /// Everything below is finished.
    base: u64,
    /// The slots from `base` on. Slots behind the end are empty.
    slots: VecDeque<Slot>,
    /// A message ended directly below `base`, so the next fragment must be a first one.
    boundary: bool,
    /// The most slots in use since `slots` got its memory.
    most: usize,
}

/// A window that used more slots than this gives its memory back when it is empty.
const KEEP: usize = 64;

spec fn slot_view(s: Slot) -> SlotV {
    match s {
        Slot::Empty => SlotV::Empty,
        Slot::Finished { .. } => SlotV::Finished,
        Slot::Held { first, last, payload, .. } => SlotV::Held { first, last, payload: payload@ },
    }
}

spec fn held(s: Seq<Slot>, i: int) -> bool { 0 <= i < s.len() && s[i] is Held }
spec fn first(s: Seq<Slot>, i: int) -> bool { s[i]->Held_first }
spec fn last(s: Seq<Slot>, i: int) -> bool { s[i]->Held_last }
spec fn far(s: Seq<Slot>, i: int) -> int { s[i]->Held_far as int }

/// Slot `i` and the one before belong to the same message.
spec fn joined(s: Seq<Slot>, i: int) -> bool { held(s, i - 1) && held(s, i) && !first(s, i) }

/// The slots `a..=z` are a run that cannot be made longer with what is here, and its ends know each other.
spec fn run(s: Seq<Slot>, base: int, a: int, z: int) -> bool {
    &&& 0 <= a <= z < s.len()
    &&& forall|k: int| a <= k <= z ==> held(s, k)
    &&& forall|k: int| a < k <= z ==> #[trigger] joined(s, k)
    &&& !joined(s, a)
    &&& !joined(s, z + 1)
    &&& far(s, a) == base + z
    &&& far(s, z) == base + a
}

/// Neighbours fit: a first fragment comes exactly after a last one or a delivered message.
spec fn neighbours_ok(s: Seq<Slot>, i: int) -> bool {
    &&& s[i] is Held && s[i + 1] is Held ==> last(s, i) == first(s, i + 1)
    &&& s[i] is Held && s[i + 1] is Finished ==> last(s, i)
    &&& s[i] is Finished && s[i + 1] is Held ==> first(s, i + 1)
}

spec fn slots_ok(s: Seq<Slot>, base: int, boundary: bool) -> bool {
    &&& forall|i: int| 0 <= i < s.len() - 1 ==> #[trigger] neighbours_ok(s, i)
    &&& boundary && held(s, 0) ==> first(s, 0)
    &&& forall|i: int| #[trigger] held(s, i) && !joined(s, i) ==> run(s, base, i, far(s, i) - base)
    &&& forall|i: int| #[trigger] held(s, i) && !joined(s, i + 1) ==> run(s, base, far(s, i) - base, i)
    &&& forall|i: int| #[trigger] held(s, i) && s[i]->Held_payload@.len() == 0 ==> first(s, i) && last(s, i)
}

/// `base` can stay at this slot: something is missing here, or a message starts.
spec fn open(s: Slot) -> bool { s is Empty || s is Held && s->Held_first }

/// After this slot a new message must start.
spec fn ends(s: Slot) -> bool { s is Finished || s is Held && s->Held_last }

/// Slot `i` is free, a fragment with these flags fits there, and its run will be `a..=z`.
spec fn placed(s: Seq<Slot>, base: int, boundary: bool, i: int, first_: bool, last_: bool, a: int, z: int) -> bool {
    &&& i == 0 && boundary ==> first_
    &&& i > 0 && held(s, i - 1) ==> last(s, i - 1) == first_
    &&& 0 < i <= s.len() && s[i - 1] is Finished ==> first_
    &&& held(s, i + 1) ==> first(s, i + 1) == last_
    &&& i + 1 < s.len() && s[i + 1] is Finished ==> last_
    &&& if held(s, i - 1) && !first_ { a == far(s, i - 1) - base } else { a == i }
    &&& if held(s, i + 1) && !last_ { z == far(s, i + 1) - base } else { z == i }
}

/// The payloads of the slots `from..to`, one behind the other.
#[doc(hidden)]
pub open spec fn join(at: spec_fn(int) -> SlotV, from: int, to: int) -> Seq<u8>
    decreases to - from,
{
    if to <= from { Seq::empty() } else { join(at, from, to - 1) + at(to - 1)->Held_payload }
}

/// The slots `a..=z` hold exactly one whole message.
#[doc(hidden)]
pub open spec fn complete(at: spec_fn(int) -> SlotV, a: int, z: int) -> bool {
    &&& a <= z
    &&& forall|q: int| a <= q <= z ==> {
        &&& #[trigger] at(q) is Held
        &&& at(q)->Held_first == (q == a)
        &&& at(q)->Held_last == (q == z)
    }
}

/// `base` may move over this slot on its own: it is finished, or its message lost its start.
#[doc(hidden)]
pub open spec fn passed(s: SlotV) -> bool { s is Finished || s is Held && !s->Held_first }

/// A message is known to end with this slot.
#[doc(hidden)]
pub open spec fn message_ends(s: SlotV) -> bool { s is Finished || s is Held && s->Held_last }

/// What is finished stays finished, so no fragment and no message can come twice (P5).
#[doc(hidden)]
pub open spec fn keeps_finished(old_at: spec_fn(int) -> SlotV, new_at: spec_fn(int) -> SlotV) -> bool {
    forall|q: int| #[trigger] old_at(q) is Finished ==> new_at(q) is Finished
}

impl Reassembly {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        &&& self.wf_inside()
        &&& self.slots@.len() > 0 ==> open(self.slots@[0])
    }

    /// What holds while `base` still has to move.
    spec fn wf_inside(self) -> bool {
        &&& 1 <= self.window <= 0xFFFF
        &&& self.slots@.len() <= self.window
        &&& self.base + self.slots@.len() <= u64::MAX
        &&& slots_ok(self.slots@, self.base as int, self.boundary)
    }

    /// Slot number `q` of the whole stream.
    #[doc(hidden)]
    pub closed spec fn slot(self, q: int) -> SlotV {
        if q < self.base { SlotV::Finished }
        else if q < self.base + self.slots@.len() { slot_view(self.slots@[q - self.base]) }
        else { SlotV::Empty }
    }

    #[doc(hidden)]
    pub open spec fn at(self) -> spec_fn(int) -> SlotV { |q: int| self.slot(q) }

    #[doc(hidden)]
    pub closed spec fn spec_base(self) -> int { self.base as int }

    #[doc(hidden)]
    pub closed spec fn spec_window(self) -> int { self.window as int }

    /// A message was delivered directly below `base`, or nothing was received yet.
    #[doc(hidden)]
    pub closed spec fn spec_boundary(self) -> bool { self.boundary }

    /// The fragment can stand next to what is already here.
    #[doc(hidden)]
    pub open spec fn fits(self, q: int, first: bool, last: bool, len: int) -> bool {
        &&& len == 0 ==> first && last
        &&& self.slot(q - 1) matches SlotV::Held { last: l, .. } ==> l == first
        &&& self.slot(q + 1) matches SlotV::Held { first: f, .. } ==> f == last
        &&& q > self.spec_base() && self.slot(q - 1) is Finished ==> first
        &&& q == self.spec_base() && self.spec_boundary() ==> first
        &&& self.slot(q + 1) is Finished ==> last
    }

    /// An empty window of `window` fragments that starts at number 0. `None` if `window` is 0.
    pub fn new(window: u16) -> (r: Option<Self>)
        ensures
            r is Some <==> window != 0,
            r matches Some(w) ==> {
                &&& w.wf()
                &&& w.spec_base() == 0
                &&& w.spec_window() == window
                &&& w.spec_boundary()
                &&& forall|q: int| 0 <= q ==> #[trigger] w.slot(q) is Empty
            },
    {
        if window == 0 {
            return None;
        }
        Some(Reassembly { window: window as usize, base: 0, slots: VecDeque::new(), boundary: true, most: 0 })
    }

    /// The lowest number that is not finished. Numbers on the wire are restored against it.
    pub fn base(&self) -> (r: u64)
        ensures r == self.spec_base(),
    {
        self.base
    }

    /// Size of the window in fragments.
    pub fn window(&self) -> (r: usize)
        ensures r == self.spec_window(),
    {
        self.window
    }

    /// `base` never rests on something finished or on the rest of a cut message, so it moves whenever it can.
    pub proof fn base_is_open(self)
        requires self.wf(),
        ensures
            !(self.slot(self.spec_base()) is Finished),
            self.slot(self.spec_base()) is Held ==> self.slot(self.spec_base())->Held_first,
    {
    }

    /// Only slots inside the window can hold something, so memory is limited (P11).
    pub proof fn held_is_in_window(self, q: int)
        requires self.wf(),
        ensures
            self.slot(q) is Held ==> self.spec_base() <= q,
            !(self.slot(q) is Empty) ==> q < self.spec_base() + self.spec_window(),
    {
    }

    #[doc(hidden)]
    pub proof fn small(self)
        requires self.wf(),
        ensures 1 <= self.spec_window() <= 0xFFFF, 0 <= self.spec_base() <= u64::MAX,
    {
    }

    #[doc(hidden)]
    pub proof fn below_base(self, q: int)
        requires q < self.spec_base(),
        ensures self.slot(q) is Finished,
    {
    }

    /// Stores a fragment that came at time `now`, in any unit. Only [`Reassembly::front`] uses the time.
    pub fn insert(&mut self, now: u64, seq: u64, first: bool, last: bool, payload: &[u8]) -> (r: Insert)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_window() == old(self).spec_window(),
            !(r is Dropped) ==> final(self).spec_base() == old(self).spec_base()
                && final(self).spec_boundary() == old(self).spec_boundary(),
            r is Duplicate <==> !(old(self).slot(seq as int) is Empty),
            r is Ahead <==> old(self).slot(seq as int) is Empty
                && (seq >= old(self).spec_base() + old(self).spec_window() || seq == u64::MAX),
            r is Invalid ==> !old(self).fits(seq as int, first, last, payload@.len() as int),
            r is Stored || r is Complete ==> {
                &&& old(self).fits(seq as int, first, last, payload@.len() as int)
                &&& final(self).slot(seq as int) == SlotV::Held { first, last, payload: payload@ }
                &&& forall|q: int| q != seq ==> #[trigger] final(self).slot(q) == old(self).slot(q)
            },
            r is Duplicate || r is Ahead || r is Invalid ==> *final(self) == *old(self),
            r is Dropped <==> old(self).slot(seq as int) is Empty && seq == old(self).spec_base() && !first
                && old(self).fits(seq as int, first, last, payload@.len() as int)
                && old(self).spec_window() > 0 && seq != u64::MAX,
            r is Dropped ==> {
                &&& final(self).spec_base() > seq
                &&& forall|q: int| q >= final(self).spec_base() ==> #[trigger] final(self).slot(q) == old(self).slot(q)
                &&& forall|q: int| seq < q < final(self).spec_base() ==> passed(#[trigger] old(self).slot(q))
                &&& final(self).spec_boundary() == if final(self).spec_base() == seq + 1 { last } else {
                    message_ends(old(self).slot(final(self).spec_base() - 1))
                }
            },
            keeps_finished(old(self).at(), final(self).at()),
            r matches Insert::Complete(a) ==> a <= seq
                && exists|z: int| seq <= z && #[trigger] complete(final(self).at(), a as int, z),
            r is Stored ==> forall|a: int, z: int| a <= seq <= z ==> !#[trigger] complete(final(self).at(), a, z),
    {
        hide(slots_ok);
        hide(complete);
        if seq < self.base {
            return Insert::Duplicate;
        }
        if seq - self.base >= self.window as u64 || seq == u64::MAX {
            return Insert::Ahead;
        }
        let i = (seq - self.base) as usize;
        if i < self.slots.len() {
            match self.slots[i] {
                Slot::Empty => {}
                _ => return Insert::Duplicate,
            }
        }
        let Some((a, z)) = self.place(i, first, last, payload.len()) else { return Insert::Invalid; };
        self.store(now, i, a, z, first, last, payload);
        if i == 0 && !first {
            let ghost middle = *self;
            self.advance(seq);
            proof {
                assert(middle.slot(seq as int) is Held);
                assert(!open(middle.slots@[0])) by { let _ = slot_view(middle.slots@[0]); }
                assert(!first && middle.base == seq && self.base > seq);
                assert forall|q: int| q >= self.base implies #[trigger] self.slot(q) == old(self).slot(q) by {
                    assert(self.slot(q) == middle.slot(q));
                }
                assert forall|q: int| seq < q < self.base implies passed(#[trigger] old(self).slot(q)) by {
                    assert(passed(middle.slot(q)));
                }
                let q = self.base - 1;
                assert(self.boundary == message_ends(middle.slot(q)));
            }
            return Insert::Dropped;
        }
        let done = self.is_first(a) && self.is_last(z);
        proof {
            run_completes(*self, a as int, z as int);
            let end = self.base + z;
            assert(done ==> seq <= end && complete(self.at(), self.base + a, end));
            assert forall|x: int, y: int| x <= seq <= y && !done implies !#[trigger] complete(self.at(), x, y) by {
                if complete(self.at(), x, y) {
                    complete_is_run(*self, x, y, seq as int, a as int, z as int);
                }
            }
        }
        if !done {
            return Insert::Stored;
        }
        let start = self.base + a as u64;
        assert(exists|z: int| seq <= z && #[trigger] complete(self.at(), start as int, z));
        Insert::Complete(start)
    }

    /// The run that slot `i` will be part of, or `None` if the fragment does not fit there.
    fn place(&self, i: usize, first: bool, last: bool, len: usize) -> (r: Option<(usize, usize)>)
        requires
            self.wf(), i < self.window, self.base + i < u64::MAX,
            i < self.slots@.len() ==> self.slots@[i as int] is Empty,
        ensures
            r is Some <==> self.fits(self.base + i, first, last, len as int),
            r matches Some((a, z)) ==>
                placed(self.slots@, self.base as int, self.boundary, i as int, first, last, a as int, z as int)
                && (len == 0 ==> first && last),
    {
        if len == 0 && !(first && last) {
            return None;
        }
        let n = self.slots.len();
        let mut a = i;
        if i == 0 {
            if self.boundary && !first {
                return None;
            }
        } else if i <= n {
            match &self.slots[i - 1] {
                Slot::Empty => {}
                Slot::Finished { .. } => if !first { return None; },
                Slot::Held { last: before, far: f, .. } => {
                    if *before != first {
                        return None;
                    }
                    if !first {
                        proof {
                            assert(held(self.slots@, i - 1) && !joined(self.slots@, i as int));
                            assert(run(self.slots@, self.base as int, far(self.slots@, i - 1) - self.base, i - 1));
                        }
                        a = (*f - self.base) as usize;
                    }
                }
            }
        }
        let mut z = i;
        if i + 1 < n {
            match &self.slots[i + 1] {
                Slot::Empty => {}
                Slot::Finished { .. } => if !last { return None; },
                Slot::Held { first: next, far: f, .. } => {
                    if *next != last {
                        return None;
                    }
                    if !last {
                        proof {
                            assert(held(self.slots@, i + 1) && !joined(self.slots@, i + 1));
                            assert(run(self.slots@, self.base as int, i + 1, far(self.slots@, i + 1) - self.base));
                        }
                        z = (*f - self.base) as usize;
                    }
                }
            }
        }
        Some((a, z))
    }

    /// Puts the fragment into slot `i` and joins the runs beside it to `a..=z`.
    #[allow(clippy::too_many_arguments)]
    fn store(&mut self, now: u64, i: usize, a: usize, z: usize, first: bool, last: bool, payload: &[u8])
        requires
            old(self).wf(), i < old(self).window, old(self).base + i < u64::MAX,
            i < old(self).slots@.len() ==> old(self).slots@[i as int] is Empty,
            placed(old(self).slots@, old(self).base as int, old(self).boundary, i as int, first, last, a as int, z as int),
            payload@.len() == 0 ==> first && last,
        ensures
            i > 0 || first ==> final(self).wf(),
            final(self).wf_inside(),
            final(self).window == old(self).window,
            final(self).base == old(self).base,
            final(self).boundary == old(self).boundary,
            final(self).slot(old(self).base + i) == (SlotV::Held { first, last, payload: payload@ }),
            forall|q: int| q != old(self).base + i ==> #[trigger] final(self).slot(q) == old(self).slot(q),
            run(final(self).slots@, final(self).base as int, a as int, z as int), a <= i <= z,
    {
        hide(slots_ok);
        hide(run);
        let ghost before = self.slots@;
        let ghost n = before.len();
        proof { placed_in_range(before, self.base as int, self.boundary, i as int, first, last, a as int, z as int); }
        while self.slots.len() <= i
            invariant
                n == before.len(), n <= self.slots@.len(), self.slots@.len() <= i + 1 || self.slots@.len() == n,
                forall|k: int| 0 <= k < n ==> #[trigger] self.slots@[k] == before[k],
                forall|k: int| n <= k < self.slots@.len() ==> #[trigger] self.slots@[k] is Empty,
                self.window == old(self).window, self.base == old(self).base, self.boundary == old(self).boundary,
            decreases i + 1 - self.slots@.len(),
        {
            self.slots.push_back(Slot::Empty);
        }
        let mut copy: Vec<u8> = Vec::with_capacity(payload.len());
        copy.extend_from_slice(payload);
        let base = self.base;
        self.slots[i] = Slot::Held { first, last, far: base + i as u64, at: now, payload: copy };
        self.set_far(a, base + z as u64);
        self.set_far(z, base + a as u64);
        proof {
            let s = self.slots@;
            assert(copy@ =~= payload@);
            assert forall|k: int| 0 <= k < s.len() && k != i implies
                (#[trigger] slot_view(s[k])) == if k < before.len() { slot_view(before[k]) } else { SlotV::Empty } by {}
            insert_keeps_order(before, s, base as int, self.boundary, i as int, a as int, z as int);
            assert forall|q: int| q != base + i implies #[trigger] self.slot(q) == old(self).slot(q) by {
                if base <= q < base + s.len() { let _ = slot_view(s[q - base]); }
            }
            assert(i > 0 || first ==> open(s[0])) by { let _ = slot_view(s[0]); }
        }
    }

    /// Takes the complete message that starts at number `start`. Its fragments are finished afterwards.
    pub fn take(&mut self, start: u64) -> (r: Option<Message>)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_window() == old(self).spec_window(),
            final(self).spec_base() >= old(self).spec_base(),
            final(self).spec_boundary() == (old(self).spec_boundary() || final(self).spec_base() > old(self).spec_base()),
            r is None ==> *final(self) == *old(self) && forall|z: int| !#[trigger] complete(old(self).at(), start as int, z),
            r matches Some(m) ==> {
                &&& m.start == start
                &&& start < m.end <= old(self).spec_base() + old(self).spec_window()
                &&& complete(old(self).at(), start as int, m.end - 1)
                &&& m.payload@ == join(old(self).at(), start as int, m.end as int)
                &&& forall|q: int| #[trigger] final(self).slot(q)
                    == if start <= q < m.end { SlotV::Finished } else { old(self).slot(q) }
            },
            keeps_finished(old(self).at(), final(self).at()),
    {
        hide(slots_ok);
        hide(complete);
        hide(run);
        if start < self.base || start - self.base >= self.slots.len() as u64 {
            proof { no_message(*self, start as int); }
            return None;
        }
        let i = (start - self.base) as usize;
        let far = match &self.slots[i] {
            Slot::Held { first: true, far, .. } => *far,
            _ => {
                proof { no_message(*self, start as int); }
                return None;
            }
        };
        proof { first_starts_run(self.slots@, self.base as int, self.boundary, i as int); }
        let z = (far - self.base) as usize;
        if !self.is_last(z) {
            proof {
                assert forall|y: int| !#[trigger] complete(self.at(), start as int, y) by {
                    if complete(self.at(), start as int, y) {
                        reveal(complete);
                        complete_is_run(*self, start as int, y, start as int, i as int, z as int);
                    }
                }
            }
            return None;
        }
        proof { run_completes(*self, i as int, z as int); }
        let ghost before = self.slots@;
        let ghost at = self.at();
        let room = if z > i { self.bytes(i + 1, z) } else { 0 };
        let mut message = self.finish(i);
        proof {
            reveal_with_fuel(join, 2);
            assert(message@ =~= join(at, start as int, start + 1));
        }
        if room > 0 {
            message.reserve(room);
        }
        let mut k = i + 1;
        while k <= z
            invariant
                i < k <= z + 1, z < before.len(), self.slots@.len() == before.len(), before.len() <= usize::MAX,
                forall|j: int| i <= j < k ==> #[trigger] self.slots@[j] is Finished,
                forall|j: int| 0 <= j < before.len() && !(i <= j < k) ==> #[trigger] self.slots@[j] == before[j],
                forall|j: int| i <= j <= z ==> #[trigger] held(before, j),
                self.window == old(self).window, self.base == old(self).base, self.boundary == old(self).boundary,
                before == old(self).slots@, at == old(self).at(), start == self.base + i,
                message@ == join(at, start as int, self.base + k),
            decreases z + 1 - k,
        {
            assert(held(before, k as int) && self.slots@[k as int] == before[k as int]);
            let part = self.finish(k);
            message.extend_from_slice(&part);
            proof {
                assert(at(self.base + k) == slot_view(before[k as int]));
                assert(message@ =~= join(at, start as int, self.base + k + 1));
            }
            k += 1;
        }
        proof { finish_keeps_order(before, self.slots@, self.base as int, self.boundary, i as int, z as int); }
        let ghost middle = *self;
        if i == 0 {
            self.advance(start);
        }
        proof {
            assert forall|q: int| #[trigger] self.slot(q)
                == if start <= q <= far { SlotV::Finished } else { old(self).slot(q) } by {
                assert(self.slot(q) == middle.slot(q));
            }
            assert(complete(old(self).at(), start as int, far as int));
        }
        Some(Message { start, end: far + 1, payload: message })
    }

    /// Gives up everything below `to`, and the rest of a message that this cuts in two.
    pub fn skip_to(&mut self, to: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).spec_window() == old(self).spec_window(),
            final(self).spec_base() >= old(self).spec_base(),
            final(self).spec_base() >= to,
            to <= old(self).spec_base() ==> *final(self) == *old(self),
            forall|q: int| q >= final(self).spec_base() ==> #[trigger] final(self).slot(q) == old(self).slot(q),
            // No message from `to` on is lost: only rests and finished slots are passed.
            forall|q: int| to <= q < final(self).spec_base() && old(self).spec_base() < to ==>
                passed(#[trigger] old(self).slot(q)),
            to > old(self).spec_base() ==>
                final(self).spec_boundary() == message_ends(old(self).slot(final(self).spec_base() - 1)),
            keeps_finished(old(self).at(), final(self).at()),
    {
        if to > self.base {
            self.advance(to);
        }
    }

    /// The message that `base` waits for: the number after it, and the time when its newest fragment came. `None` if
    /// nothing came from `base` on.
    ///
    /// The best-effort modes use it for reassembly_timeout: when the time is too long ago, `skip_to` the number. A
    /// fragment that came behind a gap counts too, because it tells how long the gap exists. This looks at each slot
    /// of the message, so call it when a timer ends and not for each packet.
    pub fn front(&self) -> (r: Option<(u64, u64)>)
        requires self.wf(),
        ensures
            r matches Some((end, _)) ==> end > self.spec_base(),
            r is None ==> forall|q: int| !(#[trigger] self.slot(q) is Held),
    {
        let n = self.slots.len();
        let mut newest = 0;
        let mut i = 0;
        while i < n
            invariant i <= n, n == self.slots@.len(), self.base + n <= u64::MAX,
            decreases n - i,
        {
            let (at, starts, ends) = match &self.slots[i] {
                Slot::Empty => (0, false, false),
                Slot::Finished { at } => (*at, i > 0, true),
                Slot::Held { first, last, at, .. } => (*at, *first && i > 0, *last),
            };
            if at > newest {
                newest = at;
            }
            if starts {
                return Some((self.base + i as u64, newest));
            }
            i += 1;
            if ends {
                return Some((self.base + i as u64, newest));
            }
        }
        if n == 0 { None } else { Some((self.base + n as u64, newest)) }
    }

    /// Moves `base` up to `to`, and on over what is finished or can never become complete.
    fn advance(&mut self, to: u64)
        requires old(self).wf_inside(),
        ensures
            final(self).wf(),
            final(self).window == old(self).window,
            final(self).base >= old(self).base,
            final(self).base >= to,
            forall|q: int| q >= final(self).base ==> #[trigger] final(self).slot(q) == old(self).slot(q),
            forall|q: int| to <= q < final(self).base && q >= old(self).base ==> passed(#[trigger] old(self).slot(q)),
            final(self).base > old(self).base ==>
                final(self).boundary == message_ends(old(self).slot(final(self).base - 1)),
            old(self).slots@.len() > 0 && !open(old(self).slots@[0]) ==> final(self).base > old(self).base,
            to <= old(self).base && old(self).slots@.len() > 0 && old(self).slots@[0] is Finished ==> {
                &&& final(self).boundary
                &&& forall|q: int| q < final(self).base ==> #[trigger] old(self).slot(q) is Finished
            },
    {
        hide(slots_ok);
        let ghost s = self.slots@;
        let ghost b = self.base as int;
        let ghost mut k: int = 0;
        if self.slots.len() > self.most {
            self.most = self.slots.len();
        }
        let ghost clean = to <= b && s.len() > 0 && s[0] is Finished;
        loop
            invariant
                0 <= k <= s.len(), s == old(self).slots@, b == old(self).base, b + s.len() <= u64::MAX,
                slots_ok(s, b, old(self).boundary),
                self.slots@ =~= s.subrange(k, s.len() as int),
                self.base == b + k, self.window == old(self).window,
                k == 0 ==> self.boundary == old(self).boundary,
                k > 0 ==> self.boundary == ends(s[k - 1]),
                forall|j: int| 0 <= j < k && b + j >= to ==> #[trigger] s[j] is Finished || s[j] is Held && !first(s, j),
                clean == (to <= b && s.len() > 0 && s[0] is Finished),
                clean ==> forall|j: int| 0 <= j < k ==> #[trigger] s[j] is Finished,
            ensures
                k == s.len() || !(s[k] is Finished) && !(s[k] is Held && !first(s, k)) && b + k >= to,
            decreases s.len() - k,
        {
            let n = self.slots.len();
            if n == 0 {
                break;
            }
            let stay = match &self.slots[0] {
                Slot::Empty => true,
                Slot::Finished { .. } => false,
                Slot::Held { first, .. } => *first,
            };
            if stay && self.base >= to {
                break;
            }
            proof {
                assert(self.slots@[0] == s[k]);
                if clean && k > 0 {
                    assert(neighbours_ok(s, k - 1)) by { reveal(slots_ok); }
                    assert(s[k - 1] is Finished);
                }
            }
            self.boundary = match self.slots.pop_front() {
                Some(Slot::Held { last, .. }) => last,
                Some(Slot::Finished { .. }) => true,
                _ => false,
            };
            self.base += 1;
            proof { k = k + 1; }
        }
        proof { drop_front(s, b, old(self).boundary, k, self.boundary); }
        if self.base < to {
            self.base = to;
            self.boundary = false;
            proof { reveal(slots_ok); }
        }
        let n = self.slots.len();
        if n == 0 && self.most > KEEP {
            self.slots = VecDeque::new();
            self.most = 0;
            proof { reveal(slots_ok); }
        }
    }

    /// Marks slot `i` as finished and returns what it held.
    fn finish(&mut self, i: usize) -> (r: Vec<u8>)
        requires held(old(self).slots@, i as int),
        ensures
            final(self).slots@.len() == old(self).slots@.len(),
            final(self).slots@[i as int] is Finished,
            forall|k: int| 0 <= k < old(self).slots@.len() && k != i ==>
                #[trigger] final(self).slots@[k] == old(self).slots@[k],
            r == old(self).slots@[i as int]->Held_payload,
            final(self).window == old(self).window,
            final(self).base == old(self).base,
            final(self).boundary == old(self).boundary,
    {
        let mut s = Slot::Empty;
        core::mem::swap(&mut self.slots[i], &mut s);
        match s {
            Slot::Held { at, payload, .. } => {
                self.slots[i] = Slot::Finished { at };
                payload
            }
            _ => Vec::new(),
        }
    }

    /// Bytes in the slots `i..=z`. Only a hint for the allocator, so it may wrap.
    fn bytes(&self, i: usize, z: usize) -> usize
        requires z < self.slots@.len() <= 0xFFFF, i <= z + 1,
    {
        let mut n = 0usize;
        let mut k = i;
        while k <= z
            invariant z < self.slots@.len() <= 0xFFFF, k <= z + 1,
            decreases z + 1 - k,
        {
            if let Slot::Held { payload, .. } = &self.slots[k] {
                n = n.wrapping_add(payload.len());
            }
            k += 1;
        }
        n
    }

    fn set_far(&mut self, i: usize, to: u64)
        requires held(old(self).slots@, i as int),
        ensures
            final(self).slots@.len() == old(self).slots@.len(),
            forall|k: int| 0 <= k < old(self).slots@.len() && k != i ==> final(self).slots@[k] == old(self).slots@[k],
            final(self).slots@[i as int] == (Slot::Held {
                first: first(old(self).slots@, i as int),
                last: last(old(self).slots@, i as int),
                far: to,
                at: old(self).slots@[i as int]->Held_at,
                payload: old(self).slots@[i as int]->Held_payload,
            }),
            final(self).window == old(self).window,
            final(self).base == old(self).base,
            final(self).boundary == old(self).boundary,
    {
        let mut s = Slot::Empty;
        core::mem::swap(&mut self.slots[i], &mut s);
        if let Slot::Held { first, last, at, payload, .. } = s {
            self.slots[i] = Slot::Held { first, last, far: to, at, payload };
        }
    }

    fn is_first(&self, i: usize) -> (r: bool)
        requires held(self.slots@, i as int),
        ensures r == first(self.slots@, i as int),
    {
        match &self.slots[i] { Slot::Held { first, .. } => *first, _ => false }
    }

    fn is_last(&self, i: usize) -> (r: bool)
        requires held(self.slots@, i as int),
        ensures r == last(self.slots@, i as int),
    {
        match &self.slots[i] { Slot::Held { last, .. } => *last, _ => false }
    }
}

/// A complete message is the same as a run with a first and a last fragment.
proof fn complete_is_run(w: Reassembly, x: int, y: int, q: int, a: int, z: int)
    requires
        w.wf(), complete(w.at(), x, y), x <= q <= y,
        run(w.slots@, w.base as int, a, z), a <= q - w.base <= z,
    ensures x == w.base + a, y == w.base + z, first(w.slots@, a), last(w.slots@, z),
{
    hide(slots_ok);
    let s = w.slots@;
    let b = w.base as int;
    assert forall|k: int| x <= b + k <= y implies
        #[trigger] held(s, k) && first(s, k) == (b + k == x) && last(s, k) == (b + k == y) by {
        assert(w.at()(b + k) is Held);
    }
    assert(held(s, x - b) && held(s, y - b));
    if x - b < a {
        assert(held(s, a) && held(s, a - 1));
        assert(joined(s, a));
    }
    if x - b > a { assert(joined(s, x - b)); }
    if y - b > z {
        assert(held(s, z + 1) && held(s, z));
        assert(joined(s, z + 1));
    }
    if y - b < z {
        assert(joined(s, y - b + 1));
        assert(neighbours_ok(s, y - b)) by { reveal(slots_ok); }
    }
}

/// The other direction.
proof fn run_completes(w: Reassembly, a: int, z: int)
    requires w.wf(), run(w.slots@, w.base as int, a, z),
    ensures
        held(w.slots@, a), held(w.slots@, z),
        forall|k: int| a <= k <= z ==> #[trigger] held(w.slots@, k),
        first(w.slots@, a) && last(w.slots@, z) ==> complete(w.at(), w.base + a, w.base + z),
{
    hide(slots_ok);
    let s = w.slots@;
    let b = w.base as int;
    if first(s, a) && last(s, z) {
        assert forall|q: int| b + a <= q <= b + z implies {
            &&& #[trigger] w.at()(q) is Held
            &&& w.at()(q)->Held_first == (q == b + a)
            &&& w.at()(q)->Held_last == (q == b + z)
        } by {
            let k = q - b;
            assert(held(s, k));
            if k > a { assert(joined(s, k)); }
            if k < z {
                assert(joined(s, k + 1));
                assert(neighbours_ok(s, k)) by { reveal(slots_ok); }
            }
        }
    }
}

/// Without a held first fragment at `x` no message starts there.
proof fn no_message(w: Reassembly, x: int)
    requires !(w.slot(x) is Held && w.slot(x)->Held_first),
    ensures forall|z: int| !#[trigger] complete(w.at(), x, z),
{
    assert forall|z: int| !#[trigger] complete(w.at(), x, z) by {
        if complete(w.at(), x, z) { assert(w.at()(x) is Held); }
    }
}

proof fn first_starts_run(s: Seq<Slot>, base: int, boundary: bool, i: int)
    requires slots_ok(s, base, boundary), held(s, i), first(s, i),
    ensures run(s, base, i, far(s, i) - base), i <= far(s, i) - base < s.len(), held(s, far(s, i) - base),
{
    assert(!joined(s, i));
}

proof fn placed_in_range(s: Seq<Slot>, base: int, boundary: bool, i: int, f: bool, l: bool, a: int, z: int)
    requires
        slots_ok(s, base, boundary), placed(s, base, boundary, i, f, l, a, z), 0 <= i,
        i < s.len() ==> s[i] is Empty,
    ensures
        0 <= a <= i <= z, z == i || z < s.len(),
        a < i ==> held(s, a), z > i ==> held(s, z),
{
    if a != i { assert(!joined(s, i)); assert(run(s, base, far(s, i - 1) - base, i - 1)); }
    if z != i { assert(!joined(s, i + 1)); assert(run(s, base, i + 1, far(s, i + 1) - base)); }
}

/// A run stays a run when its slots move to another place and its ends stay ends.
proof fn run_moves(s: Seq<Slot>, base: int, x: int, y: int, t: Seq<Slot>, n: int)
    requires
        run(s, base, x, y), n <= x, y - n < t.len(),
        forall|k: int| x <= k <= y ==> t[k - n] == #[trigger] s[k],
        !joined(t, x - n), !joined(t, y - n + 1),
    ensures run(t, base + n, x - n, y - n),
{
    assert forall|k: int| x - n <= k <= y - n implies held(t, k) by { assert(held(s, k + n) && t[k] == s[k + n]); }
    assert forall|k: int| x - n < k <= y - n implies #[trigger] joined(t, k) by {
        assert(joined(s, k + n));
        assert(held(t, k) && held(t, k - 1) && t[k] == s[k + n]);
    }
    assert(t[x - n] == s[x] && t[y - n] == s[y]);
}

/// Dropping whole runs from the front keeps the order of the rest.
proof fn drop_front(s: Seq<Slot>, base: int, boundary: bool, n: int, new_boundary: bool)
    requires
        slots_ok(s, base, boundary), 0 <= n <= s.len(),
        n < s.len() ==> !(s[n] is Held && !first(s, n)),
    ensures slots_ok(s.subrange(n, s.len() as int), base + n, new_boundary),
{
    hide(slots_ok);
    hide(run);
    let t = s.subrange(n, s.len() as int);
    assert forall|k: int| #[trigger] held(t, k) implies {
        &&& !joined(t, k) ==> run(t, base + n, k, far(t, k) - (base + n))
        &&& !joined(t, k + 1) ==> run(t, base + n, far(t, k) - (base + n), k)
        &&& t[k]->Held_payload@.len() == 0 ==> first(t, k) && last(t, k)
    } by { drop_front_run(s, base, boundary, n, k); }
    assert forall|k: int| 0 <= k < t.len() - 1 implies #[trigger] neighbours_ok(t, k) by {
        assert(neighbours_ok(s, k + n)) by { reveal(slots_ok); }
    }
    assert(new_boundary && held(t, 0) ==> first(t, 0));
    reveal(slots_ok);
}

proof fn drop_front_run(s: Seq<Slot>, base: int, boundary: bool, n: int, k: int)
    requires
        slots_ok(s, base, boundary), 0 <= n <= s.len(), !joined(s, n),
        held(s.subrange(n, s.len() as int), k),
    ensures ({
        let t = s.subrange(n, s.len() as int);
        &&& !joined(t, k) ==> run(t, base + n, k, far(t, k) - (base + n))
        &&& !joined(t, k + 1) ==> run(t, base + n, far(t, k) - (base + n), k)
        &&& t[k]->Held_payload@.len() == 0 ==> first(t, k) && last(t, k)
    }),
{
    hide(slots_ok);
    hide(run);
    let t = s.subrange(n, s.len() as int);
    let f = far(t, k) - base;
    assert forall|j: int| 0 <= j implies #[trigger] joined(t, j) == joined(s, j + n) by {}
    ends_of_run(s, base, boundary, k + n);
    if !joined(t, k) {
        run_ends(s, base, k + n, f);
        run_moves(s, base, k + n, f, t, n);
    }
    if !joined(t, k + 1) {
        run_ends(s, base, f, k + n);
        if f < n { assert(joined(s, n)) by { reveal(run); } }
        run_moves(s, base, f, k + n, t, n);
    }
}

proof fn run_ends(s: Seq<Slot>, base: int, x: int, y: int)
    requires run(s, base, x, y),
    ensures
        0 <= x <= y < s.len(), held(s, x), held(s, y), !joined(s, x), !joined(s, y + 1),
        far(s, x) == base + y, far(s, y) == base + x,
{
}

/// A run contains every joined slot that touches it.
proof fn run_has(s: Seq<Slot>, base: int, x: int, y: int, k: int)
    requires run(s, base, x, y), x <= k <= y,
    ensures held(s, k), k > x ==> joined(s, k), k < y ==> joined(s, k + 1),
{
    if k < y { let _ = joined(s, k + 1); }
}

proof fn ends_of_run(s: Seq<Slot>, base: int, boundary: bool, k: int)
    requires slots_ok(s, base, boundary), held(s, k),
    ensures
        !joined(s, k) ==> run(s, base, k, far(s, k) - base),
        !joined(s, k + 1) ==> run(s, base, far(s, k) - base, k),
        s[k]->Held_payload@.len() == 0 ==> first(s, k) && last(s, k),
{
}

/// Finishing a whole message keeps the order of the rest.
proof fn finish_keeps_order(s: Seq<Slot>, t: Seq<Slot>, base: int, boundary: bool, a: int, z: int)
    requires
        slots_ok(s, base, boundary), run(s, base, a, z), first(s, a), last(s, z), t.len() == s.len(),
        forall|k: int| a <= k <= z ==> #[trigger] t[k] is Finished,
        forall|k: int| 0 <= k < s.len() && !(a <= k <= z) ==> #[trigger] t[k] == s[k],
    ensures slots_ok(t, base, boundary),
{
    hide(slots_ok);
    hide(run);
    run_ends(s, base, a, z);
    assert forall|k: int| #[trigger] held(t, k) implies {
        &&& !joined(t, k) ==> run(t, base, k, far(t, k) - base)
        &&& !joined(t, k + 1) ==> run(t, base, far(t, k) - base, k)
        &&& t[k]->Held_payload@.len() == 0 ==> first(t, k) && last(t, k)
    } by { finish_keeps_run(s, t, base, boundary, a, z, k); }
    assert forall|k: int| 0 <= k < t.len() - 1 implies #[trigger] neighbours_ok(t, k) by {
        assert(neighbours_ok(s, k)) by { reveal(slots_ok); }
    }
    assert(boundary && held(t, 0) ==> first(t, 0)) by { reveal(slots_ok); assert(held(t, 0) ==> held(s, 0)); }
    reveal(slots_ok);
}

proof fn finish_keeps_run(s: Seq<Slot>, t: Seq<Slot>, base: int, boundary: bool, a: int, z: int, k: int)
    requires
        slots_ok(s, base, boundary), run(s, base, a, z), t.len() == s.len(),
        forall|k: int| a <= k <= z ==> #[trigger] t[k] is Finished,
        forall|k: int| 0 <= k < s.len() && !(a <= k <= z) ==> #[trigger] t[k] == s[k],
        held(t, k),
    ensures
        !joined(t, k) ==> run(t, base, k, far(t, k) - base),
        !joined(t, k + 1) ==> run(t, base, far(t, k) - base, k),
        t[k]->Held_payload@.len() == 0 ==> first(t, k) && last(t, k),
{
    hide(slots_ok);
    hide(run);
    let f = far(t, k) - base;
    run_ends(s, base, a, z);
    assert(k < a || k > z);
    assert forall|j: int| !(a <= j <= z) implies #[trigger] joined(t, j) == joined(s, j) by {}
    ends_of_run(s, base, boundary, k);
    if !joined(t, k) {
        run_ends(s, base, k, f);
        if k < a && a <= f { run_has(s, base, k, f, a); }
        run_moves(s, base, k, f, t, 0);
    }
    if !joined(t, k + 1) {
        run_ends(s, base, f, k);
        if f <= z && z < k { run_has(s, base, f, k, z); }
        run_moves(s, base, f, k, t, 0);
    }
}

/// Fragments of two messages are never joined (P4): if everything held is what the sender sent, then a complete range
/// is exactly one sent message.
#[doc(hidden)]
pub proof fn complete_is_one_message(
    at: spec_fn(int) -> SlotV, sent: spec_fn(int) -> SlotV, a: int, z: int, x: int, y: int)
    requires
        complete(at, a, z), complete(sent, x, y), x <= a <= y,
        forall|q: int| #[trigger] at(q) is Held ==> at(q) == sent(q),
    ensures a == x, z == y, join(at, a, z + 1) == join(sent, x, y + 1),
{
    assert(at(a) is Held);
    assert(sent(a) is Held);
    if z < y { assert(at(z) is Held && sent(z) is Held); }
    if z > y { assert(at(y) is Held && sent(y) is Held); }
    join_same(at, sent, a, z + 1);
}

/// The fragments that [`crate::fragment::Fragmentation`] cuts, joined again, are the message (P4, P8).
#[doc(hidden)]
pub proof fn fragments_join_to_message(sent: spec_fn(int) -> SlotV, start: int, message: Seq<u8>, payload: int)
    requires
        payload > 0,
        forall|i: int| 0 <= i < count_spec(message.len() as int, payload) ==>
            (#[trigger] sent(start + i))->Held_payload == cut(message, payload, i),
    ensures join(sent, start, start + count_spec(message.len() as int, payload)) == message,
{
    let count = count_spec(message.len() as int, payload);
    let len = message.len() as int;
    if len > 0 {
        let c = (len - 1) / payload;
        assert(0 <= c && c * payload <= len - 1) by (nonlinear_arith) requires payload > 0, len > 0, c == (len - 1) / payload;
    }
    join_of_first(sent, start, message, payload, count - 1);
    assert(sent(start + (count - 1))->Held_payload == cut(message, payload, count - 1));
    assert(join(sent, start, start + count) =~= message);
}

/// Bytes of fragment `i`, as `Fragmentation::get` gives them.
#[doc(hidden)]
pub open spec fn cut(message: Seq<u8>, payload: int, i: int) -> Seq<u8> {
    let count = count_spec(message.len() as int, payload);
    message.subrange(i * payload, if i + 1 == count { message.len() as int } else { (i + 1) * payload })
}

proof fn join_of_first(sent: spec_fn(int) -> SlotV, start: int, message: Seq<u8>, payload: int, n: int)
    requires
        payload > 0, 0 <= n < count_spec(message.len() as int, payload), n * payload <= message.len(),
        forall|i: int| 0 <= i < count_spec(message.len() as int, payload) ==>
            (#[trigger] sent(start + i))->Held_payload == cut(message, payload, i),
    ensures join(sent, start, start + n) == message.subrange(0, n * payload),
    decreases n,
{
    if n == 0 {
        assert(n * payload == 0) by (nonlinear_arith) requires n == 0;
        assert(message.subrange(0, 0) =~= Seq::<u8>::empty());
    } else {
        let m = n - 1;
        assert(n * payload == m * payload + payload && m * payload >= 0) by (nonlinear_arith)
            requires n == m + 1, m >= 0, payload > 0;
        join_of_first(sent, start, message, payload, m);
        assert(sent(start + m)->Held_payload == cut(message, payload, m));
        assert(join(sent, start, start + n) =~= message.subrange(0, n * payload));
    }
}

#[doc(hidden)]
pub proof fn join_same(at: spec_fn(int) -> SlotV, sent: spec_fn(int) -> SlotV, a: int, to: int)
    requires forall|q: int| a <= q < to ==> #[trigger] at(q) == sent(q),
    ensures join(at, a, to) == join(sent, a, to),
    decreases to - a,
{
    if a < to {
        assert(at(to - 1) == sent(to - 1));
        join_same(at, sent, a, to - 1);
    }
}

/// Putting a fragment between two runs makes one run and leaves all others as they were.
proof fn insert_keeps_order(old_s: Seq<Slot>, s: Seq<Slot>, base: int, boundary: bool, i: int, a: int, z: int)
    requires
        slots_ok(old_s, base, boundary),
        old_s.len() <= s.len(), 0 <= a <= i <= z < s.len(),
        s.len() == old_s.len() || s.len() == i + 1,
        i < old_s.len() ==> old_s[i] is Empty,
        held(s, i),
        s[i]->Held_payload@.len() == 0 ==> first(s, i) && last(s, i),
        i == 0 && boundary ==> first(s, i),
        i > 0 && held(old_s, i - 1) ==> last(old_s, i - 1) == first(s, i),
        i > 0 && i - 1 < old_s.len() && old_s[i - 1] is Finished ==> first(s, i),
        held(old_s, i + 1) ==> first(old_s, i + 1) == last(s, i),
        i + 1 < old_s.len() && old_s[i + 1] is Finished ==> last(s, i),
        if held(old_s, i - 1) && !first(s, i) { a == far(old_s, i - 1) - base } else { a == i },
        if held(old_s, i + 1) && !last(s, i) { z == far(old_s, i + 1) - base } else { z == i },
        forall|k: int| 0 <= k < s.len() && k != i ==> (#[trigger] slot_view(s[k])) == if k < old_s.len() { slot_view(old_s[k]) } else { SlotV::Empty },
        forall|k: int| 0 <= k < old_s.len() && k != i && k != a && k != z ==> #[trigger] s[k] == old_s[k],
        far(s, a) == base + z, far(s, z) == base + a,
    ensures
        slots_ok(s, base, boundary), run(s, base, a, z),
{
    hide(slots_ok);
    hide(run);
    insert_joins(old_s, s, base, boundary, i, a, z);
    run_ends(s, base, a, z);
    assert forall|k: int| #[trigger] held(s, k) implies {
        &&& !joined(s, k) ==> run(s, base, k, far(s, k) - base)
        &&& !joined(s, k + 1) ==> run(s, base, far(s, k) - base, k)
        &&& s[k]->Held_payload@.len() == 0 ==> first(s, k) && last(s, k)
    } by {
        let _ = slot_view(s[k]);
        if a <= k <= z {
            run_has(s, base, a, z, k);
            if k != i { ends_of_run(old_s, base, boundary, k); }
        } else {
            insert_keeps_run(old_s, s, base, boundary, i, a, z, k);
        }
    }
    insert_neighbours(old_s, s, base, boundary, i, a, z);
    reveal(slots_ok);
}

/// The rules between neighbours and at `base` still hold after an insert.
proof fn insert_neighbours(old_s: Seq<Slot>, s: Seq<Slot>, base: int, boundary: bool, i: int, a: int, z: int)
    requires
        slots_ok(old_s, base, boundary),
        old_s.len() <= s.len(), 0 <= a <= i <= z < s.len(),
        s.len() == old_s.len() || s.len() == i + 1,
        i < old_s.len() ==> old_s[i] is Empty,
        held(s, i),
        s[i]->Held_payload@.len() == 0 ==> first(s, i) && last(s, i),
        i == 0 && boundary ==> first(s, i),
        i > 0 && held(old_s, i - 1) ==> last(old_s, i - 1) == first(s, i),
        i > 0 && i - 1 < old_s.len() && old_s[i - 1] is Finished ==> first(s, i),
        held(old_s, i + 1) ==> first(old_s, i + 1) == last(s, i),
        i + 1 < old_s.len() && old_s[i + 1] is Finished ==> last(s, i),
        if held(old_s, i - 1) && !first(s, i) { a == far(old_s, i - 1) - base } else { a == i },
        if held(old_s, i + 1) && !last(s, i) { z == far(old_s, i + 1) - base } else { z == i },
        forall|k: int| 0 <= k < s.len() && k != i ==> (#[trigger] slot_view(s[k])) == if k < old_s.len() { slot_view(old_s[k]) } else { SlotV::Empty },
        forall|k: int| 0 <= k < old_s.len() && k != i && k != a && k != z ==> #[trigger] s[k] == old_s[k],
        far(s, a) == base + z, far(s, z) == base + a,
    ensures
        forall|k: int| 0 <= k < s.len() - 1 ==> #[trigger] neighbours_ok(s, k),
        boundary && held(s, 0) ==> first(s, 0),
{
    hide(slots_ok);
    hide(run);
    assert forall|k: int| 0 <= k < s.len() - 1 implies #[trigger] neighbours_ok(s, k) by {
        let _ = slot_view(s[k]);
        let _ = slot_view(s[k + 1]);
        if k != i && k + 1 != i && k + 1 < old_s.len() { assert(neighbours_ok(old_s, k)) by { reveal(slots_ok); } }
    }
    assert(boundary && held(s, 0) ==> first(s, 0)) by {
        reveal(slots_ok);
        let _ = slot_view(s[0]);
        if i != 0 && held(s, 0) { assert(held(old_s, 0)); }
    }
}

/// Everything known about the slots before and after an insert.
spec fn inserted(old_s: Seq<Slot>, s: Seq<Slot>, base: int, i: int, a: int, z: int) -> bool {
    &&& old_s.len() <= s.len() && 0 <= a <= i <= z < s.len()
    &&& s.len() == old_s.len() || s.len() == i + 1
    &&& i < old_s.len() ==> old_s[i] is Empty
    &&& held(s, i)
    &&& i > 0 && held(old_s, i - 1) ==> last(old_s, i - 1) == first(s, i)
    &&& held(old_s, i + 1) ==> first(old_s, i + 1) == last(s, i)
    &&& if held(old_s, i - 1) && !first(s, i) { a == far(old_s, i - 1) - base } else { a == i }
    &&& if held(old_s, i + 1) && !last(s, i) { z == far(old_s, i + 1) - base } else { z == i }
    &&& forall|k: int| 0 <= k < s.len() && k != i ==>
        (#[trigger] slot_view(s[k])) == if k < old_s.len() { slot_view(old_s[k]) } else { SlotV::Empty }
    &&& forall|k: int| 0 <= k < old_s.len() && k != i && k != a && k != z ==> #[trigger] s[k] == old_s[k]
    &&& far(s, a) == base + z && far(s, z) == base + a
}

/// Which slots are held and joined changes only next to `i`.
proof fn insert_changes(old_s: Seq<Slot>, s: Seq<Slot>, base: int, i: int, a: int, z: int)
    requires inserted(old_s, s, base, i, a, z),
    ensures
        !held(old_s, i),
        forall|k: int| k != i ==> #[trigger] held(s, k) == held(old_s, k),
        forall|k: int| k != i && k != i + 1 ==> #[trigger] joined(s, k) == joined(old_s, k),
        held(old_s, i + 1) ==> first(s, i + 1) == first(old_s, i + 1),
{
    assert forall|k: int| k != i implies #[trigger] held(s, k) == held(old_s, k) by {
        if 0 <= k < s.len() { let _ = slot_view(s[k]); }
    }
    assert forall|k: int| k != i && #[trigger] held(s, k) implies first(s, k) == first(old_s, k) by {
        let _ = slot_view(s[k]);
    }
    assert forall|k: int| k != i && k != i + 1 implies #[trigger] joined(s, k) == joined(old_s, k) by {
        assert(held(s, k) == held(old_s, k) && held(s, k - 1) == held(old_s, k - 1));
    }
    assert(held(s, i + 1) == held(old_s, i + 1));
}

/// The slots around `i` are one run now.
proof fn insert_joins(old_s: Seq<Slot>, s: Seq<Slot>, base: int, boundary: bool, i: int, a: int, z: int)
    requires slots_ok(old_s, base, boundary), inserted(old_s, s, base, i, a, z),
    ensures run(s, base, a, z),
{
    hide(slots_ok);
    hide(inserted);
    assert(0 <= a <= i <= z < s.len() && held(s, i) && far(s, a) == base + z && far(s, z) == base + a) by {
        reveal(inserted);
    }
    insert_changes(old_s, s, base, i, a, z);
    assert(!joined(old_s, i) && !joined(old_s, i + 1));
    if held(old_s, i - 1) && !first(s, i) {
        assert(held(old_s, i - 1) && !first(s, i) && a == far(old_s, i - 1) - base) by { reveal(inserted); }
        ends_of_run(old_s, base, boundary, i - 1);
    } else {
        assert(a == i) by { reveal(inserted); }
    }
    if held(old_s, i + 1) && !last(s, i) {
        assert(held(old_s, i + 1) && !last(s, i) && !first(old_s, i + 1) && z == far(old_s, i + 1) - base) by {
            reveal(inserted);
        }
        ends_of_run(old_s, base, boundary, i + 1);
    } else {
        assert(z == i && (held(old_s, i + 1) ==> first(old_s, i + 1))) by { reveal(inserted); }
    }
    assert forall|k: int| a <= k <= z implies held(s, k) by { if k != i { assert(held(old_s, k)); } }
    assert forall|k: int| a < k <= z implies #[trigger] joined(s, k) by {
        assert(held(s, k) && held(s, k - 1));
        if k != i && k != i + 1 { assert(joined(old_s, k)); }
    }
    assert(held(s, i - 1) == held(old_s, i - 1));
}

/// A run that does not touch `a..=z` is the same as before.
proof fn insert_keeps_run(
    old_s: Seq<Slot>, s: Seq<Slot>, base: int, boundary: bool, i: int, a: int, z: int, k: int)
    requires
        slots_ok(old_s, base, boundary), inserted(old_s, s, base, i, a, z), run(s, base, a, z),
        held(s, k), !(a <= k <= z),
    ensures
        !joined(s, k) ==> run(s, base, k, far(s, k) - base),
        !joined(s, k + 1) ==> run(s, base, far(s, k) - base, k),
        s[k]->Held_payload@.len() == 0 ==> first(s, k) && last(s, k),
{
    hide(slots_ok);
    hide(run);
    hide(inserted);
    let f = far(s, k) - base;
    insert_changes(old_s, s, base, i, a, z);
    run_ends(s, base, a, z);
    assert(a <= i <= z && old_s.len() <= s.len()) by { reveal(inserted); }
    assert(held(old_s, k));
    assert forall|j: int| #[trigger] held(old_s, j) && !(a <= j <= z) implies s[j] == old_s[j] by { reveal(inserted); }
    ends_of_run(old_s, base, boundary, k);
    if !joined(s, k) {
        if k == i + 1 { assert(!joined(old_s, k)); }
        run_ends(old_s, base, k, f);
        if k < a && a <= f {
            run_has(old_s, base, k, f, a);
            if a == i { assert(false); }
            assert(joined(s, a));
        }
        assert forall|j: int| k <= j <= f implies s[j] == #[trigger] old_s[j] by { run_has(old_s, base, k, f, j); }
        if f + 1 == i { assert(a == i); }
        run_moves(old_s, base, k, f, s, 0);
    }
    if !joined(s, k + 1) {
        if k + 1 == i { assert(!joined(old_s, i)); }
        run_ends(old_s, base, f, k);
        if f <= z && z < k {
            run_has(old_s, base, f, k, z);
            if z == i { assert(false); }
            assert(joined(s, z + 1));
        }
        assert forall|j: int| f <= j <= k implies s[j] == #[trigger] old_s[j] by { run_has(old_s, base, f, k, j); }
        if f == i + 1 { assert(z == i); }
        run_moves(old_s, base, f, k, s, 0);
    }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_given_back_after_a_burst() {
        let mut w = Reassembly::new(4096).unwrap();
        w.insert(0, 1000, true, true, b"x");
        assert!(w.slots.capacity() > 1000);
        w.skip_to(1001);
        assert_eq!(w.slots.capacity(), 0);
        w.insert(0, 1001, true, true, b"x");
        w.take(1001);
        assert!(w.slots.capacity() > 0, "the normal case keeps its memory");
    }
}
