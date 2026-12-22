//! Round trip time and the waiting times that follow from it (spec section 8, as in RFC 9002).

use vstd::prelude::*;

verus! {

/// No round trip is taken as longer than this, so that sums stay in range.
const LONGEST: u64 = 3_600_000_000;

/// Clocks are not trusted below 1 ms.
const GRANULARITY: u64 = 1_000;

/// With each sample [`RoundTrip::late`] comes closer to the round trip time by this part. SPEC-GUESS section 8.
const FORGET: u64 = 64;

/// The shortest time counts for this long and at most twice as long, because the way can change.
const RECENT: u64 = 5_000_000;

/// The estimate for one connection, in microseconds.
#[derive(Clone, Copy, Debug)]
pub struct RoundTrip {
    smoothed: u64,
    variation: u64,
    latest: u64,
    /// The shortest time since `since`, and in the [`RECENT`] before.
    shortest: u64,
    shortest_before: u64,
    since: u64,
    /// How long a packet took that came after a later one, the longest lately.
    late: u64,
    measured: bool,
}

impl RoundTrip {
    #[doc(hidden)]
    pub closed spec fn wf(self) -> bool {
        self.smoothed <= LONGEST && self.variation <= LONGEST && self.latest <= LONGEST && self.late <= LONGEST
            && self.shortest <= LONGEST
    }

    /// `initial` is used until the first sample.
    pub fn new(initial: u64) -> (r: Self)
        ensures r.wf(),
    {
        let initial = least(initial, LONGEST);
        RoundTrip { smoothed: initial, variation: initial / 2, latest: initial, shortest: 0, shortest_before: 0, since: 0, late: 0, measured: false }
    }

    /// The smoothed round trip time.
    pub fn smoothed(&self) -> u64 {
        self.smoothed
    }

    /// The smoothed round trip time and how much it varies, `None` before the first sample.
    pub fn estimate(&self) -> Option<(u64, u64)> {
        if self.measured { Some((self.smoothed, self.variation)) } else { None }
    }

    /// A packet was acknowledged at `now` after `time`, and the peer says that it waited `delay` of it.
    #[allow(clippy::manual_abs_diff)]
    pub fn sample(&mut self, now: u64, time: u64, delay: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let time = least(time, LONGEST);
        self.latest = time;
        if !self.measured {
            self.measured = true;
            self.shortest = time;
            self.shortest_before = time;
            self.since = now;
            self.smoothed = time;
            self.variation = time / 2;
            return;
        }
        if now.saturating_sub(self.since) >= RECENT {
            self.shortest_before = self.shortest;
            self.shortest = time;
            self.since = now;
        }
        self.shortest = least(self.shortest, time);
        // The delay cannot make it shorter than the shortest one lately.
        let time = if time >= delay && time - delay >= least(self.shortest, self.shortest_before) { time - delay } else { time };
        let off = if self.smoothed > time { self.smoothed - time } else { time - self.smoothed };
        self.variation = (3 * self.variation + off) / 4;
        self.smoothed = (7 * self.smoothed + time) / 8;
        if self.late > self.smoothed {
            self.late -= (self.late - self.smoothed) / FORGET;
        }
    }

    /// A packet arrived after a later one, and was acknowledged after `time`. From now on lost packets get more time.
    ///
    /// The samples do not show this: they come from the newest packets, and on a link that reorders these are the fast
    /// ones. Each such packet makes [`RoundTrip::loss_delay`] at most an eighth longer, and all together at most 9/2 of the round
    /// trip time.
    pub fn late(&mut self, time: u64)
        requires old(self).wf(),
        ensures final(self).wf(),
    {
        let time = least(least(time, self.loss_delay()), LONGEST);
        if time > self.late {
            self.late = time;
        }
    }

    /// A packet older than this is lost when a later one arrived.
    pub fn loss_delay(&self) -> (r: u64)
        requires self.wf(),
        ensures r >= 1_000,
    {
        let longer = if self.latest > self.smoothed { self.latest } else { self.smoothed };
        // After a stall it is much too long, and a lost packet must not wait for that.
        let late = least(self.late, 4 * self.smoothed);
        let longer = if late > longer { late } else { longer };
        let r = longer + longer / 8;
        if r > GRANULARITY { r } else { GRANULARITY }
    }

    /// Packets wait in a queue: they take steadily longer than the shortest time. When only the time of each packet
    /// differs, as with jitter, the variation is large as well.
    pub fn is_queued(&self) -> bool
        requires self.wf(),
    {
        let spread = if 4 * self.variation > GRANULARITY { 4 * self.variation } else { GRANULARITY };
        let shortest = least(self.shortest, self.shortest_before);
        self.smoothed > shortest + shortest / 8 + spread
    }

    #[doc(hidden)]
    pub closed spec fn spec_probe_delay(self, peer_delay: u64) -> u64 {
        let spread = if 4 * self.variation > GRANULARITY { 4 * self.variation } else { GRANULARITY as int };
        let sum = self.smoothed + spread + peer_delay;
        if sum > u64::MAX { u64::MAX } else { sum as u64 }
    }

    /// PTO: how long to wait for an acknowledgement before a probe. The peer may hold it back for `peer_delay`.
    pub fn probe_delay(&self, peer_delay: u64) -> (r: u64)
        requires self.wf(),
        ensures r >= 1_000, r == self.spec_probe_delay(peer_delay),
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
        assert_eq!(r.estimate(), None);
        r.sample(0, 8_000, 5_000);
        assert_eq!(r.estimate(), Some((8_000, 4_000)));
        assert_eq!((r.smoothed(), r.probe_delay(0), r.loss_delay()), (8_000, 24_000, 9_000));
    }

    #[test]
    fn follows_rfc_9002() {
        let mut r = RoundTrip::new(100_000);
        r.sample(0, 8_000, 0);
        r.sample(0, 18_000, 2_000);
        // variation = 3/4 * 4000 + 1/4 * 8000, smoothed = 7/8 * 8000 + 1/8 * 16000
        assert_eq!((r.smoothed(), r.probe_delay(0)), (9_000, 9_000 + 4 * 5_000));
        assert_eq!(r.loss_delay(), 18_000 * 9 / 8);
        // This delay would make it shorter than the shortest one.
        r.sample(0, 8_000, 5_000);
        assert_eq!(r.smoothed(), (7 * 9_000 + 8_000) / 8);
    }

    #[test]
    fn late_packets_get_more_time() {
        let mut r = RoundTrip::new(100_000);
        r.sample(0, 40_000, 0);
        r.late(30_000);
        assert_eq!(r.loss_delay(), 45_000, "not late");
        r.late(44_000);
        assert_eq!(r.loss_delay(), 49_500);
        r.late(10_000_000);
        assert_eq!(r.loss_delay(), 49_500 * 9 / 8, "a step of an eighth");
        for _ in 0..50 {
            r.late(10_000_000);
        }
        assert_eq!(r.loss_delay(), 180_000, "not more than four times the round trip time");
        for _ in 0..500 {
            r.sample(0, 40_000, 0);
        }
        assert!(r.loss_delay() < 45_200, "forgotten: {}", r.loss_delay());
    }

    #[test]
    fn a_queue_is_not_jitter() {
        let mut r = RoundTrip::new(100_000);
        let mut now = 0;
        let mut samples = |r: &mut RoundTrip, times: &[u64]| {
            for t in times.iter().cycle().take(100) {
                now += 10_000;
                r.sample(now, *t, 0);
            }
            r.is_queued()
        };
        assert!(!samples(&mut r, &[40_000]));
        assert!(!samples(&mut r, &[40_000, 70_000, 55_000, 45_000, 60_000]), "jitter");
        assert!(samples(&mut r, &[49_000, 50_000, 51_000]), "a queue");
        assert!(!samples(&mut r, &[41_000, 40_000]), "empty again");
        // A longer way looks like a queue at first. After 10 s it does not.
        assert!(samples(&mut r, &[70_000]));
        for _ in 0..10 {
            samples(&mut r, &[70_000]);
        }
        assert!(!r.is_queued());
    }

    #[test]
    fn at_least_a_millisecond() {
        let mut r = RoundTrip::new(100_000);
        for _ in 0..50 {
            r.sample(0, 10, 0);
        }
        assert_eq!((r.loss_delay(), r.probe_delay(0)), (1_000, 1_010));
    }

    #[test]
    fn extreme_values() {
        let mut r = RoundTrip::new(u64::MAX);
        for t in [u64::MAX, 0, u64::MAX, 1] {
            r.sample(t, t, u64::MAX - t);
            r.late(u64::MAX);
            r.loss_delay();
        }
        assert_eq!(r.probe_delay(u64::MAX), u64::MAX);
    }
}
