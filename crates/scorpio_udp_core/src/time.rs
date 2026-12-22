//! Points in time and deadlines.
//!
//! Time is a number of microseconds from any fixed start. The caller passes a clock that never goes back (A3).

use vstd::prelude::*;

verus! {

/// One millisecond.
pub const MS: u64 = 1000;

/// One second.
pub const SECOND: u64 = 1_000_000;

/// `now` plus `wait`, or the end of time. A deadline after `now` needs a `now` before it, 584,000 years.
pub open spec fn after_spec(now: u64, wait: u64) -> u64 {
    if now + wait > u64::MAX { u64::MAX } else { (now + wait) as u64 }
}

/// `now` plus `wait`, or the end of time if that is too large.
pub fn after(now: u64, wait: u64) -> (r: u64)
    ensures r == after_spec(now, wait),
{
    now.saturating_add(wait)
}

/// Nothing is due at `now`.
pub open spec fn later(deadline: Option<u64>, now: u64) -> bool {
    deadline matches Some(d) ==> d > now
}

#[doc(hidden)]
pub open spec fn earlier_spec(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => if x <= y { a } else { b },
        (Some(_), None) => a,
        _ => b,
    }
}

/// The earlier of two deadlines.
pub fn earlier(a: Option<u64>, b: Option<u64>) -> (r: Option<u64>)
    ensures
        r == earlier_spec(a, b),
        r is None <==> a is None && b is None,
        r is Some ==> r == a || r == b,
        a matches Some(x) ==> r->0 <= x,
        b matches Some(x) ==> r->0 <= x,
{
    match (a, b) {
        (Some(x), Some(y)) => if x <= y { a } else { b },
        (Some(_), None) => a,
        _ => b,
    }
}

/// Lets something happen at most once per [`Cooldown::WAIT`]: the answers GONE and CLOSE (spec sections 5.3 and 5.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cooldown {
    last: Option<u64>,
}

impl Cooldown {
    /// 50 ms.
    pub const WAIT: u64 = 50 * MS;

    /// When it happened last.
    pub closed spec fn spec_last(self) -> Option<u64> { self.last }

    /// Nothing happened yet.
    pub fn new() -> (r: Self)
        ensures r.spec_last() is None,
    {
        Cooldown { last: None }
    }

    /// Whether it may happen now. If so, it counts as done.
    pub fn allow(&mut self, now: u64) -> (r: bool)
        ensures
            r <==> (old(self).spec_last() matches Some(t) ==> now >= t + Self::WAIT),
            final(self).spec_last() == if r { Some(now) } else { old(self).spec_last() },
    {
        let r = match self.last {
            None => true,
            Some(t) => now >= t && now - t >= Self::WAIT,
        };
        if r {
            self.last = Some(now);
        }
        r
    }
}

} // verus!
