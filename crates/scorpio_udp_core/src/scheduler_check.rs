//! Proof only: a caller that knows nothing but the contracts of [`crate::scheduler`] gets P22 from them.

use crate::scheduler::*;
use vstd::prelude::*;

verus! {

/// Any value. Nothing is known about it.
#[verifier::external_body]
fn anything<T: Default>() -> T {
    T::default()
}

/// Bytes that may still be sent before the stream has its turn, when no fragment is larger than `cap`.
spec fn left(w: Waited, level: int, cap: int) -> int {
    (w.ahead * (level_wait(level) + 1) + level_wait(level)) * cap - w.bytes
}

proof fn something_is_left(s: Scheduler, key: u16, level: int, cap: int)
    requires s.wf(), 0 <= level < 3, s.is_ready(key as int, level), s.spec_largest() <= cap,
    ensures left(s.waited(key as int), level, cap) >= 0,
{
    s.ready_is_queued(key, level);
    let i = choose|i: int| 0 <= i < s.queue(level).len() && s.queue(level)[i] == key;
    s.no_stream_starves(level, i);
    s.no_level_starves(level);
    let (w, t, f) = (s.waited(key as int), level_wait(level), s.spec_largest());
    let (n, most) = ((w.ahead - i) * (t + 1) + t, w.ahead * (t + 1) + t);
    assert(0 <= n <= most) by (nonlinear_arith)
        requires n == (w.ahead - i) * (t + 1) + t, most == w.ahead * (t + 1) + t, 0 <= i <= w.ahead, 0 <= t;
    assert(n * f <= most * cap) by (nonlinear_arith) requires 0 <= n <= most, 0 <= f <= cap;
}

/// If the window has room for five packets and something is ready, then something is picked.
proof fn some_level_goes(s: Scheduler, level: int)
    requires 0 <= level < 3, s.queue(level).len() > 0,
    ensures exists|l: int| #[trigger] s.picks(l, 5),
{
    let l = if s.is_due(1) { 1int } else if s.is_due(2) { 2 } else if s.queue(0).len() > 0 { 0 }
        else if s.queue(1).len() > 0 { 1 } else { 2 };
    assert(s.picks(l, 5));
}

/// One call of the caller: another stream does anything it wants, but offers no fragment above `cap`, or the stream
/// itself replaces its offer by a resend, or the caller only wants to move the deadline.
fn others_act(s: &mut Scheduler, key: u16, cap: u16, Ghost(level): Ghost<int>)
    requires old(s).wf(), 0 <= level < 3, old(s).is_ready(key as int, level), old(s).spec_largest() <= cap,
    ensures
        final(s).wf(), final(s).is_ready(key as int, level), final(s).spec_largest() <= cap,
        final(s).waited(key as int) == old(s).waited(key as int),
{
    let (other, new_level, action): (u16, Level, u8) = (anything(), anything(), anything());
    let (bytes, message): (u16, usize) = (anything(), anything());
    if bytes > cap || cap == 0 {
        return;
    }
    if other == key {
        s.offer(key, Some(Offer::Continue { bytes }));
        assert(s.is_ready(key as int, level));
        return;
    }
    match action {
        0 => { s.add(other, new_level, None); }
        1 => { s.add(other, new_level, core::num::NonZeroU64::new(anything())); }
        2 => { s.remove(other); }
        3 => { s.set_level(other, new_level); }
        4 => {
            let now: u64 = anything();
            let rate = core::num::NonZeroU64::new(anything());
            let known = s.set_rate(now, other, rate);
            proof {
                if known {
                    let mid = choose|mid: Scheduler| mid.wf() && #[trigger] mid.advanced(*old(s), now as int)
                        && s.rate_changed(mid, other, spec_rate(rate));
                    assert(mid.stream(key as int) is Some);
                    assert(mid.waited(key as int) == old(s).waited(key as int));
                    assert(s.waited(key as int) == mid.waited(key as int));
                }
            }
        }
        7 => {
            let now: u64 = anything();
            let r = s.next(now, 0, anything());
            proof {
                let mid = choose|mid: Scheduler| mid.wf() && #[trigger] mid.advanced(*old(s), now as int)
                    && exists|room: int| #[trigger] s.picked(mid, 0, room, r);
                assert(mid.stream(key as int) is Some);
                assert(mid.waited(key as int) == old(s).waited(key as int));
            }
        }
        5 => { s.offer(other, None); }
        6 => { s.offer(other, Some(Offer::Continue { bytes })); }
        _ => { s.offer(other, Some(Offer::Start { bytes, message })); }
    }
    assert(s.stream(key as int) == old(s).stream(key as int));
}

/// P22: a ready stream gets its turn, no matter what all other streams do between the picks and how the
/// time goes on. The loop ends, it
/// ends only when the stream was picked, and until then no more bytes were sent than `left` allows.
fn turn_comes(s: &mut Scheduler, key: u16, cap: u16, Ghost(level): Ghost<int>) -> (sent: Ghost<int>)
    requires old(s).wf(), 0 <= level < 3, old(s).is_ready(key as int, level), old(s).spec_largest() <= cap,
    ensures
        final(s).wf(), !final(s).is_ready(key as int, level),
        sent@ <= left(old(s).waited(key as int), level, cap as int),
{
    let ghost start = s.waited(key as int);
    let ghost mut sent: int = 0;
    proof { something_is_left(*s, key, level, cap as int); }
    loop
        invariant_except_break
            s.wf(), 0 <= level < 3, s.is_ready(key as int, level), s.spec_largest() <= cap,
            s.waited(key as int) == (Waited { bytes: start.bytes + sent, ..start }),
            left(s.waited(key as int), level, cap as int) >= 0,
        ensures s.wf(), !s.is_ready(key as int, level), sent <= left(start, level, cap as int),
        decreases left(s.waited(key as int), level, cap as int),
    {
        let mut calls: u64 = anything();
        while calls > 0
            invariant
                s.wf(), 0 <= level < 3, s.is_ready(key as int, level), s.spec_largest() <= cap,
                s.waited(key as int) == (Waited { bytes: start.bytes + sent, ..start }),
            decreases calls,
        {
            others_act(s, key, cap, Ghost(level));
            calls -= 1;
        }
        let now: u64 = anything();
        let ghost before = *s;
        let r = s.next(now, 5, 0xFFFF);
        proof {
            let mid = choose|mid: Scheduler| mid.wf() && #[trigger] mid.advanced(before, now as int)
                && s.picked(mid, 5, 0xFFFF, r);
            mid.ready_is_queued(key, level);
            assert(mid.stream(key as int) is Some && mid.waited(key as int) == before.waited(key as int));
            assert(mid.queue(level).len() > 0);
            some_level_goes(mid, level);
            if let Next::Send(k) = r {
                let l = choose|l: int| #[trigger] mid.picks(l, 5) && k == mid.queue(l)[0] && s.sent(mid, l);
                if k == key {
                    assert(s.stream(key as int)->0.offer is None);
                } else {
                    assert(s.stream(key as int) == mid.stream(key as int));
                    assert(s.waited(key as int).bytes == mid.waited(key as int).bytes + mid.front_size(l));
                    sent = sent + mid.front_size(l);
                    something_is_left(*s, key, level, cap as int);
                }
            }
        }
        if let Next::Send(k) = r {
            if k == key {
                break;
            }
        }
    }
    Ghost(sent)
}

} // verus!
