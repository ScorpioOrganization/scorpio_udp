//! When a WINDOW frame goes out (spec section 6.3).

use proptest::prelude::*;
use scorpio_udp_core::flow::ReceiveLimit;
use scorpio_udp_core::seq::Epoch;

const PEER: Epoch = Epoch(3);

fn send(f: &mut ReceiveLimit) -> Option<u64> {
    let w = f.wanted();
    if let Some(l) = w {
        f.sent(l);
    }
    w
}

#[test]
fn a_quarter_of_the_window_is_worth_a_frame() {
    let mut f = ReceiveLimit::new(PEER, 100);
    assert_eq!((f.limit(), f.wanted()), (100, None));
    f.update(24, 50);
    assert_eq!(f.wanted(), None);
    f.update(25, 50);
    assert_eq!(send(&mut f), Some(125));
    assert_eq!((f.limit(), f.wanted()), (125, None));
}

#[test]
fn less_is_enough_when_the_peer_used_up_its_limit() {
    let mut f = ReceiveLimit::new(PEER, 100);
    f.update(1, 99);
    assert_eq!(f.wanted(), None);
    f.update(1, 100);
    assert_eq!(send(&mut f), Some(101));
    // Nothing was taken since, so there is nothing to announce.
    f.update(1, 101);
    assert_eq!(f.wanted(), None);
}

#[test]
fn a_window_of_one_raises_the_limit_each_time() {
    let mut f = ReceiveLimit::new(PEER, 1);
    for n in 1..5 {
        assert_eq!(f.wanted(), None);
        f.update(n, n);
        assert_eq!(send(&mut f), Some(n + 1));
    }
}

#[test]
fn only_the_loss_of_the_newest_limit_counts() {
    let mut f = ReceiveLimit::new(PEER, 8);
    f.update(2, 4);
    assert_eq!(send(&mut f), Some(10));
    f.update(4, 6);
    assert_eq!(send(&mut f), Some(12));
    f.lost(PEER, 10);
    assert_eq!(f.wanted(), None);
    f.update(5, 6);
    f.lost(PEER, 12);
    // It goes out with the newest value.
    assert_eq!(send(&mut f), Some(13));
    f.acknowledged(PEER, 13);
    f.lost(PEER, 13);
    assert_eq!(f.wanted(), None);
    f.lost(PEER, 12);
    assert_eq!(f.wanted(), None);
}

#[test]
fn acknowledgement_of_a_first_copy_stops_the_second() {
    let mut f = ReceiveLimit::new(PEER, 8);
    f.update(2, 4);
    send(&mut f);
    f.lost(PEER, 10);
    f.acknowledged(PEER, 10);
    assert_eq!(f.wanted(), None);
}

#[test]
fn news_about_an_earlier_incarnation_does_not_count() {
    let mut f = ReceiveLimit::new(PEER, 1);
    f.update(1, 1);
    assert_eq!(send(&mut f), Some(2));
    f.acknowledged(Epoch(2), 2);
    f.lost(PEER, 2);
    assert_eq!(f.wanted(), Some(2));
    f.sent(2);
    f.lost(Epoch(2), 2);
    assert_eq!(f.wanted(), None);
}

#[test]
fn a_window_that_is_wanted_or_on_its_way_keeps_it_busy() {
    let mut f = ReceiveLimit::new(PEER, 8);
    assert!(!f.is_busy());
    f.update(2, 2);
    assert!(f.is_busy());
    f.sent(10);
    assert!(f.is_busy());
    f.acknowledged(PEER, 10);
    assert!(!f.is_busy());
}

#[test]
fn the_end_of_the_numbers_is_no_problem() {
    let mut f = ReceiveLimit::new(PEER, u16::MAX);
    f.update(u64::MAX, u64::MAX);
    assert_eq!(send(&mut f), Some(u64::MAX));
    f.acknowledged(PEER, u64::MAX);
    f.lost(PEER, u64::MAX);
    assert_eq!(f.wanted(), None);
}

proptest! {
    /// A sender that obeys the limit and a reader that takes everything never get stuck, whatever is lost.
    #[test]
    fn everything_arrives(window in 1u16..40, losses in prop::collection::vec(any::<bool>(), 0..300)) {
        let mut f = ReceiveLimit::new(PEER, window);
        let mut losses = losses.into_iter();
        let (mut peer_limit, mut arrived) = (window as u64, 0u64);
        for _ in 0..1000 {
            while arrived < peer_limit {
                arrived += 1;
                prop_assert!(arrived <= f.limit());
                f.update(arrived - 1, arrived);
            }
            f.update(arrived, arrived);
            while let Some(l) = send(&mut f) {
                if losses.next() == Some(true) {
                    f.lost(PEER, l);
                } else {
                    peer_limit = peer_limit.max(l);
                    f.acknowledged(PEER, l);
                }
            }
            prop_assert!(peer_limit > arrived);
        }
        prop_assert!(arrived >= 1000);
    }
}
