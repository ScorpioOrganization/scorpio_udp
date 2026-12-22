//! One side of a stream, row by row of the table in spec section 6.1, and the rules of 6.4 and 10.

use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::stream::{End, Fragment, Kind, Notice, OpenError, Stream, Timeouts, REOPEN_WAIT};
use scorpio_udp_core::wire::{Frame, Qos, Reason};

const SECOND: u64 = 1_000_000;
const NOW: u64 = 100 * SECOND;
const E0: Epoch = Epoch(0);
const E1: Epoch = Epoch(1);
const ORDERED: Qos = Qos::ReliableOrdered;
const TIMEOUTS: Timeouts = Timeouts { open: 5 * SECOND, close: 3 * SECOND };

/// Puts everything that is wanted into packets.
fn send(s: &mut Stream) -> Vec<Frame<'static>> {
    let mut frames = Vec::new();
    while let Some((kind, frame)) = s.wanted() {
        s.sent(kind);
        frames.push(frame);
    }
    frames
}

fn open_frame(epoch: Epoch) -> Frame<'static> {
    Frame::Open { stream: 7, epoch, qos: ORDERED, window: 10 }
}

fn reset_frame(epoch: Epoch, reason: Reason) -> Frame<'static> {
    Frame::Reset { stream: 7, epoch, reason }
}

fn opening() -> Stream {
    let mut s = Stream::new(7);
    assert_eq!(s.open(ORDERED, 10, NOW), Ok(None));
    assert_eq!(send(&mut s), [open_frame(E0)]);
    s
}

/// Open, and the OPEN of this side is acknowledged.
fn open() -> Stream {
    let mut s = opening();
    assert_eq!(s.acknowledged(Kind::Open, E0, NOW), None);
    assert_eq!(s.on_open(E0, ORDERED, 20, None, NOW), Some(Notice::Opened { window: 20 }));
    s
}

fn asked() -> Stream {
    let mut s = Stream::new(7);
    assert_eq!(s.on_open(E0, ORDERED, 20, None, NOW), Some(Notice::Asked { qos: ORDERED, window: 20 }));
    assert!(s.peer_waits());
    s
}

fn ended(end: End) -> Option<Notice> {
    Some(Notice::Ended(end))
}

#[test]
fn open_and_the_answer() {
    let s = open();
    assert_eq!(s.epochs(), Some((E0, E0)));
    assert_eq!(s.may_send_data(), Some(E0));
    assert!(s.accepts_messages());
    assert_eq!(s.qos(), Some(ORDERED));
}

#[test]
fn open_when_the_peer_asked_for_the_same() {
    let mut s = asked();
    assert_eq!(s.open(ORDERED, 10, NOW), Ok(Some(Notice::Opened { window: 20 })));
    assert_eq!(send(&mut s), [open_frame(E0)]);
    // R2: no data before the OPEN is acknowledged, but the application may queue it.
    assert_eq!(s.may_send_data(), None);
    assert!(s.accepts_messages());
    s.acknowledged(Kind::Open, E0, NOW);
    assert_eq!(s.may_send_data(), Some(E0));
}

#[test]
fn open_when_the_peer_asked_for_another_mode() {
    let mut s = asked();
    assert_eq!(s.open(Qos::Unreliable, 10, NOW), Ok(ended(End::QosMismatch)));
    assert_eq!(send(&mut s), [Frame::Refuse { stream: 7, epoch: E0, reason: Reason::QosMismatch }]);
}

#[test]
fn open_twice() {
    for mut s in [opening(), open()] {
        assert_eq!(s.open(ORDERED, 10, NOW), Err(OpenError::NumberBusy));
        assert_eq!(s.accept(10, NOW), Err(OpenError::NothingWaits));
    }
}

#[test]
fn a_window_of_zero_is_refused() {
    assert_eq!(Stream::new(7).open(ORDERED, 0, NOW), Err(OpenError::ZeroWindow));
    assert_eq!(asked().accept(0, NOW), Err(OpenError::ZeroWindow));
}

#[test]
fn open_waits_until_the_number_is_free() {
    let mut s = opening();
    assert_eq!(s.on_refuse(E0, Reason::Busy), ended(End::Refused(Reason::Busy)));
    assert_eq!(s.open(ORDERED, 10, NOW), Ok(None));
    assert_eq!(s.open(ORDERED, 10, NOW), Err(OpenError::NumberBusy));
    // R1: the first OPEN is not acknowledged.
    assert_eq!((s.wanted(), s.deadline(&TIMEOUTS)), (None, None));
    s.acknowledged(Kind::Open, E0, NOW + 1);
    // Section 4: 125 ms between two OPEN.
    assert_eq!((s.wanted(), s.deadline(&TIMEOUTS)), (None, Some(NOW + REOPEN_WAIT)));
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + REOPEN_WAIT - 1), None);
    assert_eq!(s.wanted(), None);
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + REOPEN_WAIT), None);
    assert_eq!(send(&mut s), [open_frame(E1)]);
}

#[test]
fn an_open_that_waits_can_be_given_up() {
    for close in [true, false] {
        let mut s = opening();
        s.on_refuse(E0, Reason::Busy);
        s.open(ORDERED, 10, NOW).unwrap();
        let (r, end) = if close { (s.close(NOW), End::Closed) } else { (s.reset(), End::Reset) };
        assert_eq!(r, ended(end));
        s.acknowledged(Kind::Open, E0, NOW + SECOND);
        assert!(s.is_quiet());
    }
}

#[test]
fn a_repeated_open_is_ignored() {
    let mut s = asked();
    assert_eq!(s.on_open(E0, ORDERED, 20, None, NOW), None);
    s.accept(10, NOW).unwrap();
    let before = s;
    assert_eq!(s.on_open(E0, ORDERED, 20, None, NOW), None);
    assert_eq!(s.on_open(Epoch(5), ORDERED, 20, None, NOW), None);
    assert_eq!(s, before);
}

#[test]
fn both_open_with_different_modes() {
    let mut s = opening();
    assert_eq!(s.on_open(E0, Qos::Unreliable, 20, None, NOW), ended(End::QosMismatch));
    // R3: the RESET waits for the acknowledgement of the OPEN.
    assert_eq!(s.wanted(), None);
    s.acknowledged(Kind::Open, E0, NOW);
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::QosMismatch)]);
    assert!(!s.is_quiet());
    s.acknowledged(Kind::Reset, E0, NOW);
    assert!(s.is_quiet());
}

#[test]
fn open_of_the_peer_while_this_side_takes_none() {
    let mut s = Stream::new(7);
    assert_eq!(s.on_open(E0, ORDERED, 20, Some(Reason::NotAccepting), NOW), None);
    assert_eq!(send(&mut s), [Frame::Refuse { stream: 7, epoch: E0, reason: Reason::NotAccepting }]);
    assert!(!s.is_quiet());
    s.acknowledged(Kind::Refuse, E0, NOW);
    assert!(s.is_quiet());
}

#[test]
fn open_of_the_peer_waits_until_the_number_is_free() {
    let mut s = open();
    assert_eq!(s.reset(), ended(End::Reset));
    send(&mut s);
    assert_eq!(s.on_open(E1, ORDERED, 20, None, NOW), None);
    assert_eq!(s.accept(10, NOW), Err(OpenError::NothingWaits));
    assert_eq!(s.acknowledged(Kind::Reset, E0, NOW), None);
    assert_eq!(s.deadline(&TIMEOUTS), Some(NOW + REOPEN_WAIT));
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + REOPEN_WAIT), Some(Notice::Asked { qos: ORDERED, window: 20 }));
    assert_eq!(s.deadline(&TIMEOUTS), None);
    s.accept(10, NOW + SECOND).unwrap();
    assert_eq!(s.epochs(), Some((E1, E1)));
}

#[test]
fn the_answer_no_waits_until_the_number_is_free_too() {
    let mut s = open();
    s.reset();
    send(&mut s);
    s.on_open(E1, ORDERED, 20, None, NOW);
    assert_eq!(s.refuse(Reason::Refused, NOW), None);
    assert_eq!(s.wanted(), None);
    s.acknowledged(Kind::Reset, E0, NOW + SECOND);
    assert_eq!(send(&mut s), [Frame::Refuse { stream: 7, epoch: E1, reason: Reason::Refused }]);
}

#[test]
fn an_open_that_waits_meets_the_open_of_the_peer() {
    let mut s = open();
    s.reset();
    send(&mut s);
    s.open(ORDERED, 10, NOW).unwrap();
    // Too many streams wait, but this one has an answer already.
    assert_eq!(s.on_open(E1, ORDERED, 20, Some(Reason::Busy), NOW), None);
    let r = s.acknowledged(Kind::Reset, E0, NOW + SECOND);
    assert_eq!(r, Some(Notice::Opened { window: 20 }));
}

#[test]
fn accept_after_the_peer_withdrew() {
    let mut s = asked();
    assert_eq!(s.on_reset(E0, Reason::Closed), Some(Notice::Withdrawn));
    assert_eq!(s.accept(10, NOW), Err(OpenError::NothingWaits));
    assert!(s.is_quiet());
}

#[test]
fn refuse_of_the_peer() {
    let mut s = opening();
    assert_eq!(s.on_refuse(E1, Reason::Busy), None);
    assert_eq!(s.on_refuse(E0, Reason::Busy), ended(End::Refused(Reason::Busy)));
    assert_eq!(s.on_refuse(E0, Reason::Busy), None);
    // Once open, a REFUSE cannot occur.
    let mut s = open();
    let before = s;
    assert_eq!(s.on_refuse(E0, Reason::Busy), None);
    assert_eq!(s, before);
}

#[test]
fn reset_of_the_peer_draws_an_own_reset() {
    let mut s = open();
    assert_eq!(s.on_reset(E1, Reason::Reset), None);
    assert_eq!(s.on_reset(E0, Reason::Timeout), ended(End::PeerReset(Reason::Timeout)));
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::Reset)]);
    assert_eq!(s.on_reset(E0, Reason::Timeout), None);
}

#[test]
fn close_while_opening() {
    let mut s = opening();
    assert_eq!(s.close(NOW), ended(End::Closed));
    s.acknowledged(Kind::Open, E0, NOW);
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::Closed)]);
}

#[test]
fn reset_while_opening_tells_the_peer_closed() {
    let mut s = opening();
    assert_eq!(s.reset(), ended(End::Reset));
    s.acknowledged(Kind::Open, E0, NOW);
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::Closed)]);
}

#[test]
fn the_receiver_learns_where_the_peer_ends() {
    let mut s = open();
    assert_eq!(s.peer_end(), None);
    s.on_fin(E0, 4, NOW);
    assert_eq!(s.peer_end(), Some(4));
    s.reset();
    assert_eq!(s.peer_end(), None);
}

#[test]
fn the_open_timeout_starts_with_the_acknowledgement() {
    let mut s = opening();
    assert_eq!(s.deadline(&TIMEOUTS), None);
    s.acknowledged(Kind::Open, E0, NOW + SECOND);
    assert_eq!(s.deadline(&TIMEOUTS), Some(NOW + 6 * SECOND));
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + 6 * SECOND - 1), None);
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + 6 * SECOND), ended(End::Timeout));
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::Timeout)]);
}

#[test]
fn this_side_closes_first() {
    let mut s = open();
    assert_eq!(s.close(NOW), None);
    assert!(!s.accepts_messages());
    assert_eq!(s.wanted(), None);
    assert_eq!(s.finish(5, NOW), None);
    assert_eq!(send(&mut s), [Frame::Fin { stream: 7, epoch: E0, end: 5 }]);
    assert_eq!(s.on_done(E0, NOW), None);
    // The peer closes as an answer, that is no news.
    assert_eq!(s.on_fin(E0, 3, NOW), None);
    assert_eq!(s.wanted(), None);
    assert_eq!(s.received_below(2, NOW), None);
    assert_eq!(s.received_below(3, NOW), ended(End::Closed));
    assert_eq!(send(&mut s), [Frame::Done { stream: 7, epoch: E0 }]);
    // R1: the number is free when both are acknowledged.
    s.acknowledged(Kind::Done, E0, NOW);
    assert!(!s.is_quiet());
    s.acknowledged(Kind::Fin, E0, NOW);
    assert!(s.is_quiet());
}

#[test]
fn the_peer_closes_first() {
    let mut s = open();
    s.received_below(4, NOW);
    assert_eq!(s.on_fin(E0, 4, NOW), Some(Notice::PeerCloses));
    assert!(!s.accepts_messages());
    assert_eq!(send(&mut s), [Frame::Done { stream: 7, epoch: E0 }]);
    assert_eq!(s.finish(0, NOW), None);
    assert_eq!(s.finish(9, NOW), None);
    assert_eq!(send(&mut s), [Frame::Fin { stream: 7, epoch: E0, end: 0 }]);
    assert_eq!(s.on_fin(E0, 4, NOW), None);
    assert_eq!(s.on_done(E0, NOW), ended(End::Closed));
}

#[test]
fn done_before_the_own_fin_is_ignored() {
    let mut s = open();
    let before = s;
    assert_eq!(s.on_done(E0, NOW), None);
    assert_eq!(s, before);
}

#[test]
fn fin_waits_for_the_acknowledgement_of_open() {
    let mut s = asked();
    s.accept(10, NOW).unwrap();
    send(&mut s);
    s.close(NOW);
    s.finish(1, NOW);
    assert_eq!(s.wanted(), None);
    s.acknowledged(Kind::Open, E0, NOW);
    assert_eq!(send(&mut s), [Frame::Fin { stream: 7, epoch: E0, end: 1 }]);
}

#[test]
fn errors_of_the_peer_reset_the_stream() {
    let error = Some(Notice::Ended(End::ProtocolError));
    let mut s = open();
    s.on_fin(E0, 4, NOW);
    assert_eq!(s.on_fin(E0, 5, NOW), error);
    let mut s = open();
    assert_eq!(s.on_fragment(E0, 4, NOW), Fragment::Take);
    // Fragment 4 exists, so there are at least 5.
    assert_eq!(s.on_fin(E0, 4, NOW), error);
    let mut s = open();
    s.on_fin(E0, 4, NOW);
    assert_eq!(s.on_fragment(E0, 3, NOW), Fragment::Take);
    assert_eq!(s.on_fragment(E0, 4, NOW), Fragment::Ended(End::ProtocolError));
    assert_eq!(s.on_fragment(E0, 3, NOW), Fragment::Ignore);
    let mut s = open();
    assert_eq!(s.violation(), error);
    assert_eq!(send(&mut s), [reset_frame(E0, Reason::ProtocolError)]);
}

#[test]
fn a_second_open_that_waits_breaks_the_connection() {
    let mut s = asked();
    assert_eq!(s.on_open(E1, ORDERED, 20, None, NOW), Some(Notice::Broken));
}

#[test]
fn the_close_timeout_counts_only_while_the_peer_has_to_act() {
    let mut s = open();
    assert_eq!(s.deadline(&TIMEOUTS), None);
    s.data(true, NOW);
    s.close(NOW);
    s.finish(2, NOW);
    assert_eq!(s.deadline(&TIMEOUTS), None);
    send(&mut s);
    s.data(false, NOW);
    // The FIN is on its way.
    assert_eq!(s.deadline(&TIMEOUTS), None);
    s.acknowledged(Kind::Fin, E0, NOW + SECOND);
    assert_eq!(s.deadline(&TIMEOUTS), Some(NOW + 4 * SECOND));
    // Anything that arrives starts it again.
    s.on_fragment(E0, 0, NOW + 2 * SECOND);
    assert_eq!(s.deadline(&TIMEOUTS), Some(NOW + 5 * SECOND));
    assert_eq!(s.on_timer(&TIMEOUTS, NOW + 5 * SECOND), ended(End::Timeout));
}

#[test]
fn a_lost_frame_goes_out_again_until_it_is_acknowledged() {
    let mut s = opening();
    s.lost(Kind::Open, E0);
    assert_eq!(send(&mut s), [open_frame(E0)]);
    s.acknowledged(Kind::Open, E0, NOW);
    s.lost(Kind::Open, E0);
    assert_eq!(s.wanted(), None);
    // Also after the incarnation ended (section 8).
    s.on_open(E0, ORDERED, 20, None, NOW);
    s.finish(3, NOW);
    send(&mut s);
    s.reset();
    s.lost(Kind::Fin, E0);
    assert_eq!(send(&mut s), [Frame::Fin { stream: 7, epoch: E0, end: 3 }, reset_frame(E0, Reason::Reset)]);
}

#[test]
fn late_news_about_an_earlier_incarnation_changes_nothing() {
    let mut s = open();
    s.reset();
    send(&mut s);
    s.acknowledged(Kind::Reset, E0, NOW);
    s.open(ORDERED, 10, NOW + SECOND).unwrap();
    send(&mut s);
    let before = s;
    for kind in [Kind::Open, Kind::Refuse, Kind::Fin, Kind::Done, Kind::Reset] {
        assert_eq!(s.acknowledged(kind, E0, NOW + SECOND), None);
        s.lost(kind, E0);
    }
    assert_eq!(s.on_reset(E0, Reason::Reset), None);
    assert_eq!(s.on_fin(E0, 1, NOW + SECOND), None);
    assert_eq!(s.on_done(E0, NOW + SECOND), None);
    assert_eq!(s.on_refuse(E0, Reason::Busy), None);
    assert_eq!(s.on_fragment(E0, 0, NOW + SECOND), Fragment::Ignore);
    assert_eq!(s, before);
}

#[test]
fn epochs_wrap_after_256_lives() {
    let mut s = Stream::new(7);
    let mut now = NOW;
    for n in 0..600u32 {
        let e = Epoch((n % 256) as u8);
        now += REOPEN_WAIT;
        assert_eq!(s.open(ORDERED, 10, now), Ok(None));
        assert_eq!(send(&mut s), [open_frame(e)]);
        s.acknowledged(Kind::Open, e, now);
        assert_eq!(s.on_open(e, ORDERED, 20, None, now), Some(Notice::Opened { window: 20 }));
        s.reset();
        send(&mut s);
        s.acknowledged(Kind::Reset, e, now);
        assert!(s.is_quiet());
    }
}

#[test]
fn numbers_above_32_bits_go_out_with_their_low_half() {
    let mut s = open();
    s.finish((1 << 32) + 5, NOW);
    assert_eq!(send(&mut s), [Frame::Fin { stream: 7, epoch: E0, end: 5 }]);
    assert_eq!(s.on_fragment(E0, u64::MAX, NOW), Fragment::Take);
}
