//! A network that delivers damaged datagrams, although section A1 of the spec rules it out. The driver of a network card
//! did it: it cut datagrams 8 bytes too short and computed the checksum of UDP afterwards.
//!
//! Without a checksum of its own ScorpioUdp cannot see every damage, so a message may have wrong bytes. What must hold
//! is that nothing panics or hangs, that a connection that ends says why, and that all works again without the damage.

mod network;

use network::{Link, Net, MS, SECOND};
use scorpio_udp_core::connection::Cause;
use scorpio_udp_core::endpoint::{Config, ConnectionId, Event, StreamConfig, StreamEvent};
use scorpio_udp_core::session::Ended;
use scorpio_udp_core::stream::End;
use scorpio_udp_core::wire::{Qos, Reason};
use std::collections::BTreeMap;
use std::sync::Arc;

const MODES: [Qos; 5] =
    [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly];

fn message(n: usize, size: usize) -> Vec<u8> {
    (0..size).map(|i| (i * 31 + n) as u8).collect()
}

/// Two programs that connect again whenever the connection ended, and send on a stream of each mode.
struct Pair {
    net: Net,
    ids: [Option<ConnectionId>; 2],
    dials: bool,
    /// Streams that side 0 can send on, and those that side 1 reads.
    open: [Vec<u16>; 2],
    causes: BTreeMap<String, usize>,
    got: Vec<(u16, Vec<u8>)>,
}

impl Pair {
    fn new(seed: u64, config: &Config) -> Pair {
        let net = Net::new(seed, 2, config);
        Pair { net, ids: [None; 2], dials: false, open: [vec![], vec![]], causes: BTreeMap::new(), got: vec![] }
    }

    fn react(&mut self) {
        if self.ids[0].is_none() && !self.dials {
            self.net.connect(0, 1);
            self.dials = true;
        }
        self.net.settle();
        for i in 0..2 {
            for event in std::mem::take(&mut self.net.events[i]) {
                self.on_event(i, event);
            }
        }
        if let Some(id) = self.ids[1] {
            for &number in &self.open[1] {
                while let Some(m) = self.net.side[1].recv(self.net.now, id, number) {
                    self.got.push((number, m));
                }
            }
        }
    }

    fn on_event(&mut self, i: usize, event: Event<u8>) {
        let now = self.net.now;
        match event {
            Event::Connected { connection, .. } => {
                self.net.side[i].take(connection);
                self.ids[i] = Some(connection);
                self.open[i].clear();
                if i == 0 {
                    self.dials = false;
                    for (n, qos) in MODES.into_iter().enumerate() {
                        let _ = self.net.side[0].open(now, connection, n as u16, qos, &StreamConfig::default());
                    }
                }
            }
            Event::ConnectFailed { .. } => self.dials = false,
            Event::Ended { connection, cause } => {
                *self.causes.entry(format!("{cause:?}")).or_default() += 1;
                self.net.side[i].release(now, connection);
                if self.ids[i] == Some(connection) {
                    self.ids[i] = None;
                    self.open[i].clear();
                }
            }
            Event::Stream { connection, stream, event } if self.ids[i] == Some(connection) => match event {
                StreamEvent::Asked { .. } if i == 1 => {
                    if self.net.side[1].accept(now, connection, stream, &StreamConfig::default()).is_ok() {
                        self.open[1].push(stream);
                    }
                }
                StreamEvent::Opened if i == 0 => self.open[0].push(stream),
                StreamEvent::Ended { end, .. } => {
                    self.open[i].retain(|n| *n != stream);
                    if i == 0 && end == Ended::Stream(End::Timeout) {
                        // Damage can turn an OPEN into another valid frame. Its packet is acknowledged, so nobody
                        // sends it again, and the number is of no use until there is a new connection.
                        self.net.side[0].abort(now, connection);
                    } else if i == 0 {
                        let qos = MODES[usize::from(stream)];
                        let _ = self.net.side[0].open(now, connection, stream, qos, &StreamConfig::default());
                    }
                }
                _ => {}
            },
            Event::Stream { .. } => {}
        }
    }

    fn send(&mut self, m: Vec<u8>) {
        let Some(id) = self.ids[0] else { return };
        let m = Arc::new(m);
        for &number in &self.open[0] {
            let _ = self.net.side[0].send(self.net.now, id, number, Arc::clone(&m));
        }
    }

    /// Sends a message of `size` bytes every 20 ms.
    fn talk(&mut self, time: u64, mut size: impl FnMut(&mut Net) -> usize) {
        let end = self.net.now + time;
        for n in 0.. {
            if self.net.now >= end {
                return;
            }
            let size = size(&mut self.net);
            self.send(message(n, size));
            let next = (self.net.now + 20 * MS).min(end);
            loop {
                self.react();
                if !self.net.step(next) {
                    break;
                }
            }
        }
    }

    /// On a good link every mode has to deliver whole messages again.
    fn check_that_all_works(&mut self, seed: u64) {
        self.net.link = Link::GOOD;
        self.talk(50 * SECOND, |_| 3000);
        self.got.clear();
        self.talk(2 * SECOND, |_| 3000);
        // A fragment whose stream number was damaged is acknowledged and never sent again, so a reliable stream can wait
        // for it for ever. Neither side can see that, only the programs can. A new connection has to help.
        if (0..MODES.len() as u16).any(|number| self.got.iter().all(|(n, _)| *n != number)) {
            if let Some(id) = self.ids[0] {
                self.net.side[0].abort(self.net.now, id);
            }
        }
        self.talk(10 * SECOND, |_| 3000);
        self.got.clear();
        self.talk(2 * SECOND, |_| 3000);
        for number in 0..MODES.len() as u16 {
            let good = self.got.iter().filter(|(n, m)| *n == number && *m == message(usize::from(m[0]), 3000)).count();
            assert!(good > 50, "seed {seed}: {good} of 100 messages on stream {number}, ended {:?}", self.causes);
        }
        let all = self.got.len();
        let whole = self.got.iter().filter(|(_, m)| *m == message(usize::from(m[0]), 3000)).count();
        assert_eq!(whole, all, "seed {seed}: wrong bytes on a good link");
    }
}

#[test]
fn a_link_that_damages_datagrams_works_again_afterwards() {
    let mut causes = BTreeMap::<String, usize>::new();
    for seed in 0..60 {
        let mut pair = Pair::new(seed, &Config::default());
        pair.net.link = Link { damage: [1, 10, 50][seed as usize % 3], ..Link::GOOD };
        pair.talk(20 * SECOND, |net| net.dice.below(6000) as usize);
        pair.check_that_all_works(seed);
        for (cause, n) in pair.causes {
            *causes.entry(cause).or_default() += n;
        }
    }
    // It says that the peer broke the protocol, not only that the connection was lost.
    assert!(causes.contains_key(&format!("{:?}", Cause::ProtocolError)), "{causes:?}");
    assert!(causes.contains_key(&format!("{:?}", Cause::ClosedByPeer(Reason::ProtocolError))), "{causes:?}");
}

#[test]
fn a_driver_that_cuts_full_datagrams_8_bytes_short() {
    // Only what fills a datagram is cut, as on the Jetson. Small messages have to arrive all the time.
    let mut pair = Pair::new(1, &Config::default());
    pair.net.cut_full = 8;
    pair.talk(5 * SECOND, |_| 100);
    let small = pair.got.len();
    assert!(small > 1000, "{small} small messages");
    assert!(pair.got.iter().all(|(_, m)| *m == message(usize::from(m[0]), 100)));
    pair.talk(20 * SECOND, |_| 20_000);
    pair.net.cut_full = 0;
    pair.check_that_all_works(1);
}

/// A new connection for each cut packet would cost most of the time, so such a packet only counts as lost.
#[test]
fn a_link_that_cuts_some_datagrams_keeps_the_connection() {
    for seed in 0..6 {
        let mut pair = Pair::new(seed, &Config::default());
        pair.net.link = Link { cut: [1, 5][seed as usize % 2], ..Link::GOOD };
        pair.talk(30 * SECOND, |net| if net.dice.below(2) == 0 { net.dice.below(6000) as usize } else { 100 });
        assert!(pair.causes.is_empty(), "seed {seed}: {:?}", pair.causes);
        for number in 0..MODES.len() as u16 {
            let count = pair.got.iter().filter(|(n, _)| *n == number).count();
            assert!(count > 1200, "seed {seed}: {count} of 1500 messages on stream {number}");
        }
        let cut: u64 = (0..2).map(|i| pair.net.side[i].statistics(pair.ids[i].unwrap()).unwrap().cut).sum();
        assert!(cut > 10, "seed {seed}: {cut} packets were cut");
    }
}
