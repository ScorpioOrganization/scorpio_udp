//! Proof only: a caller that knows nothing but the contracts of [`crate::reassembly`] gets P4 and P5 from them.

use crate::reassembly::*;
use alloc::vec::Vec;
use vstd::prelude::*;

verus! {

/// Everything held is what the peer sent under this number. `sent` is all it ever sends.
spec fn from_sent(w: Reassembly, sent: spec_fn(int) -> SlotV) -> bool {
    w.wf() && forall|q: int| #[trigger] w.slot(q) is Held ==> w.slot(q) == sent(q)
}

fn insert(w: &mut Reassembly, now: u64, seq: u64, first: bool, last: bool, payload: &[u8],
    Ghost(sent): Ghost<spec_fn(int) -> SlotV>)
    requires
        from_sent(*old(w), sent), sent(seq as int) == (SlotV::Held { first, last, payload: payload@ }),
    ensures from_sent(*final(w), sent), keeps_finished(old(w).at(), final(w).at()),
{
    let ghost before = *w;
    let _ = w.insert(now, seq, first, last, payload);
    proof {
        assert forall|q: int| #[trigger] w.slot(q) is Held implies w.slot(q) == sent(q) by {
            w.held_is_in_window(q);
            if q != seq { assert(w.slot(q) == before.slot(q)); }
        }
    }
}

fn skip_to(w: &mut Reassembly, to: u64, Ghost(sent): Ghost<spec_fn(int) -> SlotV>)
    requires from_sent(*old(w), sent),
    ensures from_sent(*final(w), sent), keeps_finished(old(w).at(), final(w).at()),
{
    let ghost before = *w;
    w.skip_to(to);
    proof {
        assert forall|q: int| #[trigger] w.slot(q) is Held implies w.slot(q) == sent(q) by {
            w.held_is_in_window(q);
            assert(w.slot(q) == before.slot(q));
        }
    }
}

/// `x..=y` is the sent message that number `start` belongs to. What comes out is this message and nothing else (P4).
/// It was not finished before and is finished now, and nothing makes it unfinished again, so it comes once (P5).
fn take(w: &mut Reassembly, start: u64, Ghost(sent): Ghost<spec_fn(int) -> SlotV>, Ghost(x): Ghost<int>,
    Ghost(y): Ghost<int>) -> (r: Option<Vec<u8>>)
    requires from_sent(*old(w), sent), complete(sent, x, y), x <= start <= y,
    ensures
        from_sent(*final(w), sent), keeps_finished(old(w).at(), final(w).at()),
        r matches Some(m) ==> start == x && m@ == join(sent, x, y + 1)
            && !(old(w).slot(x) is Finished) && final(w).slot(x) is Finished,
{
    let ghost before = *w;
    let r = w.take(start);
    proof {
        if r is Some {
            let m = r->0;
            let z = choose|z: int| {
                &&& #[trigger] complete(before.at(), start as int, z)
                &&& m@ == join(before.at(), start as int, z + 1)
                &&& forall|q: int| #[trigger] w.slot(q)
                    == if start <= q <= z { SlotV::Finished } else { before.slot(q) }
            };
            assert forall|q: int| #[trigger] before.at()(q) is Held implies before.at()(q) == sent(q) by {
                assert(before.at()(q) == before.slot(q));
            }
            complete_is_one_message(before.at(), sent, start as int, z, x, y);
            assert(before.at()(x) is Held);
            assert forall|q: int| #[trigger] w.slot(q) is Held implies w.slot(q) == sent(q) by {
                assert(before.slot(q) is Held);
            }
        }
    }
    r
}

/// A caller that takes what is complete at `base` makes progress.
fn take_moves_base(w: &mut Reassembly)
    requires old(w).wf(),
{
    let base = w.base();
    if w.take(base).is_some() {
        proof { w.base_is_open(); }
        let after = w.base();
        assert(after > base);
    }
}

} // verus!
