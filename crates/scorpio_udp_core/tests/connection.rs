//! Keepalive and the end of a connection (spec sections 5.1, 5.3 and 5.4).

use proptest::prelude::*;
use scorpio_udp_core::connection::{Arrival, Cause, Connection, Due};
use scorpio_udp_core::wire::{Params, Reason};

const MS: u64 = 1000;
const START: u64 = 7_000 * MS;
const CLOSE: u64 = 5_000 * MS;

fn params(idle_timeout_ms: u32) -> Params {
    Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms }
}

fn connection() -> Connection {
    Connection::new(&params(5000), &params(5000), CLOSE, START)
}

#[test]
fn silence_draws_a_ping_each_fifth_and_then_the_end() {
    let mut c = connection();
    for n in 1..5 {
        assert_eq!(c.deadline(), Some(START + n * 1000 * MS));
        assert_eq!(c.on_timer(START + n * 1000 * MS - 1), None);
        assert_eq!(c.on_timer(START + n * 1000 * MS), Some(Due::Ping));
        assert_eq!(c.on_timer(START + n * 1000 * MS), None);
    }
    assert_eq!(c.on_timer(START + 5000 * MS), Some(Due::End(Cause::IdleTimeout)));
    // This end is silent and leaves nothing behind.
    assert_eq!(Cause::IdleTimeout.close(), None);
    assert!(c.is_forgotten());
    assert_eq!(c.deadline(), None);
    assert_eq!(c.on_packet(false, START + 5001 * MS), Arrival::Unknown);
}

#[test]
fn a_packet_starts_the_timers_again() {
    let mut c = connection();
    assert_eq!(c.on_timer(START + 1000 * MS), Some(Due::Ping));
    assert_eq!(c.on_packet(false, START + 1500 * MS), Arrival::Handle);
    assert_eq!(c.deadline(), Some(START + 2500 * MS));
    assert_eq!(c.on_timer(START + 5000 * MS), Some(Due::Ping));
    assert_eq!(c.on_timer(START + 6500 * MS), Some(Due::End(Cause::IdleTimeout)));
}

#[test]
fn three_probe_timeouts_can_be_longer_than_the_idle_timeout() {
    let mut c = Connection::new(&params(200), &params(200), CLOSE, START);
    c.set_pto(100 * MS);
    assert_eq!(c.on_timer(START + 299 * MS), Some(Due::Ping));
    assert_eq!(c.on_timer(START + 300 * MS), Some(Due::End(Cause::IdleTimeout)));
}

#[test]
fn the_smaller_idle_timeout_counts_on_both_sides() {
    for (own, peer) in [(1000, 9000), (9000, 1000)] {
        let mut c = Connection::new(&params(own), &params(peer), CLOSE, START);
        assert_eq!(c.on_timer(START + 1000 * MS), Some(Due::End(Cause::IdleTimeout)));
    }
}

#[test]
fn close_waits_for_the_streams() {
    let mut c = connection();
    assert_eq!(c.drained(START), None);
    assert!(c.is_connected());
    assert!(c.close(false, START));
    assert!(!c.close(false, START));
    assert!(c.is_draining() && !c.is_connected());
    assert_eq!(c.on_packet(false, START), Arrival::Handle);
    assert_eq!(c.drained(START + 10 * MS), Some(Cause::Closed));
    assert_eq!(Cause::Closed.close(), Some(Reason::Closed));
    assert_eq!(c.drained(START + 10 * MS), None);
}

#[test]
fn draining_gives_up_when_the_peer_does_nothing() {
    let mut c = Connection::new(&params(60_000), &params(60_000), CLOSE, START);
    c.close(false, START);
    c.progress(true, START + 1000 * MS);
    assert_eq!(c.deadline(), Some(START + 12_000 * MS));
    c.on_packet(false, START + 9000 * MS);
    // As long as this side is busy the peer is not to blame.
    assert_eq!(c.on_timer(START + 9000 * MS), None);
    c.progress(false, START + 9000 * MS);
    assert_eq!(c.on_timer(START + 14_000 * MS - 1), None);
    assert_eq!(c.on_timer(START + 14_000 * MS), Some(Due::End(Cause::Closed)));
}

#[test]
fn close_waits_for_data_that_was_queued_just_before() {
    let mut c = connection();
    c.progress(false, START);
    assert!(c.close(true, START));
    for n in 1..20 {
        let now = START + n * 1000 * MS;
        assert_eq!(c.on_packet(false, now), Arrival::Handle);
        assert_eq!(c.on_timer(now), None);
    }
}

#[test]
fn a_closed_connection_repeats_close_for_a_while() {
    let mut c = connection();
    assert_eq!(c.end(Cause::ProtocolError, START), Some(Cause::ProtocolError));
    assert_eq!(c.end(Cause::Closed, START), None);
    assert_eq!(c.on_packet(false, START + 49 * MS), Arrival::Drop);
    assert_eq!(c.on_packet(false, START + 50 * MS), Arrival::CloseAgain(Reason::ProtocolError));
    assert_eq!(c.on_packet(false, START + 99 * MS), Arrival::Drop);
    assert_eq!(c.on_packet(false, START + 100 * MS), Arrival::CloseAgain(Reason::ProtocolError));
    assert_eq!(c.deadline(), Some(START + 5000 * MS));
    assert_eq!(c.on_timer(START + 5000 * MS), None);
    assert!(c.is_forgotten());
}

#[test]
fn close_and_gone_of_the_peer_end_it_in_silence() {
    let mut c = connection();
    assert_eq!(c.on_close(Reason::Closed), Some(Cause::ClosedByPeer(Reason::Closed)));
    assert!(c.is_forgotten());
    let mut c = connection();
    c.close(false, START);
    assert_eq!(c.on_gone(), Some(Cause::PeerRestarted));
    assert!(c.is_forgotten());
    for cause in [Cause::ClosedByPeer(Reason::Closed), Cause::PeerRestarted, Cause::Replaced, Cause::SocketError] {
        assert_eq!(cause.close(), None);
        let mut c = connection();
        assert_eq!(c.end(cause, START), Some(cause));
        assert!(c.is_forgotten());
    }
}

#[test]
fn both_sides_close_at_the_same_time() {
    let mut c = connection();
    c.end(Cause::Closed, START);
    // The end was told already, and the CLOSE of the peer draws no answer.
    let mut same = c;
    assert_eq!(c.on_packet(true, START + 1000 * MS), Arrival::Drop);
    assert_eq!(same.on_close(Reason::Closed), None);
    assert_eq!(c, same);
    assert_eq!(c.on_packet(false, START + 1000 * MS), Arrival::Unknown);
}

/// Both CLOSE packets cross on the way, and each arrives long after the pause of 50 ms.
#[test]
fn close_packets_that_cross_draw_no_answer() {
    let mut sides = [connection(), connection()];
    for s in &mut sides {
        s.end(Cause::Closed, START);
    }
    for s in &mut sides {
        assert_eq!(s.on_packet(true, START + 60 * MS), Arrival::Drop);
        assert!(s.is_forgotten());
    }
}

proptest! {
    /// Any calls in any order, also with a clock that jumps: the end is told exactly once, and no timer spins.
    #[test]
    fn one_end(calls in prop::collection::vec((0u8..9, 0u64..3_000_000, any::<bool>()), 1..200)) {
        let mut c = connection();
        let (mut now, mut ends) = (START, 0);
        for (call, wait, flag) in calls {
            now += wait;
            let alive = c.is_connected() || c.is_draining();
            let end = match call {
                0 | 1 => { prop_assert_eq!(c.on_packet(flag, now) == Arrival::Handle, alive); None }
                2 => { c.close(wait % 2 == 0, now); None }
                3 => { c.progress(flag, now); None }
                4 => c.drained(now),
                5 => c.on_close(Reason::Closed),
                6 => { c.set_pto(wait / 4); None }
                7 if flag => c.end(Cause::Closed, now),
                _ => match c.on_timer(now) {
                    Some(Due::End(e)) => Some(e),
                    _ => { prop_assert!(c.deadline().is_none_or(|d| d > now)); None }
                },
            };
            ends += end.is_some() as u32;
            prop_assert_eq!(ends == 0, c.is_connected() || c.is_draining());
            prop_assert!(ends <= 1);
        }
    }
}
