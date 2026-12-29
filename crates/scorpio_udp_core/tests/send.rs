//! The sending side of the QoS modes, sections 6.2, 6.4, 7 and 8.

use proptest::prelude::*;
use scorpio_udp_core::receive::Receive;
use scorpio_udp_core::send::{Ready, Send, SendError};
use scorpio_udp_core::wire::Qos::{self, *};
use std::collections::BTreeSet;

/// Window 8, room for 6 fragments, depth 3, 2 bytes per fragment.
fn new(qos: Qos) -> Send {
    Send::new(qos, 8, 6, u32::MAX, 3, 2).unwrap()
}

fn send(s: &mut Send, data: &[u8]) -> Result<(), SendError> {
    s.send(data.to_vec().into()).map_err(|(e, back)| {
        assert_eq!(*back, data);
        e
    })
}

/// Puts everything that is ready into packets.
fn drain(s: &mut Send) -> Vec<(u64, bool, bool, Vec<u8>)> {
    let mut all = Vec::new();
    while let Some(p) = s.next() {
        all.push((p.seq, p.first, p.last, p.data.to_vec()));
        assert!(s.sent(all.last().unwrap().0));
    }
    all
}

fn data(s: &mut Send) -> Vec<Vec<u8>> {
    drain(s).into_iter().map(|p| p.3).collect()
}

fn seqs(s: &mut Send) -> Vec<u64> {
    drain(s).into_iter().map(|p| p.0).collect()
}

#[test]
fn a_message_is_cut_and_numbered() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"abc").unwrap();
    send(&mut s, b"").unwrap();
    assert_eq!(s.ready(), Some(Ready { bytes: 2, message: Some(3) }));
    assert_eq!(
        drain(&mut s),
        [(0, true, false, b"ab".to_vec()), (1, false, true, b"c".to_vec()), (2, true, true, vec![])]
    );
    assert_eq!(s.ready(), None);
}

#[test]
fn a_started_message_continues() {
    let mut s = new(Unreliable);
    send(&mut s, b"abc").unwrap();
    assert!(s.sent(0));
    assert_eq!(s.ready(), Some(Ready { bytes: 1, message: None }));
}

#[test]
fn reliable_modes_are_full_when_there_is_no_room() {
    for qos in [ReliableUnordered, ReliableOrdered] {
        let mut s = new(qos);
        send(&mut s, &[0; 8]).unwrap();
        assert_eq!(send(&mut s, &[0; 5]), Err(SendError::Full));
        send(&mut s, &[0; 4]).unwrap();
        assert_eq!(seqs(&mut s), [0, 1, 2, 3, 4, 5]);
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        s.acked(1);
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        s.acked(0);
        send(&mut s, &[0; 4]).unwrap();
    }
}

#[test]
fn only_the_window_makes_a_message_too_large() {
    for qos in [Unreliable, LatestOnly, ReliableUnordered, ReliableOrdered, ReliableLatestOnly] {
        let mut s = new(qos);
        assert_eq!(send(&mut s, &[0; 17]), Err(SendError::TooLarge));
        send(&mut s, &[0; 16]).unwrap();
    }
}

#[test]
fn a_message_larger_than_the_buffer_goes_alone() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"1").unwrap();
    assert_eq!(send(&mut s, &[0; 16]), Err(SendError::Full));
    assert_eq!(seqs(&mut s), [0]);
    assert_eq!(send(&mut s, &[0; 16]), Err(SendError::Full));
    s.acked(0);
    send(&mut s, &[0; 16]).unwrap();
    assert_eq!(send(&mut s, b""), Err(SendError::Full));
    s.on_limit(9);
    assert_eq!(seqs(&mut s), [1, 2, 3, 4, 5, 6, 7, 8]);
    for q in 1..4 {
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        s.acked(q);
    }
    send(&mut s, b"").unwrap();
}

#[test]
fn a_limit_for_what_waits_unsent() {
    for qos in [ReliableUnordered, ReliableOrdered] {
        let mut s = Send::new(qos, 8, 6, 2, 3, 2).unwrap();
        // One that is larger goes alone, and what is sent does not count.
        send(&mut s, b"12345").unwrap();
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        assert!(s.sent(0));
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        assert!(s.sent(1));
        send(&mut s, b"").unwrap();
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
        assert_eq!(seqs(&mut s), [2, 3]);
        send(&mut s, b"").unwrap();
        send(&mut s, b"").unwrap();
        // Now the buffer is full too.
        assert_eq!(seqs(&mut s), [4, 5]);
        assert_eq!(send(&mut s, b""), Err(SendError::Full));
    }
    let mut s = Send::new(Unreliable, 8, 6, 1, 3, 2).unwrap();
    for _ in 0..5 {
        send(&mut s, b"").unwrap();
    }
}

#[test]
fn unreliable_drops_the_oldest_waiting_message_but_not_a_started_one() {
    let mut s = new(Unreliable);
    send(&mut s, b"0000").unwrap();
    assert!(s.sent(0));
    for m in [b"1", b"2", b"3", b"4"] {
        send(&mut s, m).unwrap();
    }
    assert_eq!(data(&mut s), [b"00".to_vec(), b"2".to_vec(), b"3".to_vec(), b"4".to_vec()]);
}

#[test]
fn what_waits_can_be_dropped() {
    for (qos, dropped) in [(Unreliable, true), (LatestOnly, true), (ReliableUnordered, false), (ReliableOrdered, false)]
    {
        let mut s = new(qos);
        send(&mut s, b"0000").unwrap();
        assert!(s.sent(0));
        send(&mut s, b"1").unwrap();
        s.drop_waiting();
        send(&mut s, b"2").unwrap();
        // The started message goes on, and no number is left out.
        let (mut left, mut numbers) = (vec![b"00".to_vec(), b"2".to_vec()], vec![1, 2]);
        if !dropped {
            left.insert(1, b"1".to_vec());
            numbers.push(3);
        }
        let all = drain(&mut s);
        assert_eq!(all.iter().map(|p| p.3.clone()).collect::<Vec<_>>(), left, "{qos:?}");
        assert_eq!(all.iter().map(|p| p.0).collect::<Vec<_>>(), numbers, "{qos:?}");
    }
}

#[test]
fn a_reliable_mode_drops_nothing() {
    for qos in [ReliableUnordered, ReliableOrdered, ReliableLatestOnly] {
        let mut s = new(qos);
        send(&mut s, b"1").unwrap();
        s.drop_waiting();
        assert_eq!(data(&mut s), [b"1"], "{qos:?}");
    }
}

#[test]
fn nothing_is_dropped_after_close() {
    let mut s = new(Unreliable);
    send(&mut s, b"1").unwrap();
    s.close();
    let last = s.last();
    s.drop_waiting();
    assert_eq!((s.last(), data(&mut s)), (last, vec![b"1".to_vec()]));
}

#[test]
fn latest_replaces_the_waiting_message() {
    for qos in [LatestOnly, ReliableLatestOnly] {
        let mut s = new(qos);
        send(&mut s, b"0000").unwrap();
        assert!(s.sent(0));
        send(&mut s, b"1").unwrap();
        send(&mut s, b"2").unwrap();
        assert_eq!(
            data(&mut s),
            if qos == LatestOnly { vec![b"00".to_vec(), b"2".to_vec()] } else { vec![b"00".to_vec()] }
        );
        s.acked(0);
        s.acked(1);
        assert_eq!(data(&mut s), if qos == LatestOnly { vec![] } else { vec![b"2".to_vec()] });
    }
}

#[test]
fn reliable_latest_waits_for_the_message_under_way() {
    let mut s = new(ReliableLatestOnly);
    send(&mut s, b"aaaa").unwrap();
    assert_eq!(seqs(&mut s), [0, 1]);
    send(&mut s, b"b").unwrap();
    assert_eq!(s.ready(), None);
    s.acked(1);
    assert_eq!(s.ready(), None);
    s.lost(0);
    assert_eq!(seqs(&mut s), [0]);
    s.acked(0);
    assert_eq!(seqs(&mut s), [2]);
}

#[test]
fn lost_fragments_go_first_and_unchanged() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"abcd").unwrap();
    assert!(s.sent(0));
    s.lost(0);
    s.lost(0);
    assert_eq!(s.ready(), Some(Ready { bytes: 2, message: None }));
    assert_eq!(drain(&mut s), [(0, true, false, b"ab".to_vec()), (1, false, true, b"cd".to_vec())]);
    s.lost(1);
    s.acked(1);
    assert_eq!(s.ready(), None);
    s.lost(1);
    assert_eq!(s.ready(), None);
}

#[test]
fn a_late_acknowledgement_takes_a_fragment_out_of_the_resend_queue() {
    let mut s = new(ReliableOrdered);
    send(&mut s, &[0; 6]).unwrap();
    assert_eq!(seqs(&mut s), [0, 1, 2]);
    s.lost(1);
    s.lost(0);
    s.lost(2);
    s.acked(0);
    assert_eq!(seqs(&mut s), [1, 2]);
}

#[test]
fn best_effort_never_resends() {
    let mut s = new(Unreliable);
    send(&mut s, b"abcd").unwrap();
    assert_eq!(seqs(&mut s), [0, 1]);
    s.lost(0);
    assert_eq!(s.ready(), None);
    assert!(s.again(0).is_none());
    assert!(s.idle());
}

#[test]
fn a_probe_repeats_what_is_on_its_way() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"abc").unwrap();
    assert!(s.sent(0));
    assert_eq!(s.again(0).unwrap().data, b"ab");
    assert!(s.again(1).is_none());
    s.acked(0);
    assert!(s.again(0).is_none());
}

#[test]
fn the_limit_of_the_peer_holds() {
    let mut s = Send::new(ReliableOrdered, 2, 6, u32::MAX, 3, 2).unwrap();
    for _ in 0..3 {
        send(&mut s, b"abc").unwrap();
    }
    assert_eq!(seqs(&mut s), [0, 1]);
    assert!(!s.idle());
    s.on_limit(3);
    assert_eq!(seqs(&mut s), [2]);
    s.on_limit(1);
    assert_eq!(s.ready(), None);
    s.on_limit(5);
    assert_eq!(seqs(&mut s), [3, 4]);
    s.on_limit(6);
    assert_eq!(seqs(&mut s), [5]);
}

#[test]
fn close_tells_the_final_number() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"abc").unwrap();
    assert!(s.sent(0));
    send(&mut s, b"d").unwrap();
    assert_eq!(s.last(), None);
    s.close();
    assert_eq!(s.last(), Some(3));
    assert_eq!(send(&mut s, b"e"), Err(SendError::Closed));
    assert_eq!(seqs(&mut s), [1, 2]);
    assert_eq!(s.last(), Some(3));
    assert!(s.all_sent());
}

#[test]
fn only_the_limit_or_done_confirms() {
    let mut s = new(ReliableOrdered);
    send(&mut s, b"abc").unwrap();
    send(&mut s, b"d").unwrap();
    send(&mut s, b"e").unwrap();
    assert_eq!(s.unconfirmed(), 3);
    drain(&mut s);
    (0..4).for_each(|q| s.acked(q));
    assert_eq!(s.unconfirmed(), 3);
    s.on_limit(9);
    assert_eq!(s.unconfirmed(), 3);
    s.on_limit(10);
    assert_eq!(s.unconfirmed(), 2);
    s.confirm_all();
    assert_eq!(s.unconfirmed(), 0);
}

#[test]
fn a_limit_that_no_correct_peer_sends_does_not_confirm() {
    let mut s = new(ReliableOrdered);
    s.on_limit(1 << 31);
    for _ in 0..8 {
        send(&mut s, b"a").unwrap();
        let sent = seqs(&mut s);
        assert_eq!(sent.len(), 1);
        s.acked(sent[0]);
    }
    assert_eq!(s.unconfirmed(), 8);
    send(&mut s, b"a").unwrap();
    assert_eq!(seqs(&mut s), [], "the limit is still 8");
}

#[test]
fn only_the_fragment_that_is_next_can_be_sent() {
    let mut s = new(ReliableOrdered);
    send(&mut s, &[0; 4]).unwrap();
    seqs(&mut s);
    s.lost(0);
    s.lost(1);
    let seq = s.next().unwrap().seq;
    s.acked(0);
    assert!(!s.sent(seq));
    assert_eq!(seqs(&mut s), [1]);
    assert!(!s.sent(2));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Both sides together over a network that loses, repeats and reorders.
    #[test]
    fn both_sides(
        qos in prop::sample::select(vec![Unreliable, LatestOnly, ReliableUnordered, ReliableOrdered, ReliableLatestOnly]),
        window in 3u16..10,
        steps in prop::collection::vec((0u8..7, 0usize..7), 0..300),
    ) {
        let mut s = Send::new(qos, window, 6, u32::MAX, 3, 2).unwrap();
        let mut r = Receive::new(qos, window, 3, 1000).unwrap();
        let mut wire: Vec<(u64, bool, bool, Vec<u8>)> = Vec::new();
        let mut accepted: Vec<Vec<u8>> = Vec::new();
        let mut got: Vec<Vec<u8>> = Vec::new();
        let mut on_way: BTreeSet<u64> = BTreeSet::new();
        let mut now = 0;
        let mut limit = u64::from(window);
        let reliable = matches!(qos, ReliableUnordered | ReliableOrdered | ReliableLatestOnly);
        let lossless = matches!(qos, ReliableUnordered | ReliableOrdered);
        // At the end everything arrives.
        let rest = std::iter::repeat_n([(1, 0), (6, 0), (4, 0), (5, 0)], 200).flatten();
        for (step, n) in steps.into_iter().chain(rest) {
            now += 1;
            match step {
                0 => {
                    let id = accepted.len() as u8;
                    let data = vec![id; n.min(usize::from(window) * 2)];
                    if s.send(data.clone().into()).is_ok() {
                        accepted.push(data);
                    } else {
                        prop_assert!(lossless);
                    }
                }
                1 | 2 => {
                    if let Some(p) = s.next() {
                        prop_assert!(!reliable || p.seq < limit);
                        wire.push((p.seq, p.first, p.last, p.data.to_vec()));
                        let on_way_seq = p.seq;
                        on_way.insert(p.seq);
                        prop_assert!(s.sent(on_way_seq));
                    }
                }
                // A packet is lost, or only seems to be.
                3 if !wire.is_empty() => {
                    let i = n % wire.len();
                    s.lost(wire[i].0);
                    if n % 2 == 0 {
                        wire.remove(i);
                    }
                }
                4 => got.extend(r.next().map(|m| m.payload)),
                5 => {
                    limit = limit.max(r.untaken() + u64::from(window));
                    s.on_limit(limit);
                }
                _ if !wire.is_empty() => {
                    let i = n % wire.len();
                    let (seq, first, last, data) = wire[i].clone();
                    prop_assert!(r.fragment(now, seq, first, last, &data).is_ok());
                    if n != 3 {
                        wire.remove(i);
                    }
                    s.acked(seq);
                }
                _ => {}
            }
        }
        got.extend(std::iter::from_fn(|| r.next()).map(|m| m.payload));
        prop_assert!(s.all_sent());
        // What was marked lost was sent again.
        prop_assert!(!reliable || s.idle());
        if qos == ReliableOrdered {
            prop_assert_eq!(&got, &accepted);
        }
        if qos == ReliableUnordered {
            let mut sorted = got.clone();
            sorted.sort();
            let mut all = accepted.clone();
            all.sort();
            prop_assert_eq!(&sorted, &all);
        }
        if qos == ReliableLatestOnly && !accepted.is_empty() {
            prop_assert_eq!(got.last(), accepted.last());
        }
        prop_assert!(got.iter().all(|m| accepted.contains(m)));
    }
}
