//! How much gets through links that lose and reorder, and how a sender behaves on a link that is really full.

mod network;

use network::{Link, Net, MS, SECOND};
use scorpio_udp_core::endpoint::{Config, ConnectionId, Event, StreamConfig, StreamEvent};
use scorpio_udp_core::scheduler::Level;
use scorpio_udp_core::wire::{Params, Qos};
use std::sync::Arc;

const BULK: u16 = 1;
const SMALL: u16 = 2;

struct Load {
    /// Size of a large message, and one is sent each `every`.
    size: usize,
    every: u64,
    seconds: u64,
}

#[derive(Debug)]
struct Outcome {
    sent: usize,
    arrived: usize,
    /// Of the large messages that arrived, in milliseconds.
    median: u64,
    small_p99: u64,
    /// Datagrams from side 0, and bytes in them.
    datagrams: usize,
    bytes: usize,
    dropped: u64,
}

fn open(net: &mut Net, (a, b): (ConnectionId, ConnectionId), number: u16, qos: Qos, config: &StreamConfig) {
    net.side[0].open(net.now, a, number, qos, config).unwrap();
    net.until("the peer is asked", 5 * SECOND, |n| {
        n.take(1, |e| {
            matches!(e, Event::Stream { stream, event: StreamEvent::Asked { .. }, .. } if *stream == number)
                .then_some(())
        })
        .is_some()
    });
    net.side[1].accept(net.now, b, number, config).unwrap();
    net.until("it is open", 5 * SECOND, |n| {
        n.take(0, |e| {
            matches!(e, Event::Stream { stream, event: StreamEvent::Opened, .. } if *stream == number).then_some(())
        })
        .is_some()
    });
}

fn pair(seed: u64, link: Link, config: &Config) -> (Net, ConnectionId, ConnectionId) {
    let mut net = Net::new(seed, 2, config);
    net.link = link;
    net.connect(0, 1);
    let (a, b) = net.connected(0, 1);
    (net, a, b)
}

/// Large reliable messages next to 700 small ones each second.
fn run(seed: u64, link: Link, load: &Load) -> Outcome {
    run_with(seed, link, load, |_, _| {})
}

/// Calls `each_second` with the number of the second that begins.
fn run_with(seed: u64, link: Link, load: &Load, mut each_second: impl FnMut(&mut Net, u64)) -> Outcome {
    let config = Config { params: Params { max_datagram: 512, ..Config::default().params }, ..Config::default() };
    let (mut net, a, b) = pair(seed, link, &config);
    open(&mut net, (a, b), BULK, Qos::ReliableOrdered, &StreamConfig::default());
    open(&mut net, (a, b), SMALL, Qos::Unreliable, &StreamConfig::default());
    net.log.clear();
    let start = net.now;
    let end = start + load.seconds * SECOND;
    let (mut next_large, mut next_small) = (start, start);
    let mut second = 0;
    let (mut sent, mut large, mut small) = (0, vec![], vec![]);
    while net.now < end {
        if net.now >= start + second * SECOND {
            each_second(&mut net, second);
            second += 1;
        }
        if net.now >= next_large {
            let mut m = vec![1; load.size];
            m[..8].copy_from_slice(&next_large.to_le_bytes());
            sent += usize::from(net.side[0].send(net.now, a, BULK, Arc::new(m)).is_ok());
            next_large += load.every;
        }
        if net.now >= next_small {
            let mut m = vec![2; 60];
            m[..8].copy_from_slice(&next_small.to_le_bytes());
            net.side[0].send(net.now, a, SMALL, Arc::new(m)).unwrap();
            next_small += SECOND / 700;
        }
        net.step(next_large.min(next_small).min(end));
        for (number, times) in [(BULK, &mut large), (SMALL, &mut small)] {
            while let Some(m) = net.side[1].recv(net.now, b, number) {
                times.push(net.now - u64::from_le_bytes(m[..8].try_into().unwrap()));
            }
        }
        net.events.iter_mut().for_each(|e| e.clear());
    }
    large.sort();
    small.sort();
    let at = |v: &[u64], percent: usize| v.get(v.len() * percent / 100).map_or(u64::MAX, |t| t / MS);
    let mine = || net.log.iter().filter(|d| d.1 == 0);
    Outcome {
        sent,
        arrived: large.len(),
        median: at(&large, 50),
        small_p99: at(&small, 99),
        datagrams: mine().count(),
        bytes: mine().map(|d| d.3.len()).sum(),
        dropped: net.dropped,
    }
}

const MEGABYTE_PER_SECOND: Load = Load { size: 100_000, every: 100 * MS, seconds: 20 };

/// `more` is the jitter.
fn link(way: u64, more: u64, loss: u64) -> Link {
    Link { loss, way: way * MS, more: more * MS, ..Link::GOOD }
}

/// A link with `speed` kilobytes per second and room for `queue` milliseconds.
fn narrow(speed: u64, queue: u64, loss: u64) -> Link {
    Link { speed: speed * 1000, queue: queue * MS, ..link(20, 0, loss) }
}

/// A single lost packet does not mean that the link is full, and a late packet is not lost.
#[test]
fn loss_and_jitter_do_not_stop_large_messages() {
    let cases = [
        (20, 0, 0, 40),
        (3, 0, 1, 20),
        (20, 0, 1, 90),
        (14, 12, 0, 90),
        (14, 12, 1, 110),
        (20, 0, 5, 120),
        (14, 12, 5, 160),
        (20, 0, 10, 200),
        (50, 0, 2, 250),
        (1, 5, 0, 60),
        (10, 30, 2, 250),
    ];
    for (seed, (way, more, loss, median)) in (1..).zip(cases) {
        let r = run(seed, link(way, more, loss), &MEGABYTE_PER_SECOND);
        let what = format!("{way} ms and up to {more} more, {loss}%: {r:?}");
        assert!(r.sent == 200 && r.arrived >= 195, "{what}");
        assert!(r.median <= median, "{what}");
        // 20 MB of large messages and 0.84 MB of small ones, both with headers.
        assert!(r.bytes < 23_500_000 * (100 + 2 * loss as usize) / 100, "sent again for nothing: {what}");
    }
}

/// Just enough speed for the load, so a queue comes and goes. Random loss alone must not make the sender slow then.
#[test]
fn loss_near_the_speed_of_the_link() {
    for (speed, queue, loss) in [(1200, 200, 5), (1300, 200, 5), (1500, 50, 3), (1200, 20, 1)] {
        let r = run(1, narrow(speed, queue, loss), &MEGABYTE_PER_SECOND);
        assert!(r.arrived >= 190 && r.median <= 350, "{speed} kB/s, {queue} ms, {loss}%: {r:?}");
    }
}

/// Twice as much as the link can carry. The sender has to slow down, and still use the link.
#[test]
fn a_full_link_is_used_but_not_flooded() {
    for (speed, queue, loss) in [(500, 20, 0), (500, 100, 0), (500, 500, 0), (500, 5, 0), (500, 20, 1)] {
        let r = run(1, narrow(speed, queue, loss), &MEGABYTE_PER_SECOND);
        let what = format!("{speed} kB/s, {queue} ms, {loss}%: {r:?}");
        // What it carries in 20 s is 10 MB.
        assert!(r.arrived >= 60, "{what}");
        assert!(r.bytes < 11_800_000, "{what}");
        assert!(r.dropped < r.datagrams as u64 / 8, "{what}");
        assert!(r.small_p99 <= 20 + queue + 30, "{what}");
    }
}

/// The link gets ten times slower for 10 of 30 seconds.
#[test]
fn follows_a_link_that_changes() {
    let load = Load { seconds: 30, ..MEGABYTE_PER_SECOND };
    let r = run_with(1, narrow(2000, 50, 0), &load, |net, second| {
        net.link.speed = if (10..20).contains(&second) { 200_000 } else { 2_000_000 };
    });
    // 100 messages before and 100 after, and some of those that waited in the buffer.
    assert!(r.arrived >= 220, "{r:?}");
    assert!(r.dropped < 3_000, "{r:?}");
}

/// Best-effort data takes `percent` of what the link carries, next to 100 urgent messages each second. Gives the
/// percentage of urgent messages that got lost, and of datagrams that the link dropped.
fn overload(seed: u64, link: Link, percent: u64) -> (usize, u64) {
    let config = Config { params: Params { max_datagram: 512, ..Config::default().params }, ..Config::default() };
    let (mut net, a, b) = pair(seed, link, &config);
    open(&mut net, (a, b), BULK, Qos::Unreliable, &StreamConfig::default());
    open(&mut net, (a, b), SMALL, Qos::Unreliable, &StreamConfig::default());
    net.side[0].set_level(a, SMALL, Level::High);
    net.log.clear();
    let end = net.now + 30 * SECOND;
    let (mut next_bulk, mut next_small) = (net.now, net.now);
    let (mut sent, mut got) = (0, 0);
    while net.now < end {
        if net.now >= next_bulk {
            let size = 200 + net.dice.below(3000);
            net.side[0].send(net.now, a, BULK, Arc::new(vec![1; size as usize])).unwrap();
            next_bulk += size * SECOND * 100 / (link.speed * percent) * (50 + net.dice.below(101)) / 100;
        }
        if net.now >= next_small {
            net.side[0].send(net.now, a, SMALL, Arc::new(vec![2; 60])).unwrap();
            sent += 1;
            next_small += 5 * MS + net.dice.below(10 * MS);
        }
        net.step(next_bulk.min(next_small).min(end));
        while net.side[1].recv(net.now, b, BULK).is_some() {}
        while net.side[1].recv(net.now, b, SMALL).is_some() {
            got += 1;
        }
        net.events.iter_mut().for_each(|e| e.clear());
    }
    let datagrams = net.log.iter().filter(|d| d.1 == 0).count() as u64;
    ((sent - got) * 100 / sent, net.dropped * 100 / datagrams)
}

/// The link drops without a look at the level, so the sender must not fill it. A queue on the way gives the sign.
#[test]
fn urgent_messages_pass_an_overloaded_link() {
    for (way, queue) in [(20, 20), (20, 50), (20, 200), (50, 20), (100, 50)] {
        for percent in [95, 110, 200] {
            let link = Link { way: way * MS, ..narrow(500, queue, 0) };
            let (urgent, all) = overload(1, link, percent);
            assert!(
                urgent <= 6 && all <= 5,
                "way {way} ms, queue {queue} ms, load {percent}%: {urgent}% and {all}% lost"
            );
        }
    }
}

/// The way gets four times longer. That looks like a queue, but only for some seconds.
#[test]
fn a_longer_way_is_not_a_queue_for_ever() {
    let load = Load { seconds: 40, ..MEGABYTE_PER_SECOND };
    let r = run_with(1, link(5, 0, 3), &load, |net, second| {
        if second == 5 {
            net.link.way = 20 * MS;
        }
    });
    // At most 10 s are slow, and the buffer takes some of that.
    assert!(r.arrived >= 320, "{r:?}");
}

/// The link holds everything back for 3 s and then delivers it in some order. After that a lost packet must not wait
/// for seconds.
#[test]
fn a_stall_is_soon_forgotten() {
    let mut times = vec![];
    for seed in 1..21 {
        let (mut net, a, b) = pair(seed, link(14, 12, 5), &Config::default());
        open(&mut net, (a, b), SMALL, Qos::ReliableOrdered, &StreamConfig::default());
        net.run(SECOND);
        net.stalled = net.now + 3 * SECOND;
        let start = net.stalled;
        while net.now < start + 15 * SECOND {
            let mut m = vec![2; 60];
            m[..8].copy_from_slice(&net.now.to_le_bytes());
            net.side[0].send(net.now, a, SMALL, Arc::new(m)).unwrap();
            let next = net.now + if net.now < start { 30 * MS } else { 333 * MS };
            while net.step(next) {
                while let Some(m) = net.side[1].recv(net.now, b, SMALL) {
                    let sent = u64::from_le_bytes(m[..8].try_into().unwrap());
                    if sent > start {
                        times.push((net.now - sent) / MS);
                    }
                }
            }
        }
    }
    times.sort();
    let p99 = times[times.len() * 99 / 100];
    assert!(p99 < 600, "{p99} ms");
}
