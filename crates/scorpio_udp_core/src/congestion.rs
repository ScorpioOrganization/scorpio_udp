//! How fast a connection may send: congestion window, pacing and max_rate (spec section 8).

use vstd::prelude::*;

verus! {

/// The window never gets smaller, so that random loss on a radio cannot stop the link. SPEC-GUESS section 8.
pub const MIN_WINDOW: usize = 32;

const MAX_WINDOW: usize = crate::history::MAX_AHEAD;

/// Packets that pacing lets go at once. SPEC-GUESS section 8.
const BURST: u64 = 16;

/// The congestion window in packets, like NewReno in RFC 9002.
#[derive(Clone, Debug)]
pub struct Window {
    size: usize,
    /// Below, the window grows with each acknowledged packet. Above, by one packet each round trip.
    threshold: usize,
    /// Acknowledged packets since it last grew by one.
    grown: usize,
    /// When it was last made smaller. Packets sent until then do not count again.
    reduced_at: Option<u64>,
}

impl Window {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        MIN_WINDOW <= self.size <= MAX_WINDOW && self.grown <= MAX_WINDOW
    }

    #[doc(hidden)]
    pub closed spec fn spec_size(self) -> int { self.size as int }

    /// The smallest window.
    pub fn new() -> (r: Self)
        ensures r.wf(),
    {
        Window { size: MIN_WINDOW, threshold: usize::MAX, grown: 0, reduced_at: None }
    }

    /// Packets that may be on their way together.
    pub fn size(&self) -> (r: usize)
        requires self.wf(),
        ensures r == self.spec_size(), r >= MIN_WINDOW,
    {
        self.size
    }

    /// How many more packets may be sent.
    pub fn free(&self, in_flight: usize) -> (r: usize)
        requires self.wf(),
        ensures r > 0 ==> in_flight + r == self.spec_size(), r == 0 ==> in_flight >= self.spec_size(),
    {
        self.size.saturating_sub(in_flight)
    }

    /// A packet that was sent at `sent_at` arrived. `in_flight` counts the packets before this acknowledgement: a
    /// window that is not used does not grow.
    pub fn acknowledged(&mut self, sent_at: u64, in_flight: usize)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).spec_size() >= old(self).spec_size(),
    {
        if self.was_reduced_after(sent_at) || in_flight < self.size / 2 || self.size >= MAX_WINDOW {
            return;
        }
        if self.size < self.threshold {
            self.size += 1;
            return;
        }
        self.grown += 1;
        if self.grown >= self.size {
            self.grown = 0;
            self.size += 1;
        }
    }

    /// A packet that was sent at `sent_at` is lost. All losses of one round trip count once.
    pub fn lost(&mut self, now: u64, sent_at: u64)
        requires old(self).wf(),
        ensures final(self).wf(), final(self).spec_size() <= old(self).spec_size(),
    {
        if self.was_reduced_after(sent_at) {
            return;
        }
        self.size = if self.size / 2 > MIN_WINDOW { self.size / 2 } else { MIN_WINDOW };
        self.threshold = self.size;
        self.grown = 0;
        self.reduced_at = Some(now);
    }

    fn was_reduced_after(&self, sent_at: u64) -> bool {
        match self.reduced_at { None => false, Some(t) => sent_at <= t }
    }

    /// The time between two packets in nanoseconds when 1.25 windows are spread over a round trip of `smoothed`.
    pub fn gap(&self, smoothed: u64) -> (r: u64)
        requires self.wf(),
    {
        smoothed.saturating_mul(800) / self.size as u64
    }
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

/// Spreads packets over time. Each one costs time, and what is sent may be only a little ahead of the clock.
#[derive(Clone, Debug, Default)]
pub struct Pace {
    /// Everything sent so far is paid at this time, in nanoseconds.
    paid_at: u64,
}

impl Pace {
    #[doc(hidden)]
    pub closed spec fn spec_paid_at(self) -> int { self.paid_at as int }

    /// Nothing sent.
    pub fn new() -> (r: Self)
        ensures r.spec_paid_at() == 0,
    {
        Pace { paid_at: 0 }
    }

    /// `None` if the next packet may go now, when not more than `ahead` nanoseconds are unpaid. Otherwise the time
    /// in microseconds to try again. It is later than `now` (P21).
    pub fn wait(&self, now: u64, ahead: u64) -> (r: Option<u64>)
        ensures
            r is None <==> self.spec_paid_at() <= now * 1000 + ahead,
            r matches Some(t) ==> t > now,
    {
        let due = self.paid_at.saturating_sub(ahead);
        let rest = due % 1000;
        if due / 1000 < now || due / 1000 == now && rest == 0 {
            None
        } else {
            Some(due / 1000 + if rest == 0 { 0 } else { 1 })
        }
    }

    /// Something that costs `cost` nanoseconds was sent.
    pub fn sent(&mut self, now: u64, cost: u64)
        ensures
            final(self).spec_paid_at() >= old(self).spec_paid_at(),
            final(self).spec_paid_at() >= old(self).spec_paid_at() + cost || final(self).spec_paid_at() == u64::MAX,
    {
        let from = now.saturating_mul(1000);
        let from = if from > self.paid_at { from } else { self.paid_at };
        self.paid_at = from.saturating_add(cost);
    }
}

/// How far packets may be ahead of pacing with this gap, so that 16 of them go at once.
pub fn burst(gap: u64) -> u64 {
    gap.saturating_mul(BURST - 1)
}

/// What `bytes` cost at `rate` bytes per second, in nanoseconds.
#[allow(clippy::needless_nonzero_get)]
pub fn cost(bytes: usize, rate: core::num::NonZeroU64) -> u64 {
    (bytes as u64).saturating_mul(1_000_000_000) / rate.get()
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;
    use core::num::NonZeroU64;

    #[test]
    fn grows_and_shrinks() {
        let mut w = Window::new();
        w.acknowledged(0, 15);
        assert_eq!(w.size(), 32, "not used");
        for _ in 0..68 {
            w.acknowledged(0, w.size());
        }
        assert_eq!((w.size(), w.free(90), w.free(200)), (100, 10, 0));
        w.lost(1_000, 500);
        w.lost(1_001, 900);
        w.lost(1_002, 1_000);
        assert_eq!(w.size(), 50, "one round trip counts once");
        w.acknowledged(1_000, 50);
        for _ in 0..49 {
            w.acknowledged(1_001, 50);
        }
        assert_eq!(w.size(), 50);
        w.acknowledged(1_001, 50);
        assert_eq!(w.size(), 51, "one packet each round trip");
        w.lost(2_000, 1_500);
        assert_eq!(w.size(), 32);
    }

    #[test]
    fn sixteen_packets_at_once() {
        let w = Window::new();
        let gap = w.gap(80_000);
        assert_eq!(gap, 2_000_000, "40 packets in 80 ms");
        let mut p = Pace::new();
        let now = 5_000_000;
        for i in 0..16 {
            assert_eq!(p.wait(now, burst(gap)), None, "{i}");
            p.sent(now, gap);
        }
        assert_eq!(p.wait(now, burst(gap)), Some(now + 2_000));
        assert_eq!(p.wait(now + 1_999, burst(gap)), Some(now + 2_000));
        assert_eq!(p.wait(now + 2_000, burst(gap)), None);
    }

    /// The radio: 500 bytes/s with packets of 114 bytes.
    #[test]
    fn max_rate() {
        let rate = NonZeroU64::new(500).unwrap();
        let mut p = Pace::new();
        let mut now = 1_000;
        for _ in 0..100 {
            if let Some(t) = p.wait(now, 0) {
                assert_eq!(t, now + 228_000);
                now = t;
            }
            p.sent(now, cost(114, rate));
        }
        assert_eq!(now, 1_000 + 99 * 228_000);
    }

    #[test]
    fn extreme_values() {
        let mut p = Pace::new();
        p.sent(u64::MAX, u64::MAX);
        assert!(p.wait(0, 0).is_some());
        assert_eq!(p.wait(u64::MAX, 0), None);
        assert_eq!(cost(usize::MAX, NonZeroU64::MIN), u64::MAX);
    }
}
