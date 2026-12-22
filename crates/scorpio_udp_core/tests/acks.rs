//! Which packets arrived, and when to say so.

use proptest::collection::vec;
use proptest::prelude::*;
use scorpio_udp_core::acks::{Need, Received};
use scorpio_udp_core::wire::AckPairs;
use std::collections::BTreeSet;

const DELAY: u64 = 25_000;

/// The packets that an ACK names, newest first, and its delay field.
fn acked(r: &Received, now: u64, room: usize) -> Option<(Vec<u64>, u16)> {
    let mut pairs = vec![1, 2, 3];
    let head = r.ack(now, room, &mut pairs)?;
    assert!(10 + pairs.len() <= room);
    let mut out: Vec<u64> = (0..u64::from(head.first)).map(|i| head.largest - i).collect();
    let pairs = AckPairs::from_bytes(&pairs).unwrap();
    for p in (0..).map_while(|i| pairs.get(i)) {
        let top = out[out.len() - 1] - u64::from(p.missing) - 1;
        out.extend((0..u64::from(p.received)).map(|i| top - i));
    }
    Some((out, head.delay))
}

fn received(numbers: &[u64]) -> Received {
    let mut r = Received::new(DELAY);
    for n in numbers {
        assert!(r.record(0, *n, Need::Nothing), "{n}");
    }
    r
}

#[test]
fn nothing_received() {
    let r = Received::new(DELAY);
    assert_eq!(r.expected(), 0);
    assert!(r.ack(0, 1200, &mut vec![]).is_none());
    assert_eq!(r.deadline(), None);
}

#[test]
fn ranges_join() {
    let r = received(&[0, 1, 5, 3, 4, 9]);
    assert_eq!(acked(&r, 0, 1200).unwrap().0, [9, 5, 4, 3, 1, 0]);
    assert_eq!(r.expected(), 10);
    let mut r = received(&[7, 5, 6]);
    assert_eq!(acked(&r, 0, 10).unwrap().0, [7, 6, 5]);
    for n in 5..8 {
        assert!(r.is_known(n));
        assert!(!r.record(0, n, Need::Nothing));
    }
    assert!(!r.is_known(4) && !r.is_known(8));
}

#[test]
fn small_packet_gets_the_newest_ranges() {
    let r = received(&[0, 2, 4, 6]);
    assert!(acked(&r, 0, 9).is_none());
    assert_eq!(acked(&r, 0, 13).unwrap().0, [6]);
    assert_eq!(acked(&r, 0, 14).unwrap().0, [6, 4]);
    assert_eq!(acked(&r, 0, 21).unwrap().0, [6, 4, 2]);
}

/// Only 32 ranges are kept. A number that was forgotten is never taken as new.
#[test]
fn oldest_range_is_forgotten() {
    let mut r = received(&(0..32).map(|i| 2 * i + 1).collect::<Vec<_>>());
    assert!(!r.is_known(0));
    assert!(r.record(0, 65, Need::Nothing));
    assert!(r.is_known(0) && r.is_known(1) && !r.is_known(2));
    assert_eq!(acked(&r, 0, 1200).unwrap().0.len(), 32);
    // It is older than everything kept, so it is forgotten at once.
    assert!(r.record(0, 2, Need::Nothing));
    assert!(!r.record(0, 2, Need::Nothing));
}

#[test]
fn acknowledged_ack_shortens_the_next_one() {
    let mut r = received(&[1, 2, 5, 6, 7, 9]);
    r.forget_below(6);
    assert_eq!(acked(&r, 0, 1200).unwrap().0, [9, 7, 6]);
    assert!(r.is_known(0) && r.is_known(3) && r.is_known(5) && !r.is_known(8));
    r.forget_below(2);
    assert!(r.is_known(5));
    // More than was ever received: the newest stays.
    r.forget_below(100);
    assert_eq!(acked(&r, 0, 1200).unwrap().0, [9]);
    assert_eq!(r.expected(), 10);
}

/// Fields of 16 bits.
#[test]
fn long_runs_and_gaps_end_the_ack() {
    let mut r = received(&(0..70_000).collect::<Vec<_>>());
    let all = acked(&r, 0, 1200).unwrap().0;
    assert_eq!((all.len(), all[0]), (65535, 69_999));
    r.record(0, 70_001, Need::Nothing);
    assert_eq!(acked(&r, 0, 1200).unwrap().0.len(), 65536);
    let r = received(&[0, 65_536]);
    assert_eq!(acked(&r, 0, 1200).unwrap().0, [65_536, 0]);
    let r = received(&[0, 65_537]);
    assert_eq!(acked(&r, 0, 1200).unwrap().0, [65_537]);
}

#[test]
fn delay_counts_from_the_highest_packet() {
    let mut r = Received::new(DELAY);
    r.record(1_000, 5, Need::Nothing);
    r.record(9_000, 3, Need::Nothing);
    assert_eq!(acked(&r, 11_050, 1200).unwrap().1, 100);
    assert_eq!(acked(&r, 1_000, 1200).unwrap().1, 0);
    assert_eq!(acked(&r, 0, 1200).unwrap().1, 0, "a clock that goes back");
    assert_eq!(acked(&r, u64::MAX, 1200).unwrap().1, u16::MAX);
}

#[test]
fn when_to_answer() {
    let mut r = Received::new(DELAY);
    r.record(100, 0, Need::Nothing);
    assert_eq!(r.deadline(), None, "ACK is never answered (F5)");
    r.record(200, 1, Need::Later);
    assert_eq!(r.deadline(), Some(200 + DELAY));
    r.record(300, 2, Need::Later);
    assert_eq!(r.deadline(), Some(300), "every second packet");
    r.answered();
    assert_eq!(r.deadline(), None);
    r.record(400, 3, Need::AtOnce);
    assert_eq!(r.deadline(), Some(400));
    r.answered();
    r.record(500, 5, Need::Later);
    assert_eq!(r.deadline(), Some(500), "a gap is reported at once (F35)");
    r.answered();
    r.record(600, 4, Need::Later);
    assert_eq!(r.deadline(), Some(600), "so is the end of a gap");
    r.answered();
    r.repeated(700, Need::Nothing);
    assert_eq!(r.deadline(), None);
    r.repeated(700, Need::Later);
    assert_eq!(r.deadline(), Some(700));
    r.repeated(800, Need::Later);
    assert_eq!(r.deadline(), Some(700), "never later than before");
}

proptest! {
    #[test]
    fn same_as_a_set(steps in vec((0u8..10, 0u64..90), 0..300), room in 10usize..160) {
        let mut r = Received::new(DELAY);
        let mut all = BTreeSet::new();
        for (what, n) in steps {
            if what == 0 {
                r.forget_below(n);
            } else {
                let known = r.is_known(n);
                prop_assert!(known || !all.contains(&n));
                prop_assert_eq!(r.record(0, n, Need::Nothing), !known);
                if !known {
                    all.insert(n);
                }
            }
            if let Some((numbers, _)) = acked(&r, 0, room) {
                prop_assert_eq!(numbers.first(), all.last());
                prop_assert!(numbers.windows(2).all(|w| w[0] > w[1]));
                prop_assert!(numbers.iter().all(|n| all.contains(n)), "P20");
            }
            prop_assert_eq!(r.expected(), all.last().map_or(0, |n| n + 1));
        }
    }
}
