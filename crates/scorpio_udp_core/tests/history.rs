//! What happens to sent packets.

use proptest::collection::vec;
use proptest::prelude::*;
use scorpio_udp_core::acks::{AckHead, Need, Received};
use scorpio_udp_core::history::{AckError, History, Packet, Timeout, MAX_AHEAD};
use scorpio_udp_core::rtt::RoundTrip;
use scorpio_udp_core::wire::{push_ack_pair, AckPair, AckPairs};
use std::collections::BTreeSet;

const RTT: u64 = 80_000;

struct Side {
    history: History<u64>,
    rtt: RoundTrip,
}

type Decided = (Vec<u64>, Vec<u64>);

impl Side {
    fn new() -> Self {
        Side { history: History::new(), rtt: RoundTrip::new(RTT) }
    }

    fn send(&mut self, now: u64, asks: bool) -> u64 {
        let pn = self.history.next();
        assert!(self.history.sent(now, asks, None, vec![pn * 10]));
        pn
    }

    /// An ACK given as ranges from new to old.
    fn ack(&mut self, now: u64, ranges: &[(u64, u64)]) -> Result<Decided, AckError> {
        let mut pairs = vec![];
        for w in ranges.windows(2) {
            let missing = (w[0].0 - w[1].1 - 1) as u16;
            push_ack_pair(&mut pairs, AckPair { missing, received: (w[1].1 - w[1].0 + 1) as u16 });
        }
        let (low, largest) = ranges[0];
        self.raw(now, AckHead { largest, delay: 0, first: (largest - low + 1) as u16 }, &pairs)
    }

    fn raw(&mut self, now: u64, head: AckHead, pairs: &[u8]) -> Result<Decided, AckError> {
        let (mut acked, mut lost) = (vec![], vec![]);
        let pairs = AckPairs::from_bytes(pairs).unwrap();
        self.history.on_ack(now, head, &pairs, 25_000, &mut self.rtt, &mut acked, &mut lost)?;
        Ok((numbers(&acked), numbers(&lost)))
    }

    fn timer(&mut self, now: u64) -> (Timeout, Vec<u64>) {
        let mut lost = vec![];
        let wait = self.rtt.probe_delay(25_000);
        let r = self.history.on_timer(now, &self.rtt, &mut lost, wait);
        (r, numbers(&lost))
    }

    fn deadline(&self) -> Option<u64> {
        self.history.deadline(self.rtt.probe_delay(25_000))
    }
}

fn numbers(p: &[Packet<u64>]) -> Vec<u64> {
    assert!(p.iter().all(|p| p.records == [p.pn * 10]));
    p.iter().map(|p| p.pn).collect()
}

#[test]
fn acknowledged_once() {
    let mut s = Side::new();
    for _ in 0..4 {
        s.send(0, true);
    }
    assert_eq!(s.history.in_flight(), 4);
    assert_eq!(s.ack(10_000, &[(2, 2), (0, 0)]), Ok((vec![2, 0], vec![])));
    assert_eq!(s.ack(10_000, &[(0, 3)]), Ok((vec![1, 3], vec![])));
    assert_eq!(s.ack(10_000, &[(0, 3)]), Ok((vec![], vec![])));
    assert_eq!(s.history.in_flight(), 0);
    assert_eq!(s.rtt.smoothed(), 10_000);
    assert_eq!(s.deadline(), None);
}

#[test]
fn an_overtaken_packet_gets_its_time() {
    let mut s = Side::new();
    for _ in 0..10 {
        s.send(0, true);
    }
    assert_eq!(s.ack(8_000, &[(5, 9)]), Ok((vec![5, 6, 7, 8, 9], vec![])), "many later ones say nothing");
    assert_eq!(s.deadline(), Some(9_000));
    // Packet 4 comes late, so the others get 9/8 of its time.
    assert_eq!(s.ack(8_800, &[(4, 9)]), Ok((vec![4], vec![])));
    assert_eq!(s.deadline(), Some(9_900));
    assert_eq!(s.timer(9_900), (Timeout::Nothing, vec![0, 1, 2, 3]));
    // It arrived after all. Nothing happens, the records were given back already.
    assert_eq!(s.ack(10_000, &[(3, 9)]), Ok((vec![], vec![])));
}

/// A peer that acknowledges only the newest packet, again and again, must not cost a look at all others each time.
#[test]
fn an_ack_is_cheap_however_much_is_under_way() {
    let mut s = Side::new();
    for _ in 0..32_000 {
        s.send(0, true);
    }
    let start = std::time::Instant::now();
    for _ in 0..20_000 {
        s.ack(5_000, &[(31_999, 31_999)]).unwrap();
    }
    assert_eq!(s.history.in_flight(), 31_999);
    assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
}

#[test]
fn time_means_lost() {
    let mut s = Side::new();
    s.send(0, true);
    s.send(1_000, true);
    s.send(5_000, true);
    // The round trip was 7 ms, 9/8 of it are 7.875 ms. The packet that is newer than the acknowledged one waits.
    assert_eq!(s.ack(8_000, &[(1, 1)]), Ok((vec![1], vec![0])));
    assert_eq!(s.history.in_flight(), 1);
}

#[test]
fn loss_timer() {
    let mut s = Side::new();
    s.send(4_000, true);
    s.send(4_000, true);
    assert_eq!(s.ack(12_000, &[(1, 1)]), Ok((vec![1], vec![])));
    assert_eq!(s.deadline(), Some(13_000));
    assert_eq!(s.timer(12_999), (Timeout::Nothing, vec![]));
    assert_eq!(s.timer(13_000), (Timeout::Nothing, vec![0]));
    assert_eq!((s.deadline(), s.history.in_flight()), (None, 0));
}

#[test]
fn probes_wait_longer_each_time() {
    let mut s = Side::new();
    s.send(1_000, true);
    let wait = s.rtt.probe_delay(25_000);
    let mut now = 1_000;
    for factor in [1, 2] {
        assert_eq!(s.timer(now + wait * factor - 1).0, Timeout::Nothing);
        now += wait * factor;
        assert_eq!(s.deadline(), Some(now));
        assert_eq!(s.timer(now), (Timeout::Probe, vec![]));
        assert!(s.deadline() > Some(now), "P21");
    }
    // 265 ms * 4 is more than a second.
    assert_eq!(s.deadline(), Some(now + 1_000_000));
    assert_eq!(s.history.oldest(0).unwrap().pn, 0);
    assert!(s.history.oldest(1).is_none());
    s.send(now, true);
    assert_eq!(s.ack(now + 5_000, &[(1, 1)]).unwrap().0, [1]);
    s.timer(now + 6_000);
    s.send(now + 6_000, true);
    let wait = s.rtt.probe_delay(25_000);
    assert_eq!(s.deadline(), Some(now + 6_000 + wait), "starts again after an acknowledgement");
}

#[test]
fn packets_that_ask_for_nothing() {
    let mut s = Side::new();
    s.send(0, false);
    assert_eq!((s.history.in_flight(), s.deadline()), (0, None));
    assert!(s.history.oldest(0).is_none());
    assert_eq!(s.ack(500, &[(0, 0)]), Ok((vec![0], vec![])));
    assert_eq!(s.rtt.smoothed(), RTT, "no sample, the peer may have waited long");
    // They do not pile up when nobody acknowledges them.
    for _ in 0..200_000 {
        s.send(0, false);
    }
    assert!(s.history.has_room());
}

#[test]
fn a_late_timer_handles_loss_and_probe_together() {
    let mut s = Side::new();
    for _ in 0..3 {
        s.send(0, true);
    }
    s.ack(8_000, &[(1, 1)]).unwrap();
    let (timeout, lost) = s.timer(1_000_000);
    assert_eq!((timeout, lost), (Timeout::Probe, vec![0]));
    assert!(s.deadline().unwrap() > 1_000_000);
}

#[test]
fn old_packets_that_ask_for_nothing_do_not_block() {
    let mut s = Side::new();
    s.send(0, true);
    for _ in 0..MAX_AHEAD {
        s.send(0, false);
    }
    assert!(!s.history.has_room());
    s.ack(1, &[(0, 0)]).unwrap();
    s.send(2, false);
    assert!(s.history.has_room());
}

#[test]
fn wrong_acks() {
    let mut s = Side::new();
    assert_eq!(s.ack(0, &[(0, 0)]), Err(AckError::NeverSent));
    s.send(0, true);
    s.send(0, true);
    assert_eq!(s.ack(0, &[(2, 2)]), Err(AckError::NeverSent));
    let head = |largest, first| AckHead { largest, delay: 0, first };
    assert_eq!(s.raw(0, head(1, 3), &[]), Err(AckError::BelowZero));
    assert_eq!(s.raw(0, head(1, 1), &[0, 1, 0, 1]), Err(AckError::BelowZero));
    let mut s = Side::new();
    for _ in 0..3 {
        s.send(0, true);
    }
    assert_eq!(s.raw(0, head(2, 1), &[0, 1, 0, 2]), Err(AckError::BelowZero));
    assert_eq!(s.raw(0, head(2, 0), &[]), Ok((vec![], vec![])), "decoding refuses it before");
}

#[test]
fn peer_that_never_acknowledges() {
    let mut s = Side::new();
    for _ in 0..MAX_AHEAD {
        assert!(s.history.has_room());
        s.send(0, true);
    }
    assert!(!s.history.has_room());
    for _ in 0..MAX_AHEAD {
        s.send(0, false);
    }
    assert!(!s.history.sent(0, false, None, vec![]), "memory has an end");
    let all = s.ack(1_000, &[(0, 65534)]).unwrap();
    assert_eq!(all.0.len(), 65535);
    assert!(s.history.has_room());
}

proptest! {
    /// Both ends over a bad network: each packet is decided at most once, and as acknowledged only if it arrived.
    #[test]
    fn decided_once(steps in vec((0u8..6, 0u64..12, any::<bool>()), 1..300)) {
        let mut s = Side::new();
        let mut r = Received::new(0);
        let (mut arrived, mut decided, mut asked) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let mut now = 0;
        for (what, n, flag) in steps {
            now += n * 1_000;
            let (acked, lost) = match what {
                0..=2 => {
                    let pn = s.send(now, flag);
                    if flag {
                        asked.insert(pn);
                    }
                    (vec![], vec![])
                }
                3 => {
                    let pn = s.history.next().saturating_sub(n + 1);
                    if s.history.next() > 0 && !r.is_known(pn) {
                        r.record(now, pn, Need::Later);
                        arrived.insert(pn);
                    }
                    (vec![], vec![])
                }
                4 => {
                    let mut pairs = vec![];
                    match r.ack(now, 40, &mut pairs) {
                        Some(head) => s.raw(now, head, &pairs).unwrap(),
                        None => continue,
                    }
                }
                _ => (vec![], s.timer(now).1),
            };
            prop_assert!(acked.iter().all(|pn| arrived.contains(pn)));
            for pn in acked.into_iter().chain(lost) {
                prop_assert!(decided.insert(pn));
            }
            prop_assert_eq!(s.history.in_flight(), asked.difference(&decided).count());
            prop_assert!(s.history.in_flight() == 0 || s.deadline().is_some(), "something always happens (P16)");
        }
    }
}
