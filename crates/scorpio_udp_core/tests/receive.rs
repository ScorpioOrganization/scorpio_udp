//! The receiving side of the QoS modes, section 6.3, 6.4 and 7.

use proptest::prelude::*;
use scorpio_udp_core::receive::{Broken, Receive};
use scorpio_udp_core::wire::Qos::{self, *};

const TIMEOUT: u64 = 500;

fn new(qos: Qos) -> Receive {
    Receive::new(qos, 8, 3, TIMEOUT).unwrap()
}

/// A message of one fragment.
fn one(r: &mut Receive, seq: u64) {
    r.fragment(0, seq, true, true, &[seq as u8]).unwrap();
}

fn starts(r: &mut Receive) -> Vec<u64> {
    std::iter::from_fn(|| r.next()).map(|m| m.start).collect()
}

#[test]
fn unreliable_hands_over_what_completes() {
    let mut r = new(Unreliable);
    one(&mut r, 2);
    one(&mut r, 0);
    one(&mut r, 2);
    let m = r.next().unwrap();
    assert_eq!((m.start, m.end, &m.payload[..]), (2, 3, &[2][..]));
    assert_eq!(starts(&mut r), [0]);
}

#[test]
fn unreliable_keeps_the_newest_messages() {
    let mut r = new(Unreliable);
    for seq in 0..5 {
        one(&mut r, seq);
    }
    assert_eq!(starts(&mut r), [2, 3, 4]);
}

#[test]
fn best_effort_queue_holds_at_most_a_window_of_fragments() {
    let mut r = new(Unreliable);
    for seq in 0..12 {
        r.fragment(0, seq, seq % 6 == 0, seq % 6 == 5, b"x").unwrap();
    }
    assert_eq!(starts(&mut r), [6]);
}

#[test]
fn unreliable_window_moves_with_the_sender() {
    let mut r = new(Unreliable);
    r.fragment(0, 0, true, false, b"a").unwrap();
    one(&mut r, 100);
    r.fragment(0, 1, false, true, b"b").unwrap();
    assert_eq!(starts(&mut r), [100]);
    assert_eq!(r.base(), 93);
}

#[test]
fn latest_only_never_goes_back() {
    let mut r = new(LatestOnly);
    r.fragment(0, 0, true, false, b"a").unwrap();
    one(&mut r, 3);
    r.fragment(0, 1, false, true, b"b").unwrap();
    one(&mut r, 2);
    assert_eq!(starts(&mut r), [3]);
    one(&mut r, 4);
    one(&mut r, 5);
    assert_eq!(starts(&mut r), [5]);
}

#[test]
fn unordered_does_not_wait_and_does_not_repeat() {
    let mut r = new(ReliableUnordered);
    one(&mut r, 1);
    one(&mut r, 1);
    assert_eq!((r.base(), r.untaken()), (0, 0));
    assert_eq!(starts(&mut r), [1]);
    one(&mut r, 0);
    one(&mut r, 1);
    assert_eq!((r.base(), r.untaken()), (2, 0));
    assert_eq!(starts(&mut r), [0]);
    assert_eq!(r.untaken(), 2);
}

#[test]
fn ordered_waits_for_the_gap() {
    let mut r = new(ReliableOrdered);
    one(&mut r, 1);
    one(&mut r, 2);
    assert_eq!(r.next(), None);
    one(&mut r, 0);
    assert_eq!((r.base(), r.untaken(), r.highest()), (3, 0, 3));
    assert_eq!(starts(&mut r), [0, 1, 2]);
}

#[test]
fn reliable_latest_replaces_what_waits() {
    let mut r = new(ReliableLatestOnly);
    one(&mut r, 0);
    one(&mut r, 2);
    assert_eq!(r.untaken(), 0);
    one(&mut r, 1);
    assert_eq!(r.untaken(), 2);
    assert_eq!(starts(&mut r), [2]);
}

#[test]
fn reliable_limit_counts_what_the_application_has_not_taken() {
    for qos in [ReliableUnordered, ReliableOrdered] {
        let mut r = new(qos);
        for seq in 0..8 {
            one(&mut r, seq);
        }
        assert_eq!(r.fragment(0, 8, true, true, b""), Err(Broken));
        r.next().unwrap();
        one(&mut r, 8);
        assert_eq!(r.fragment(0, 9, true, true, b""), Err(Broken));
    }
}

#[test]
fn fragments_that_do_not_fit_are_an_error() {
    for qos in [Unreliable, LatestOnly, ReliableUnordered, ReliableOrdered, ReliableLatestOnly] {
        let mut r = new(qos);
        assert_eq!(r.fragment(0, 0, false, true, b"a"), Err(Broken));
        r.fragment(0, 1, true, false, b"a").unwrap();
        assert_eq!(r.fragment(0, 2, true, true, b"a"), Err(Broken));
    }
}

#[test]
fn final_number() {
    let mut r = new(ReliableOrdered);
    one(&mut r, 1);
    assert_eq!(r.fin(0, 1), Err(Broken));
    let mut r = new(ReliableOrdered);
    one(&mut r, 1);
    r.fin(0, 3).unwrap();
    r.fin(0, 3).unwrap();
    assert_eq!(r.fin(0, 4), Err(Broken));
    assert_eq!(r.fragment(0, 3, true, true, b""), Err(Broken));
    one(&mut r, 0);
    assert!(!r.finished());
    one(&mut r, 2);
    assert!(r.finished());
    assert_eq!(starts(&mut r), [0, 1, 2]);
}

#[test]
fn a_stream_without_messages_is_finished_at_once() {
    let mut r = new(ReliableOrdered);
    assert!(!r.finished());
    r.fin(0, 0).unwrap();
    assert!(r.finished());
}

#[test]
fn reliable_modes_never_give_up() {
    let mut r = new(ReliableOrdered);
    r.fragment(0, 0, true, false, b"a").unwrap();
    r.fin(0, 2).unwrap();
    assert_eq!(r.deadline(), None);
    r.on_timer(1_000_000);
    r.fragment(1_000_000, 1, false, true, b"b").unwrap();
    assert_eq!(r.next().unwrap().payload, b"ab");
}

#[test]
fn best_effort_gives_up_a_message_without_progress() {
    let mut r = new(Unreliable);
    r.fragment(0, 0, true, false, b"a").unwrap();
    r.fragment(300, 1, false, false, b"b").unwrap();
    assert_eq!(r.deadline(), Some(500));
    r.on_timer(500);
    assert_eq!(r.deadline(), Some(800));
    r.on_timer(799);
    assert_eq!((r.base(), r.deadline()), (0, Some(800)));
    r.on_timer(800);
    assert_eq!((r.base(), r.deadline()), (2, None));
    r.fragment(801, 2, false, true, b"c").unwrap();
    assert_eq!(r.next(), None);
}

#[test]
fn best_effort_stops_waiting_for_a_lost_tail() {
    let mut r = new(Unreliable);
    one(&mut r, 0);
    r.fin(100, 3).unwrap();
    assert!(!r.finished());
    r.on_timer(599);
    assert!(!r.finished());
    assert_eq!(r.deadline(), Some(600));
    r.on_timer(600);
    assert!(r.finished());
    assert_eq!(r.deadline(), None);
}

#[test]
fn the_wait_for_the_tail_starts_again_with_each_fragment() {
    let mut r = new(Unreliable);
    r.fin(0, 4).unwrap();
    r.fragment(400, 1, true, true, b"").unwrap();
    r.on_timer(500);
    assert_eq!((r.finished(), r.deadline()), (false, Some(900)));
}

/// What the sender sends: messages of these lengths, one byte each fragment.
fn fragments(lens: &[usize]) -> Vec<(u64, bool, bool, u8)> {
    let mut all = Vec::new();
    for (m, len) in lens.iter().enumerate() {
        for i in 0..*len {
            all.push((all.len() as u64, i == 0, i + 1 == *len, m as u8));
        }
    }
    all
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// A network that repeats, reorders and loses. In the reliable modes the sender repeats until all is there.
    #[test]
    fn modes_keep_their_promise(
        qos in prop::sample::select(vec![Unreliable, LatestOnly, ReliableUnordered, ReliableOrdered, ReliableLatestOnly]),
        lens in prop::collection::vec(1usize..5, 1..40),
        picks in prop::collection::vec((0u64..8, prop::bool::ANY, 0u8..4), 0..600),
    ) {
        let all = fragments(&lens);
        let mut r = new(qos);
        let mut got: Vec<scorpio_udp_core::reassembly::Message> = Vec::new();
        let mut now = 0;
        let mut newest = 0;
        let reliable = matches!(qos, ReliableUnordered | ReliableOrdered | ReliableLatestOnly);
        let mut give = |r: &mut Receive, now: u64, seq: u64| {
            let Some(&(seq, first, last, m)) = all.get(seq as usize) else { return Ok(()) };
            let before = r.untaken();
            r.fragment(now, seq, first, last, &[m])?;
            newest = newest.max(seq + 1);
            assert!(r.untaken() >= before);
            assert_eq!(r.highest(), newest);
            Ok::<(), Broken>(())
        };
        for (offset, lost, take) in picks {
            now += 40;
            let from = if reliable { r.untaken() } else { now / 80 };
            if !lost {
                prop_assert_eq!(give(&mut r, now, from + offset), Ok(()));
            }
            if take == 0 {
                got.extend(r.next());
            }
            if r.deadline().is_some_and(|d| d <= now) {
                r.on_timer(now);
                prop_assert!(r.deadline().is_none_or(|d| d > now));
            }
        }
        prop_assert_eq!(r.fin(now, all.len() as u64), Ok(()));
        if reliable {
            while !r.finished() {
                for seq in r.base()..r.untaken() + 8 {
                    prop_assert_eq!(give(&mut r, now, seq), Ok(()));
                }
                got.extend(r.next());
            }
        } else {
            for _ in 0..20 {
                now += TIMEOUT;
                r.on_timer(now);
            }
            prop_assert!(r.finished());
            prop_assert_eq!(r.deadline(), None);
        }
        got.extend(std::iter::from_fn(|| r.next()));
        prop_assert_eq!(r.untaken(), r.base());

        // Every message is one that was sent, and comes once.
        let mut seen = vec![0; lens.len()];
        for m in &got {
            let id = all[m.start as usize].3 as usize;
            prop_assert_eq!(m.start as usize, lens[..id].iter().sum::<usize>());
            prop_assert_eq!(&m.payload, &vec![id as u8; lens[id]]);
            prop_assert_eq!(m.end - m.start, lens[id] as u64);
            seen[id] += 1;
        }
        prop_assert!(seen.iter().all(|n| *n <= 1));
        if matches!(qos, LatestOnly | ReliableOrdered | ReliableLatestOnly) {
            prop_assert!(got.windows(2).all(|w| w[0].start < w[1].start));
        }
        if matches!(qos, ReliableUnordered | ReliableOrdered) {
            prop_assert!(seen.iter().all(|n| *n == 1));
        }
        if qos == ReliableLatestOnly {
            prop_assert_eq!(seen.last(), Some(&1));
        }
    }
}
