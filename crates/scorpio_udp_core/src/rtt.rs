//! Round trip time and the waiting times that follow from it (spec section 8, as in RFC 9002).

use vstd::prelude::*;

verus! {

/// No round trip is taken as longer than this, so that sums stay in range.
const LONGEST: u64 = 3_600_000_000;

/// Clocks are not trusted below 1 ms.
const GRANULARITY: u64 = 1_000;

/// The estimate for one connection, in microseconds.
#[derive(Clone, Copy, Debug)]
pub struct RoundTrip {
    smoothed: u64,
    variation: u64,
    latest: u64,
    shortest: u64,
    measured: bool,
}

impl RoundTrip {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        self.smoothed <= LONGEST && self.variation <= LONGEST && self.latest <= LONGEST
    }

    /// `initial` is used until the first sample.
    pub fn new(initial: u64) -> (r: Self)
        ensures r.wf(),
    {
        let initial = least(initial, LONGEST);
        RoundTrip { smoothed: initial, variation: initial / 2, latest: initial, shortest: 0, measured: false }
    }

    /// The smoothed round trip time.
    pub fn smoothed(&self) -> u64 {
        self.smoothed
    }

    /// A packet was acknowledged after `time`, and the peer says that it waited `delay` of it.
    #[allow(clippy::manual_abs_diff)]
    pub fn sample(&mut self, time: u64, delay: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let time = least(time, LONGEST);
        self.latest = time;
        if !self.measured {
            self.measured = true;
            self.shortest = time;
            self.smoothed = time;
            self.variation = time / 2;
            return;
        }
        self.shortest = least(self.shortest, time);
        // The delay cannot make it shorter than the shortest ever seen.
        let time = if time >= delay && time - delay >= self.shortest { time - delay } else { time };
        let off = if self.smoothed > time { self.smoothed - time } else { time - self.smoothed };
        self.variation = (3 * self.variation + off) / 4;
        self.smoothed = (7 * self.smoothed + time) / 8;
    }

    /// A packet older than this is lost when a later one arrived.
    pub fn loss_delay(&self) -> (r: u64)
        requires self.wf(),
        ensures r >= 1_000,
    {
        let longer = if self.latest > self.smoothed { self.latest } else { self.smoothed };
        let r = longer + longer / 8;
        if r > GRANULARITY { r } else { GRANULARITY }
    }

    /// PTO: how long to wait for an acknowledgement before a probe. The peer may hold it back for `peer_delay`.
    pub fn probe_delay(&self, peer_delay: u64) -> (r: u64)
        requires self.wf(),
        ensures r >= 1_000,
    {
        let spread = if 4 * self.variation > GRANULARITY { 4 * self.variation } else { GRANULARITY };
        (self.smoothed + spread).saturating_add(peer_delay)
    }
}

fn least(a: u64, b: u64) -> (r: u64)
    ensures r <= a, r <= b, r == a || r == b,
{
    if a < b { a } else { b }
}

} // verus!

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_replaces_the_guess() {
        let mut r = RoundTrip::new(100_000);
        assert_eq!((r.smoothed(), r.probe_delay(25_000)), (100_000, 325_000));
        assert_eq!(r.loss_delay(), 112_500);
        r.sample(8_000, 5_000);
        assert_eq!((r.smoothed(), r.probe_delay(0), r.loss_delay()), (8_000, 24_000, 9_000));
    }

    #[test]
    fn follows_rfc_9002() {
        let mut r = RoundTrip::new(100_000);
        r.sample(8_000, 0);
        r.sample(18_000, 2_000);
        // variation = 3/4 * 4000 + 1/4 * 8000, smoothed = 7/8 * 8000 + 1/8 * 16000
        assert_eq!((r.smoothed(), r.probe_delay(0)), (9_000, 9_000 + 4 * 5_000));
        assert_eq!(r.loss_delay(), 18_000 * 9 / 8);
        // This delay would make it shorter than the shortest one.
        r.sample(8_000, 5_000);
        assert_eq!(r.smoothed(), (7 * 9_000 + 8_000) / 8);
    }

    #[test]
    fn at_least_a_millisecond() {
        let mut r = RoundTrip::new(100_000);
        for _ in 0..50 {
            r.sample(10, 0);
        }
        assert_eq!((r.loss_delay(), r.probe_delay(0)), (1_000, 1_010));
    }

    #[test]
    fn extreme_values() {
        let mut r = RoundTrip::new(u64::MAX);
        for t in [u64::MAX, 0, u64::MAX, 1] {
            r.sample(t, u64::MAX - t);
            r.loss_delay();
        }
        assert_eq!(r.probe_delay(u64::MAX), u64::MAX);
    }
}
