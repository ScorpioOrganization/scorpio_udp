//! One side of the handshake (spec section 5.2).

use scorpio_udp_core::handshake::{check_params, Config, Confirmed, Connect, Due, Handshake, Link, Offer, Owner};
use scorpio_udp_core::wire::{Control, Params, Reason};

const MS: u64 = 1000;
const NOW: u64 = 50_000 * MS;
const OURS: Params = Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms: 5000 };
const THEIRS: Params = Params { max_datagram: 114, max_ack_delay_ms: 500, idle_timeout_ms: 30_000 };
const CONFIG: Config = Config { params: OURS, connect_timeout: Some(5_000_000), half_open_timeout: 5_000_000 };
const NO: Offer = Offer::No(Reason::NotAccepting);

fn init() -> Control {
    Control::Init { src_tag: 11, nonce: 500, params: OURS }
}

/// This side dials with nonce 500 and tag 11.
fn dialing() -> Handshake {
    let mut h = Handshake::new();
    assert_eq!(h.connect(500, 11, &CONFIG, NOW), Connect::Send(init()));
    h
}

/// INIT of the peer with tag 90. This side would use tag 22.
fn from_peer(h: &mut Handshake, nonce: u64, offer: Offer, now: u64) -> Option<Control> {
    h.on_init(90, nonce, THEIRS, offer, 22, &CONFIG, now)
}

fn answer(nonce: u64) -> Option<Control> {
    Some(Control::InitOk { dst_tag: 90, src_tag: 22, nonce, params: OURS })
}

fn dialed() -> Link {
    Link { nonce: 500, own_tag: 11, peer_tag: 90, peer: THEIRS, dialed: true }
}

fn accepted(nonce: u64) -> Link {
    Link { nonce, own_tag: 22, peer_tag: 90, peer: THEIRS, dialed: false }
}

fn connected() -> Handshake {
    let mut h = dialing();
    let c = h.on_init_ok(11, 90, 500, THEIRS);
    assert_eq!(c, Some(Confirmed { link: dialed(), replaced: None, awaited: true }));
    h
}

#[test]
fn init_is_repeated_with_growing_pauses() {
    let mut h = dialing();
    let mut at = NOW;
    for gap in [100, 200, 400, 800, 1000, 1000, 1000] {
        at += gap * MS;
        assert_eq!(h.deadline(), Some(at));
        assert_eq!(h.on_timer(&CONFIG, at - 1), None);
        assert_eq!(h.on_timer(&CONFIG, at), Some(Due::Send(init())));
    }
    assert_eq!(h.deadline(), Some(NOW + 5000 * MS));
    assert_eq!(h.on_timer(&CONFIG, NOW + 5000 * MS), Some(Due::Failed(None)));
    assert!(h.is_empty());
    assert_eq!(h.deadline(), None);
}

#[test]
fn reject_does_not_end_the_attempt() {
    let mut h = dialing();
    assert!(!h.on_reject(12, 500, Reason::Busy));
    assert!(!h.on_reject(11, 501, Reason::Busy));
    assert!(h.on_reject(11, 500, Reason::Busy));
    assert!(h.is_connecting());
    assert_eq!(h.clone().on_timer(&CONFIG, NOW + 5000 * MS), Some(Due::Failed(Some(Reason::Busy))));
    assert!(h.on_init_ok(11, 90, 500, THEIRS).is_some());
}

#[test]
fn without_a_timeout_it_never_gives_up() {
    let config = Config { connect_timeout: None, ..CONFIG };
    let mut h = Handshake::new();
    h.connect(500, 11, &config, NOW);
    for n in 1..100 {
        assert_eq!(h.on_timer(&config, NOW + n * 3_600_000 * MS), Some(Due::Send(init())));
    }
}

#[test]
fn init_ok_needs_the_right_tag_nonce_and_ranges() {
    let mut h = dialing();
    assert_eq!(h.on_init_ok(12, 90, 500, THEIRS), None);
    assert_eq!(h.on_init_ok(11, 90, 501, THEIRS), None);
    assert_eq!(h.on_init_ok(11, 90, 500, Params { max_datagram: 63, ..THEIRS }), None);
    assert_eq!(h, dialing());
    assert!(h.on_init_ok(11, 90, 500, THEIRS).is_some());
    // F21: a late one cannot disturb the connection.
    let before = h.clone();
    assert_eq!(h.on_init_ok(11, 91, 500, THEIRS), None);
    assert!(!h.on_reject(11, 500, Reason::Busy));
    assert_eq!(h, before);
}

#[test]
fn the_ranges_of_the_parameters() {
    for (p, ok) in [
        (OURS, true),
        (Params { max_datagram: 64, max_ack_delay_ms: 0, idle_timeout_ms: 200 }, true),
        (Params { max_datagram: 1472, max_ack_delay_ms: 1000, idle_timeout_ms: 600_000 }, true),
        (Params { max_datagram: 63, ..OURS }, false),
        (Params { max_datagram: 1473, ..OURS }, false),
        (Params { max_ack_delay_ms: 1001, ..OURS }, false),
        (Params { idle_timeout_ms: 199, ..OURS }, false),
        (Params { idle_timeout_ms: 600_001, ..OURS }, false),
    ] {
        assert_eq!(check_params(&p), ok, "{p:?}");
    }
    let mut h = Handshake::new();
    let r = h.on_init(90, 700, Params { max_datagram: 63, ..OURS }, Offer::Yes, 22, &CONFIG, NOW);
    assert_eq!(r, Some(Control::Reject { dst_tag: 90, nonce: 700, reason: Reason::ProtocolError }));
    assert!(h.is_empty());
}

#[test]
fn data_confirms_an_accepted_init() {
    let mut h = Handshake::new();
    assert_eq!(from_peer(&mut h, 700, Offer::Yes, NOW), answer(700));
    assert_eq!((h.link(), h.half_open()), (None, 1));
    assert!(h.uses_tag(22) && !h.uses_tag(90));
    assert_eq!(h.on_data(23), Owner::Unknown);
    assert_eq!(h.on_data(22), Owner::New(Confirmed { link: accepted(700), replaced: None, awaited: false }));
    assert_eq!(h.on_data(22), Owner::Link);
    assert_eq!((h.link(), h.half_open()), (Some(accepted(700)), 0));
}

#[test]
fn a_repeated_init_gets_the_same_answer_and_more_time() {
    let mut h = Handshake::new();
    from_peer(&mut h, 700, Offer::Yes, NOW);
    // The new random tag is not used, and it does not matter if there is still room.
    let r = h.on_init(90, 700, THEIRS, Offer::Silent, 33, &CONFIG, NOW + 1000 * MS);
    assert_eq!(r, answer(700));
    assert_eq!((h.half_open(), h.deadline()), (1, Some(NOW + 6000 * MS)));
    // Also when the connection is confirmed.
    h.on_data(22);
    let before = h.clone();
    assert_eq!(h.on_init(90, 700, THEIRS, NO, 33, &CONFIG, NOW), answer(700));
    assert_eq!(h, before);
}

#[test]
fn a_half_open_record_is_forgotten() {
    let mut h = Handshake::new();
    from_peer(&mut h, 700, Offer::Yes, NOW);
    from_peer(&mut h, 701, Offer::Yes, NOW + 1000 * MS);
    assert_eq!(h.on_timer(&CONFIG, NOW + 5000 * MS), None);
    assert_eq!((h.half_open(), h.deadline()), (1, Some(NOW + 6000 * MS)));
    h.on_timer(&CONFIG, NOW + 6000 * MS);
    assert!(h.is_empty());
    assert_eq!(h.on_data(22), Owner::Unknown);
}

#[test]
fn an_init_that_is_not_welcome() {
    let mut h = Handshake::new();
    let no = |reason| Some(Control::Reject { dst_tag: 90, nonce: 700, reason });
    assert_eq!(from_peer(&mut h, 700, NO, NOW), no(Reason::NotAccepting));
    assert_eq!(from_peer(&mut h, 700, Offer::No(Reason::Busy), NOW), no(Reason::Busy));
    assert_eq!(from_peer(&mut h, 700, Offer::Silent, NOW), None);
    assert!(h.is_empty());
}

#[test]
fn a_restarted_peer_replaces_its_connection_once_it_is_confirmed() {
    let mut h = connected();
    assert_eq!(from_peer(&mut h, 3, Offer::Yes, NOW), answer(3));
    // A stray INIT alone ends nothing (F4, F21).
    assert_eq!(h.link(), Some(dialed()));
    assert_eq!(h.on_data(11), Owner::Link);
    assert_eq!(h.on_data(22), Owner::New(Confirmed { link: accepted(3), replaced: Some(dialed()), awaited: false }));
    assert_eq!(h.on_data(11), Owner::Unknown);
    // The end of the old connection does not touch the new one.
    assert!(!h.disconnected(11));
    assert_eq!(h.on_data(22), Owner::Link);
    assert!(h.disconnected(22));
    assert!(h.is_empty());
}

#[test]
fn bad_data_ends_a_half_open_record_and_nothing_else() {
    let mut h = connected();
    from_peer(&mut h, 3, Offer::Yes, NOW);
    assert_eq!(h.on_bad_data(11), None);
    assert_eq!(h.on_bad_data(22), Some(90));
    assert_eq!(h, connected());
}

#[test]
fn connect_uses_what_is_known() {
    let mut h = connected();
    assert_eq!(h.connect(900, 12, &CONFIG, NOW), Connect::Connected);
    let mut h = Handshake::new();
    from_peer(&mut h, 700, Offer::Yes, NOW);
    assert_eq!(h.connect(900, 12, &CONFIG, NOW), Connect::Pending);
    assert_eq!(h.connect(901, 13, &CONFIG, NOW), Connect::Pending);
    // It waits for one second at most.
    assert_eq!(h.deadline(), Some(NOW + 1000 * MS));
    let mut late = h.clone();
    assert_eq!(h.on_data(22), Owner::New(Confirmed { link: accepted(700), replaced: None, awaited: true }));
    let own = Control::Init { src_tag: 12, nonce: 900, params: OURS };
    assert_eq!(late.on_timer(&CONFIG, NOW + 1000 * MS), Some(Due::Send(own)));
    assert_eq!(late.deadline(), Some(NOW + 1100 * MS));
}

#[test]
fn both_dial_and_the_larger_nonce_wins() {
    let mut h = dialing();
    let before = h.clone();
    assert_eq!(from_peer(&mut h, 499, Offer::Yes, NOW), None);
    // Its own INIT comes back.
    assert_eq!(from_peer(&mut h, 500, Offer::Yes, NOW), None);
    assert_eq!(h, before);
    // It answers although it accepts nothing, and then waits.
    assert_eq!(from_peer(&mut h, 501, NO, NOW), answer(501));
    assert_eq!(h.on_init_ok(11, 90, 500, THEIRS), None);
    assert_eq!(h.deadline(), Some(NOW + 1000 * MS));
    // A second INIT does not make the wait longer.
    from_peer(&mut h, 502, NO, NOW + 900 * MS);
    from_peer(&mut h, 501, NO, NOW + 950 * MS);
    assert_eq!(h.deadline(), Some(NOW + 1000 * MS));
    assert!(matches!(h.on_data(22), Owner::New(Confirmed { awaited: true, .. })));
}

#[test]
fn the_own_init_comes_back_after_the_connection_is_confirmed() {
    let mut h = connected();
    assert_eq!(h.on_init(11, 500, OURS, Offer::Yes, 33, &CONFIG, NOW), None);
    assert_eq!(h, connected());
}

#[test]
fn gone_needs_the_tag_of_the_connection() {
    let mut h = connected();
    assert!(!h.on_gone(11));
    assert_eq!(h, connected());
    assert!(h.on_gone(90));
    assert!(h.is_empty());
    assert!(!h.on_gone(90));
}

#[test]
fn cancel_sends_nothing_and_zero_is_no_id() {
    let mut h = dialing();
    assert!(h.cancel());
    assert!(!h.cancel());
    assert!(h.is_empty());
    assert_eq!(h.connect(0, 11, &CONFIG, NOW), Connect::ZeroId);
    assert_eq!(h.connect(500, 0, &CONFIG, NOW), Connect::ZeroId);
    assert!(h.is_empty());
}
