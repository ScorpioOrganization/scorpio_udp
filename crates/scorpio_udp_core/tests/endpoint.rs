//! The whole core: two sides that see only datagrams and time.

mod network;

use network::{Link, Net, MS, SECOND};
use scorpio_udp_core::connection::Cause;
use scorpio_udp_core::endpoint::{Config, ConnectionId, Event, StreamConfig, StreamEvent};
use scorpio_udp_core::send::SendError;
use scorpio_udp_core::session::Ended;
use scorpio_udp_core::stream::End;
use scorpio_udp_core::wire::{Qos, Reason};
use std::sync::Arc;

const ALL: [Qos; 5] =
    [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly];

fn stream_event(net: &mut Net, i: usize, number: u16) -> Option<StreamEvent> {
    net.take(i, |e| match e {
        Event::Stream { stream, event, .. } if *stream == number => Some(*event),
        _ => None,
    })
}

/// Opens stream `number` from side 0, side 1 accepts.
#[track_caller]
fn open(net: &mut Net, (a, b): (ConnectionId, ConnectionId), number: u16, qos: Qos, config: &StreamConfig) {
    net.side[0].open(net.now, a, number, qos, config).unwrap();
    net.until("the peer is asked", 5 * SECOND, |n| stream_event(n, 1, number) == Some(StreamEvent::Asked { qos }));
    net.side[1].accept(net.now, b, number, config).unwrap();
    net.until("it is open", 5 * SECOND, |n| stream_event(n, 0, number) == Some(StreamEvent::Opened));
    net.run(20 * MS);
}

fn message(n: usize, size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 7 + n) as u8).collect()
}

#[track_caller]
fn receive(net: &mut Net, i: usize, id: ConnectionId, number: u16) -> Vec<u8> {
    let mut got = None;
    net.until("a message arrives", 10 * SECOND, |n| {
        got = n.side[i].recv(n.now, id, number);
        got.is_some()
    });
    got.unwrap()
}

#[test]
fn connects_and_stays_idle() {
    let (mut net, a, b) = Net::pair(1, &Config::default());
    assert_ne!(a.0, 0);
    assert_ne!(b.0, 0);
    let before = net.log.len();
    net.run(10 * SECOND);
    // About one PING with its ACK each second, from one side or both.
    let packets = net.log.len() - before;
    assert!((18..45).contains(&packets), "{packets}");
    assert!(net.events.iter().all(|e| e.is_empty()));
}

#[test]
fn every_mode_delivers_on_a_good_link() {
    let (mut net, a, b) = Net::pair(2, &Config::default());
    for (n, qos) in ALL.into_iter().enumerate() {
        let n = n as u16;
        open(&mut net, (a, b), n, qos, &StreamConfig::default());
        for size in [0, 1, 1183, 1184, 5000] {
            net.side[0].send(net.now, a, n, Arc::new(message(size, size))).unwrap();
            assert_eq!(receive(&mut net, 1, b, n), message(size, size), "{qos:?}");
            net.side[1].send(net.now, b, n, Arc::new(message(size + 1, size))).unwrap();
            assert_eq!(receive(&mut net, 0, a, n), message(size + 1, size), "{qos:?}");
        }
    }
}

#[test]
fn a_large_message_takes_a_few_round_trips() {
    let (mut net, a, b) = Net::pair(3, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    let start = net.now;
    net.side[0].send(net.now, a, 1, Arc::new(message(0, 1_000_000))).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), message(0, 1_000_000));
    assert!(net.now - start < 400 * MS, "{} ms", (net.now - start) / MS);
}

#[test]
fn loss_is_repaired() {
    let (mut net, a, b) = Net::pair(4, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.link = Link { loss: 20, twice: 10, way: 5 * MS, more: 10 * MS, speed: 0, ..Link::GOOD };
    for n in 0..200 {
        net.side[0].send(net.now, a, 1, Arc::new(message(n, 3000))).unwrap();
    }
    for n in 0..200 {
        assert_eq!(receive(&mut net, 1, b, 1), message(n, 3000));
    }
}

#[test]
fn a_slow_reader_stops_the_sender() {
    let (mut net, a, b) = Net::pair(5, &Config::default());
    let config = StreamConfig { window: 8, buffer: 8, ..StreamConfig::default() };
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &config);
    let mut sent = 0;
    for _ in 0..50 {
        while net.side[0].send(net.now, a, 1, Arc::new(message(sent, 10))).is_ok() {
            sent += 1;
        }
        net.run(50 * MS);
    }
    assert_eq!(sent, 16, "8 at the peer and 8 here");
    let full = net.side[0].send(net.now, a, 1, Arc::new(vec![1]));
    assert!(matches!(full, Err((SendError::Full, back)) if *back == [1]));
    net.events[0].clear();
    for n in 0..16 {
        assert_eq!(receive(&mut net, 1, b, 1), message(n, 10));
    }
    net.until("there is room", SECOND, |n| stream_event(n, 0, 1) == Some(StreamEvent::Writable));
    net.side[0].send(net.now, a, 1, Arc::new(vec![2])).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), [2]);
}

#[test]
fn close_delivers_what_was_queued() {
    for (n, qos) in ALL.into_iter().enumerate() {
        let (mut net, a, b) = Net::pair(6 + n as u64, &Config::default());
        open(&mut net, (a, b), 1, qos, &StreamConfig::default());
        let start = net.now;
        for k in 0..10 {
            net.side[0].send(net.now, a, 1, Arc::new(message(k, 2000))).unwrap();
        }
        net.side[0].close_stream(net.now, a, 1);
        assert!(matches!(net.side[0].send(net.now, a, 1, Arc::new(vec![])), Err((SendError::Closed, _))));
        let closed = StreamEvent::Ended { end: Ended::Stream(End::Closed), unconfirmed: 0 };
        net.until("the closing side ends", 5 * SECOND, |n| stream_event(n, 0, 1) == Some(closed));
        net.until("the other side ends", 5 * SECOND, |n| stream_event(n, 1, 1) == Some(closed));
        assert!(net.now - start < 200 * MS, "{qos:?}: {} ms", (net.now - start) / MS);
        // Readable after the end.
        let mut got = vec![];
        while let Some(m) = net.side[1].recv(net.now, b, 1) {
            got.push(m);
        }
        let all: Vec<_> = (0..10).map(|k| message(k, 2000)).collect();
        if matches!(qos, Qos::LatestOnly | Qos::ReliableLatestOnly) {
            assert_eq!(got.last(), all.last(), "{qos:?}");
        } else {
            assert_eq!(got, all, "{qos:?}");
        }
        // The number can be used again.
        open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    }
}

#[test]
fn both_open_the_same_number() {
    let (mut net, a, b) = Net::pair(20, &Config::default());
    let config = StreamConfig::default();
    net.side[0].open(net.now, a, 9, Qos::ReliableOrdered, &config).unwrap();
    net.side[1].open(net.now, b, 9, Qos::ReliableOrdered, &config).unwrap();
    net.until("open here", SECOND, |n| stream_event(n, 0, 9) == Some(StreamEvent::Opened));
    net.until("open there", SECOND, |n| stream_event(n, 1, 9) == Some(StreamEvent::Opened));
    net.side[1].send(net.now, b, 9, Arc::new(vec![4])).unwrap();
    assert_eq!(receive(&mut net, 0, a, 9), [4]);
}

#[test]
fn refuse_and_reset_are_told() {
    let (mut net, a, b) = Net::pair(21, &Config::default());
    let config = StreamConfig::default();
    net.side[0].open(net.now, a, 1, Qos::Unreliable, &config).unwrap();
    net.until("asked", SECOND, |n| stream_event(n, 1, 1).is_some());
    net.side[1].refuse(net.now, b, 1, Reason::Refused);
    let end = StreamEvent::Ended { end: Ended::Stream(End::Refused(Reason::Refused)), unconfirmed: 0 };
    net.until("refused", SECOND, |n| stream_event(n, 0, 1) == Some(end));

    open(&mut net, (a, b), 2, Qos::ReliableOrdered, &config);
    net.link.loss = 100;
    net.side[0].send(net.now, a, 2, Arc::new(vec![1])).unwrap();
    net.settle();
    net.link.loss = 0;
    net.side[1].reset_stream(net.now, b, 2);
    let end = StreamEvent::Ended { end: Ended::Stream(End::PeerReset(Reason::Reset)), unconfirmed: 1 };
    net.until("reset", SECOND, |n| stream_event(n, 0, 2) == Some(end));
}

fn end_of(net: &mut Net, i: usize) -> Option<Cause> {
    net.take(i, |e| match e {
        Event::Ended { cause, .. } => Some(*cause),
        _ => None,
    })
}

#[test]
fn closing_a_connection_delivers_everything_first() {
    let (mut net, a, b) = Net::pair(30, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.link.loss = 20;
    for n in 0..50 {
        net.side[0].send(net.now, a, 1, Arc::new(message(n, 1500))).unwrap();
    }
    net.side[0].close(net.now, a);
    net.until("closed here", 10 * SECOND, |n| end_of(n, 0) == Some(Cause::Closed));
    net.link.loss = 0;
    net.until("closed there", 10 * SECOND, |n| end_of(n, 1).is_some());
    for n in 0..50 {
        assert_eq!(net.side[1].recv(net.now, b, 1), Some(message(n, 1500)));
    }
    net.side[0].release(net.now, a);
    net.side[1].release(net.now, b);
    net.run(30 * SECOND);
    assert_eq!(net.side[0].deadline(), None, "nothing is left");
    assert_eq!(net.side[1].deadline(), None, "nothing is left");
    assert_eq!((net.side[0].connections(), net.side[1].connections()), (0, 0));
}

#[test]
fn abort_and_silence_end_a_connection() {
    let (mut net, a, _) = Net::pair(31, &Config::default());
    net.side[0].abort(net.now, a);
    net.until("here", SECOND, |n| end_of(n, 0) == Some(Cause::Closed));
    net.until("there", SECOND, |n| end_of(n, 1) == Some(Cause::ClosedByPeer(Reason::Closed)));

    let (mut net, a, b) = Net::pair(32, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.link.loss = 100;
    net.side[0].send(net.now, a, 1, Arc::new(vec![1])).unwrap();
    let end = StreamEvent::Ended { end: Ended::Connection(Cause::IdleTimeout), unconfirmed: 1 };
    net.until("the stream ends as well", 6 * SECOND, |n| stream_event(n, 0, 1) == Some(end));
    assert_eq!(end_of(&mut net, 0), Some(Cause::IdleTimeout));
}

#[test]
fn a_restarted_peer_is_noticed_and_replaced() {
    let (mut net, _, _) = Net::pair(33, &Config::default());
    net.side[1] = scorpio_udp_core::endpoint::Endpoint::new(&Config::default()).unwrap();
    let start = net.now;
    net.until("GONE", 3 * SECOND, |n| end_of(n, 0) == Some(Cause::PeerRestarted));
    assert!(net.now - start < 1100 * MS);

    let (mut net, _, _) = Net::pair(34, &Config::default());
    net.side[1] = scorpio_udp_core::endpoint::Endpoint::new(&Config::default()).unwrap();
    net.connect(1, 0);
    let (a, b) = net.connected(0, 1);
    assert_eq!(end_of(&mut net, 0), Some(Cause::Replaced));
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
}

#[test]
fn both_dial_each_other() {
    let mut net = Net::new(35, 2, &Config::default());
    net.connect(0, 1);
    net.connect(1, 0);
    let (a, b) = net.connected(0, 1);
    net.run(10 * SECOND);
    assert!(net.events.iter().all(|e| e.is_empty()), "{:?}", net.events);
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
}

#[test]
fn nobody_answers() {
    let mut net = Net::new(36, 1, &Config::default());
    net.connect(0, 7);
    let mut failed = None;
    net.until("it gives up", 6 * SECOND, |n| {
        failed = n.take(0, |e| match e {
            Event::ConnectFailed { address, reason } => Some((*address, *reason)),
            _ => None,
        });
        failed.is_some()
    });
    assert_eq!(failed, Some((7, None)));
    assert_eq!(net.side[0].deadline(), None);
}

#[test]
fn max_rate_holds() {
    let config = Config { max_rate: core::num::NonZeroU64::new(10_000), ..Config::default() };
    let (mut net, a, b) = Net::pair(37, &config);
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    let (start, first) = (net.now, net.log.len());
    net.side[0].send(net.now, a, 1, Arc::new(message(0, 50_000))).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), message(0, 50_000));
    let bytes: usize = net.log[first..].iter().filter(|p| p.1 == 0).map(|p| p.3.len()).sum();
    let rate = bytes as u64 * SECOND / (net.now - start);
    assert!((8_500..10_500).contains(&rate), "{rate} bytes/s");
}

#[test]
fn max_rate_counts_what_the_link_adds() {
    let mut config = Config { max_rate: core::num::NonZeroU64::new(10_000), overhead: 100, ..Config::default() };
    config.params.max_datagram = 100;
    let (mut net, a, b) = Net::pair(38, &config);
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    let (start, first) = (net.now, net.log.len());
    net.side[0].send(net.now, a, 1, Arc::new(message(0, 20_000))).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), message(0, 20_000));
    let bytes: usize = net.log[first..].iter().filter(|p| p.1 == 0).map(|p| p.3.len() + 100).sum();
    let rate = bytes as u64 * SECOND / (net.now - start);
    assert!((8_500..10_500).contains(&rate), "{rate} bytes/s");
}

#[test]
fn a_message_of_32_megabytes() {
    let (mut net, a, b) = Net::pair(40, &Config::default());
    let config = StreamConfig { window: 30_000, buffer: 60_000, ..StreamConfig::default() };
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &config);
    net.link = Link { loss: 1, twice: 0, way: MS, more: 0, speed: 100_000_000, ..Link::GOOD };
    let start = net.now;
    assert!(net.side[0].send(net.now, a, 1, Arc::new(message(0, 32 << 20))).is_ok());
    net.side[0].send(net.now, a, 1, Arc::new(message(1, 10))).unwrap();
    assert!(receive(&mut net, 1, b, 1) == message(0, 32 << 20));
    assert_eq!(receive(&mut net, 1, b, 1), message(1, 10));
    println!("{} ms, {} packets, {} steps", (net.now - start) / MS, net.log.len(), net.steps);
}

#[test]
fn many_streams_and_an_urgent_message() {
    // A little less than the link, or messages wait in the network, where no priority helps.
    let config = Config { max_rate: core::num::NonZeroU64::new(9_500_000), ..Config::default() };
    let (mut net, a, b) = Net::pair(41, &config);
    let config = StreamConfig::default();
    for n in 0..350 {
        net.side[0].open(net.now, a, n, Qos::ReliableOrdered, &config).unwrap();
        net.side[1].open(net.now, b, n, Qos::ReliableOrdered, &config).unwrap();
    }
    net.run(100 * MS);
    assert!(net.log.len() < 150, "{} packets to open 350 streams", net.log.len());
    net.side[0].set_level(a, 7, scorpio_udp_core::scheduler::Level::High);
    net.link.speed = 10_000_000;
    for n in 0..350 {
        if n != 7 {
            net.side[0].send(net.now, a, n, Arc::new(message(n as usize, 100_000))).unwrap();
        }
    }
    net.run(300 * MS);
    let start = net.now;
    net.side[0].send(net.now, a, 7, Arc::new(vec![7])).unwrap();
    assert_eq!(receive(&mut net, 1, b, 7), [7]);
    println!("{} us", net.now - start);
    assert!(net.now - start < 10 * MS, "{} us", net.now - start);
    for n in 0..350 {
        if n != 7 {
            assert_eq!(receive(&mut net, 1, b, n), message(n as usize, 100_000));
        }
    }
    println!("{} ms for 35 MB at 10 MB/s", (net.now - start) / MS);
}

#[test]
fn garbage_disturbs_nobody() {
    let (mut net, a, b) = Net::pair(42, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    let real: Vec<_> = net.log.iter().filter(|p| p.2 == 1).map(|p| p.3.clone()).collect();
    let packets = net.log.len();
    for n in 0..20_000 {
        let mut bytes = real[net.dice.below(real.len() as u64) as usize].clone();
        // Another first byte or tag, and sometimes something else as well.
        for _ in 0..1 + n % 3 {
            let at = net.dice.below(5) as usize;
            bytes[at] ^= 1 + net.dice.below(255) as u8;
        }
        let len = net.dice.below(bytes.len() as u64 + 1) as usize;
        let cut = if n % 4 == 0 { len } else { bytes.len() };
        // The tag that is right by chance would be a real packet.
        if bytes[1..5] != real[0][1..5] || bytes[0] != 0x1C {
            let from = net.dice.below(3) as u8;
            let fresh = net.dice.random().tag;
            net.side[1].receive(net.now, from, &bytes[..cut], fresh);
        }
    }
    net.events[1].retain(|e| !matches!(e, Event::Connected { .. }));
    net.settle();
    assert!(net.log.len() - packets < 1100, "{} answers", net.log.len() - packets);
    net.side[0].send(net.now, a, 1, Arc::new(vec![1])).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), [1]);
    assert!(net.side[1].dropped() > 10_000);
}

#[test]
fn the_last_message_before_a_pause_is_sent_again_soon() {
    let (mut net, a, b) = Net::pair(50, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    for n in 0..20 {
        net.side[0].send(net.now, a, 1, Arc::new(vec![n])).unwrap();
        assert_eq!(receive(&mut net, 1, b, 1), [n]);
        net.run(50 * MS);
    }
    net.link.loss = 100;
    let start = net.now;
    net.side[0].send(net.now, a, 1, Arc::new(vec![99])).unwrap();
    net.settle();
    net.link.loss = 0;
    // No later packet shows the loss, only the probe timer: a round trip, the longest wait for an ACK, and a bit.
    assert_eq!(receive(&mut net, 1, b, 1), [99]);
    assert!(net.now - start < 100 * MS, "{} ms", (net.now - start) / MS);
}

#[test]
fn acknowledgements_stay_short_when_only_one_side_has_data() {
    let (mut net, a, b) = Net::pair(51, &Config::default());
    open(&mut net, (a, b), 1, Qos::Unreliable, &StreamConfig::default());
    net.link.loss = 20;
    for n in 0..3000 {
        net.side[0].send(net.now, a, 1, Arc::new(message(n, 1000))).unwrap();
        net.run(2 * MS);
        while net.side[1].recv(net.now, b, 1).is_some() {}
    }
    let sizes: Vec<_> = net.log.iter().rev().filter(|p| p.1 == 1).take(500).map(|p| p.3.len()).collect();
    let average = sizes.iter().sum::<usize>() / sizes.len();
    // Every loss leaves a gap of 4 bytes for ever, unless the receiver learns that its ACK arrived.
    assert!(average < 50, "{average} bytes");
}

fn failed(net: &mut Net, i: usize) -> Option<Option<Reason>> {
    net.take(i, |e| match e {
        Event::ConnectFailed { reason, .. } => Some(*reason),
        _ => None,
    })
}

#[test]
fn limits_for_connections_hold() {
    for config in [
        Config { max_connections: 1, ..Config::default() },
        Config { max_waiting_connections: 1, ..Config::default() },
        Config { accept: false, ..Config::default() },
    ] {
        let mut net = Net::new(52, 3, &Config::default());
        net.side[1] = scorpio_udp_core::endpoint::Endpoint::new(&config).unwrap();
        let mut reason = Reason::NotAccepting;
        if config.accept {
            net.connect(0, 1);
            net.run(100 * MS);
            reason = Reason::Busy;
        }
        net.connect(2, 1);
        net.until("it is refused", 6 * SECOND, |n| failed(n, 2) == Some(Some(reason)));
    }
}

#[test]
fn too_many_waiting_streams_are_refused() {
    let config = Config { max_waiting_streams: 3, ..Config::default() };
    let (mut net, a, b) = Net::pair(53, &config);
    for n in 0..5 {
        net.side[0].open(net.now, a, n, Qos::Unreliable, &StreamConfig::default()).unwrap();
    }
    let end = StreamEvent::Ended { end: Ended::Stream(End::Refused(Reason::Busy)), unconfirmed: 0 };
    net.until("one is refused", SECOND, |n| stream_event(n, 0, 3) == Some(end));
    net.until("and the other", SECOND, |n| stream_event(n, 0, 4) == Some(end));
    net.side[1].accept(net.now, b, 0, &StreamConfig::default()).unwrap();
    net.side[0].open(net.now, a, 5, Qos::Unreliable, &StreamConfig::default()).unwrap();
    net.until("there is room again", SECOND, |n| stream_event(n, 1, 5).is_some());
}

#[test]
fn a_connect_while_the_old_connection_closes_waits_for_its_end() {
    let (mut net, a, b) = Net::pair(54, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.side[0].send(net.now, a, 1, Arc::new(message(0, 100_000))).unwrap();
    net.side[0].close(net.now, a);
    net.connect(0, 1);
    net.until("the old one ends", SECOND, |n| end_of(n, 0) == Some(Cause::Closed));
    assert_eq!(net.side[1].recv(net.now, b, 1), Some(message(0, 100_000)));
    let (c, d) = net.connected(0, 1);
    assert!(c != a && d != b);

    // The peer restarts in the meantime and dials first.
    open(&mut net, (c, d), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.side[0].send(net.now, c, 1, Arc::new(message(0, 1_000_000))).unwrap();
    net.side[0].close(net.now, c);
    net.connect(0, 1);
    net.side[1] = scorpio_udp_core::endpoint::Endpoint::new(&Config::default()).unwrap();
    net.connect(1, 0);
    let mut awaited = None;
    net.until("connected", 5 * SECOND, |n| {
        awaited = n.take(0, |e| match e {
            Event::Connected { awaited, .. } => Some(*awaited),
            _ => None,
        });
        awaited.is_some()
    });
    assert_eq!(awaited, Some(true));
    net.run(10 * SECOND);
    assert_eq!(failed(&mut net, 0), None);
}

#[test]
fn a_tag_works_only_from_its_address() {
    let mut net = Net::new(55, 3, &Config::default());
    net.connect(0, 1);
    let (a, b) = net.connected(0, 1);
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    let packets = net.log.len();
    net.side[0].send(net.now, a, 1, Arc::new(vec![1])).unwrap();
    net.link.loss = 100;
    net.settle();
    let stolen = net.log[packets].3.clone();
    net.link.loss = 0;
    net.side[1].receive(net.now, 2, &stolen, 77);
    assert_eq!(net.side[1].recv(net.now, b, 1), None);
    net.settle();
    assert_eq!(net.log.len(), packets + 1, "no answer");
    assert_eq!(receive(&mut net, 1, b, 1), [1]);
}

#[test]
fn a_known_tag_with_nonsense_ends_the_connection() {
    let (mut net, ..) = Net::pair(56, &Config::default());
    let mut bytes = net.log.iter().rev().find(|p| p.2 == 1 && p.3[0] == 0x1C).unwrap().3.clone();
    bytes.truncate(9);
    bytes.push(0xEE);
    net.side[1].receive(net.now, 0, &bytes, 77);
    assert_eq!(end_of(&mut net, 1), Some(Cause::ProtocolError));
    let there = Some(Cause::ClosedByPeer(Reason::ProtocolError));
    net.until("the peer learns it", SECOND, |n| end_of(n, 0) == there);
}

/// Whatever is missing at its end, the message in it arrives, because the packet is not acknowledged.
#[test]
fn a_packet_without_its_end_counts_as_lost() {
    let (mut net, a, b) = Net::pair(58, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.run(SECOND);
    for left in 9..17 {
        net.link.loss = 100;
        let sent = net.log.len();
        net.side[0].send(net.now, a, 1, Arc::new(vec![left as u8; 50])).unwrap();
        net.settle();
        net.link.loss = 0;
        let whole = net.log[sent].3.clone();
        let before = (net.side[1].dropped(), net.side[1].statistics(b).unwrap());
        net.side[1].receive(net.now, 0, &whole[..left], 77);
        let after = (net.side[1].dropped(), net.side[1].statistics(b).unwrap());
        assert_eq!((after.0, after.1.cut), (before.0 + 1, before.1.cut + 1), "{left} bytes left");
        assert_eq!(after.1.received_bytes, before.1.received_bytes + left as u64);
        assert_eq!(after.1.received, before.1.received);
        assert_eq!(receive(&mut net, 1, b, 1), vec![left as u8; 50]);
    }
    assert_eq!((end_of(&mut net, 0), end_of(&mut net, 1)), (None, None));
}

/// A half open record stays too, so the next packet of the peer confirms it.
#[test]
fn a_first_packet_without_its_end_does_not_stop_the_handshake() {
    let mut net = Net::new(59, 2, &Config::default());
    net.connect(0, 1);
    let first = |net: &Net| net.log.iter().find(|p| p.1 == 0 && p.3[0] == 0x1C).map(|p| p.3.clone());
    net.until("the first DATA", SECOND, |n| {
        n.link.loss = if n.log.iter().any(|p| p.1 == 1) { 100 } else { 0 };
        first(n).is_some()
    });
    let whole = first(&net).unwrap();
    net.side[1].receive(net.now, 0, &whole[..9], 77);
    net.link.loss = 0;
    net.connected(0, 1);
    assert!(net.log.iter().all(|p| p.1 == 0 || p.3[0] != 0x1D), "no GONE");
}

#[test]
fn a_large_message_does_not_leave_in_one_burst() {
    let (mut net, a, b) = Net::pair(57, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.side[0].send(net.now, a, 1, Arc::new(message(0, 1_000_000))).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1).len(), 1_000_000);
    let mut most = 0;
    let mut same = (0, 0);
    for p in net.log.iter().filter(|p| p.1 == 0) {
        same = if p.0 == same.0 { (p.0, same.1 + 1) } else { (p.0, 1) };
        most = most.max(same.1);
    }
    assert!((8..=20).contains(&most), "{most} packets at once");
}

#[test]
fn readable_comes_again_after_nothing_was_left() {
    let (mut net, a, b) = Net::pair(58, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    for _ in 0..3 {
        for _ in 0..2 {
            net.side[0].send(net.now, a, 1, Arc::new(vec![1])).unwrap();
            net.run(50 * MS);
        }
        assert_eq!(stream_event(&mut net, 1, 1), Some(StreamEvent::Readable));
        assert_eq!(stream_event(&mut net, 1, 1), None, "only once");
        for _ in 0..2 {
            assert!(net.side[1].recv(net.now, b, 1).is_some());
        }
        assert!(net.side[1].recv(net.now, b, 1).is_none());
    }
}

#[test]
fn gone_is_not_an_amplifier() {
    let mut net = Net::new(59, 1, &Config::default());
    for n in 0..1000u32 {
        let mut bytes = vec![0x1C];
        bytes.extend((n + 1).to_le_bytes());
        bytes.extend([0, 0, 0, 0, 0x01]);
        net.side[0].receive(net.now, (n % 2) as u8 + 1, &bytes, 5);
        net.run(MS);
    }
    let answers = net.log.iter().filter(|p| p.3[0] == 0x1D).count();
    assert!((30..=42).contains(&answers), "{answers} answers, at most one per address in 50 ms");
}

#[test]
fn slow_data_is_no_reason_for_a_timeout() {
    for whole in [false, true] {
        let mut net = Net::new(60, 2, &Config::default());
        // This side does not count the time in which it has data itself, also when only stream_rate holds it back.
        let config = Config { close_timeout: 2 * SECOND, ..Config::default() };
        net.side[0] = scorpio_udp_core::endpoint::Endpoint::new(&config).unwrap();
        net.connect(0, 1);
        let (a, b) = net.connected(0, 1);
        let config = StreamConfig { rate: core::num::NonZeroU64::new(1000), ..StreamConfig::default() };
        open(&mut net, (a, b), 1, Qos::ReliableOrdered, &config);
        for n in 0..4 {
            net.side[0].send(net.now, a, 1, Arc::new(message(n, 4000))).unwrap();
        }
        if whole {
            net.side[0].close(net.now, a);
        } else {
            net.side[0].close_stream(net.now, a, 1);
        }
        let mut end = None;
        net.until("the stream ends", 20 * SECOND, |n| {
            end = stream_event(n, 0, 1);
            end.is_some()
        });
        assert_eq!(end, Some(StreamEvent::Ended { end: Ended::Stream(End::Closed), unconfirmed: 0 }));
        for n in 0..4 {
            assert!(net.side[1].recv(net.now, b, 1) == Some(message(n, 4000)));
        }
    }
}

#[test]
fn a_connection_ends_with_its_last_stream() {
    for idle_timeout_ms in [5000, 60_000] {
        let mut config = Config::default();
        config.params.idle_timeout_ms = idle_timeout_ms;
        let (mut net, a, b) = Net::pair(61, &config);
        open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
        net.side[0].send(net.now, a, 1, Arc::new(message(0, 200_000))).unwrap();
        net.side[0].close(net.now, a);
        net.until("the stream ends", SECOND, |n| matches!(stream_event(n, 0, 1), Some(StreamEvent::Ended { .. })));
        let start = net.now;
        net.until("the connection ends", 10 * SECOND, |n| end_of(n, 0) == Some(Cause::Closed));
        assert!(net.now - start < 100 * MS, "{} ms", (net.now - start) / MS);
    }
}

/// Timers measure what the peer does, so calls that change nothing must not keep them from running out.
#[test]
fn useless_calls_do_not_stop_the_timers() {
    let (mut net, a, _) = Net::pair(62, &Config::default());
    net.side[0].open(net.now, a, 1, Qos::ReliableOrdered, &StreamConfig::default()).unwrap();
    let start = net.now;
    let mut end = None;
    while end.is_none() && net.now - start < 20 * SECOND {
        net.run(SECOND);
        assert!(net.side[0].send(net.now, a, 1, Arc::new(vec![1])).is_err());
        end = stream_event(&mut net, 0, 1);
    }
    assert!(net.now - start < 7 * SECOND, "{end:?}");

    // The peer opened the stream but does not read, so the rest never fits.
    for again in [false, true] {
        let (mut net, a, b) = Net::pair(63, &Config::default());
        open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig { window: 2, ..StreamConfig::default() });
        for _ in 0..6 {
            net.side[0].send(net.now, a, 1, Arc::new(vec![1])).unwrap();
        }
        // The peer closes its side later than this side.
        net.side[1] = scorpio_udp_core::endpoint::Endpoint::new(&Config::default()).unwrap();
        net.link.loss = 100;
        net.side[0].close(net.now, a);
        let start = net.now;
        let mut end = None;
        while end.is_none() && net.now - start < 60 * SECOND {
            net.run(500 * MS);
            if again {
                assert!(net.side[0].send(net.now, a, 1, Arc::new(vec![1])).is_err());
                net.side[0].close_stream(net.now, a, 1);
                net.side[0].refuse(net.now, a, 1, Reason::Busy);
                net.side[0].reset_stream(net.now, a, 2);
            }
            end = end_of(&mut net, 0);
        }
        assert!(net.now - start < 8 * SECOND, "{again} {end:?}");
    }
}

#[test]
fn a_peer_that_never_acknowledges_ends_the_connection() {
    let (mut net, a, _) = Net::pair(64, &Config::default());
    net.run(100 * MS);
    let last = net.log.iter().rev().find(|p| p.2 == 0 && p.3[0] == 0x1C).unwrap().3.clone();
    let mut pn = u32::from_be_bytes(last[5..9].try_into().unwrap());
    net.side[0].open(net.now, a, 1, Qos::Unreliable, &StreamConfig::default()).unwrap();
    let mut end = None;
    for _ in 0..70_000 {
        net.now += 20;
        pn += 1;
        let mut ping = last[..5].to_vec();
        ping.extend(pn.to_be_bytes());
        ping.push(1);
        net.side[0].receive(net.now, 1, &ping, 7);
        while net.side[0].transmit(net.now, Vec::new()).0.is_some() {}
        while let Some(e) = net.side[0].event() {
            if let Event::Ended { cause, .. } = e {
                end = Some(cause);
            }
        }
        if end.is_some() {
            return;
        }
        assert!(net.side[0].deadline().is_some());
    }
    panic!("nothing ended the connection");
}

/// Two connections where the first one needs 12 seconds to close.
fn slow_close(seed: u64) -> (Net, ConnectionId, ConnectionId) {
    let (mut net, a, b) = Net::pair(seed, &Config::default());
    let config = StreamConfig { rate: core::num::NonZeroU64::new(1000), ..StreamConfig::default() };
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &config);
    for n in 0..3 {
        net.side[0].send(net.now, a, 1, Arc::new(message(n, 4000))).unwrap();
    }
    net.side[0].close(net.now, a);
    (net, a, b)
}

#[test]
fn connect_timeout_also_counts_while_the_old_connection_closes() {
    let (mut net, _, _) = slow_close(65);
    let start = net.now;
    net.connect(0, 1);
    net.run(3 * SECOND);
    net.connect(0, 1);
    net.until("it fails", 10 * SECOND, |n| failed(n, 0) == Some(None));
    let time = net.now - start;
    assert!((5 * SECOND..5 * SECOND + 100 * MS).contains(&time), "{time}");
    net.run(20 * SECOND);
    assert_eq!(net.take(0, |e| matches!(e, Event::Connected { .. }).then_some(())), None);
    assert_eq!(failed(&mut net, 0), None);
}

#[test]
fn a_connection_that_both_sides_abort_leaves_nothing() {
    let (mut net, a, b) = Net::pair(66, &Config::default());
    net.side[0].release(net.now, a);
    net.side[1].release(net.now, b);
    net.run(60 * SECOND);
    assert_eq!((net.side[0].connections(), net.side[1].connections()), (0, 0));
}

#[test]
fn a_broken_socket_ends_everything() {
    let (mut net, a, _) = slow_close(67);
    net.side[0].event();
    net.connect(0, 1);
    net.connect(0, 7);
    let packets = net.log.len();
    net.side[0].end_all(net.now, Cause::SocketError);
    assert_eq!(end_of(&mut net, 0), Some(Cause::SocketError));
    assert_eq!(failed(&mut net, 0), Some(None));
    assert_eq!(failed(&mut net, 0), Some(None));
    net.run(10 * SECOND);
    assert!(net.log[packets..].iter().all(|p| p.1 != 0 || p.3[0] != 0x19), "an INIT left");
    assert_eq!(failed(&mut net, 0), None);
    net.side[0].release(net.now, a);
    assert_eq!(net.side[0].connections(), 0);
}

#[test]
fn nobody_new_gets_in_after_stop_accepting() {
    let (mut net, a, b) = Net::pair(68, &Config::default());
    let mut more = Net::new(69, 4, &Config::default());
    std::mem::swap(&mut net.side, &mut more.side);
    net.side.splice(0..2, more.side.drain(0..2));
    net.events.resize(4, vec![]);
    net.asleep.resize(4, 0);
    // The answer to side 2 is on its way, and the first data of side 2 comes too late.
    net.connect(2, 1);
    net.run(6 * MS);
    net.side[1].stop_accepting();
    net.connect(3, 1);
    let mut ended = false;
    net.until("the late one hears of it", SECOND, |n| {
        ended = ended || end_of(n, 2).is_some();
        ended
    });
    net.until("the new one is refused", 6 * SECOND, |n| failed(n, 3) == Some(Some(Reason::NotAccepting)));
    assert_eq!(net.take(1, |e| matches!(e, Event::Connected { .. }).then_some(())), None);
    // The old connection does not notice, and this side can still connect.
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.side[0].send(net.now, a, 1, Arc::new(message(1, 5000))).unwrap();
    assert_eq!(receive(&mut net, 1, b, 1), message(1, 5000));
    net.connect(1, 3);
    net.connected(1, 3);
}

/// Each ACK can cost a look at every packet on the way, and a packet has room for a hundred of them.
#[test]
fn only_the_first_ack_of_a_packet_counts() {
    // The second one confirms a packet that was never sent, which is an error where it counts.
    let ack = |largest: u32| [&[2][..], &largest.to_be_bytes(), &[0, 0, 0, 1, 0]].concat();
    for (acks, end) in [([0, 9999], None), ([9999, 0], Some(Cause::ProtocolError))] {
        let (mut net, ..) = Net::pair(66, &Config::default());
        net.run(100 * MS);
        let last = net.log.iter().rev().find(|p| p.2 == 0 && p.3[0] == 0x1C).unwrap().3.clone();
        let pn = u32::from_be_bytes(last[5..9].try_into().unwrap()) + 1;
        let packet = [&last[..5], &pn.to_be_bytes(), &ack(acks[0]), &ack(acks[1])].concat();
        net.side[0].receive(net.now, 1, &packet, 7);
        assert_eq!(end_of(&mut net, 0), end);
    }
}

#[test]
fn statistics_tell_what_happened_on_the_link() {
    let (mut net, a, b) = Net::pair(31, &Config::default());
    open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
    net.run(SECOND);
    let bytes = |net: &Net, from: u8| net.log.iter().filter(|p| p.1 == from).map(|p| p.3.len() as u64).sum::<u64>();
    let packets = |net: &Net, from: u8| net.log.iter().filter(|p| p.1 == from).count() as u64;
    let read = |net: &Net| (net.side[0].statistics(a).unwrap(), net.side[1].statistics(b).unwrap());
    let (x, y) = read(&net);
    assert_eq!((x.lost, y.lost, x.missing, y.missing), (0, 0, 0, 0), "{x:?} {y:?}");
    assert_eq!((x.sent, y.sent), (y.received, x.received));
    assert_eq!((x.sent_bytes, y.sent_bytes), (y.received_bytes, x.received_bytes));
    let start = (bytes(&net, 0), packets(&net, 0), bytes(&net, 1), packets(&net, 1));

    net.link = Link { loss: 20, twice: 10, way: 20 * MS, ..Link::GOOD };
    for n in 0..300 {
        net.side[0].send(net.now, a, 1, Arc::new(message(n, 3000))).unwrap();
        assert_eq!(receive(&mut net, 1, b, 1), message(n, 3000));
    }
    let (p, q) = read(&net);
    assert_eq!((p.sent - x.sent, p.sent_bytes - x.sent_bytes), (packets(&net, 0) - start.1, bytes(&net, 0) - start.0));
    assert_eq!((q.sent - y.sent, q.sent_bytes - y.sent_bytes), (packets(&net, 1) - start.3, bytes(&net, 1) - start.2));
    let share = |bad: u64, good: u64| bad as f64 / (bad + good) as f64;
    for (what, loss) in [
        ("lost", share(p.lost, p.acknowledged)),
        ("missing", share(q.missing, q.received)),
        ("missing on the way back", share(p.missing, p.received)),
    ] {
        assert!((0.15..0.25).contains(&loss), "{what}: {loss}");
    }
    // Smoothing rounds down, by less than 8 us in all.
    let time = p.round_trip.unwrap() + 7;
    assert!((40 * MS..70 * MS).contains(&time), "{time}");
}

#[test]
fn statistics_live_as_long_as_the_connection_is_held() {
    let (mut net, a, _) = Net::pair(32, &Config::default());
    net.run(SECOND);
    let before = net.side[0].statistics(a).unwrap();
    assert!(before.sent > 0 && before.round_trip.is_some());
    assert_eq!(net.side[0].statistics(ConnectionId(a.0 + 99)), None);
    net.side[0].abort(net.now, a);
    net.settle();
    let after = net.side[0].statistics(a).unwrap();
    assert_eq!(after.sent, before.sent + 1, "the CLOSE");
    assert_eq!(after.round_trip, before.round_trip);
    net.side[0].release(net.now, a);
    net.run(60 * SECOND);
    assert_eq!(net.side[0].statistics(a), None);
}

#[test]
fn a_late_packet_is_not_missing_any_more() {
    // With 30 ms some come so late that they are ignored, because more than 32 gaps came after them.
    for (more, ignored) in [(5 * MS, false), (30 * MS, true)] {
        let (mut net, a, b) = Net::pair(33, &Config::default());
        open(&mut net, (a, b), 1, Qos::ReliableOrdered, &StreamConfig::default());
        net.link = Link { more, ..Link::GOOD };
        let mut most = 0;
        for n in 0..100 {
            net.side[0].send(net.now, a, 1, Arc::new(message(n, 3000))).unwrap();
            net.run(MS);
            most = most.max(net.side[1].statistics(b).unwrap().missing);
        }
        net.link = Link::GOOD;
        net.run(3 * SECOND);
        let (sent, s) = (net.side[0].statistics(a).unwrap().sent, net.side[1].statistics(b).unwrap());
        assert!(most > s.missing, "{most} {s:?}");
        assert_eq!((s.missing > 0, s.received + s.missing), (ignored, sent), "{s:?}");
    }
}
