//! Random runs of the whole core: two applications that open, close and reset streams of all modes, send, read slowly,
//! close connections and restart, on a network that loses, repeats, reorders and stops.
//!
//! At the end the network works. Then both sides must agree, and everything that is promised must have arrived. The
//! seed of a failed run is in its message.

mod network;

use network::{Link, Net, MS, SECOND};
use scorpio_udp_core::connection::Cause;
use scorpio_udp_core::endpoint::{Config, ConnectionId, Endpoint, Event, StreamConfig, StreamEvent};
use scorpio_udp_core::scheduler::Level;
use scorpio_udp_core::send::SendError;
use scorpio_udp_core::session::Ended;
use scorpio_udp_core::stream::End;
use scorpio_udp_core::wire::{Qos, Reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const ALL: [Qos; 5] =
    [Qos::Unreliable, Qos::LatestOnly, Qos::ReliableUnordered, Qos::ReliableOrdered, Qos::ReliableLatestOnly];

/// A life of a stream on one side.
#[derive(Debug)]
struct Life {
    side: usize,
    qos: Qos,
    /// Sizes of the messages that `send` accepted.
    sent: Vec<usize>,
    /// Which of them the other side read, in this order.
    read: Vec<usize>,
    end: Option<Ended>,
    /// How many messages the application of the peer has for sure.
    confirmed: usize,
    /// Which life on the other side read them, or was read here.
    partner: Option<usize>,
}

#[derive(Default)]
struct App {
    connection: Option<ConnectionId>,
    closing: bool,
    /// Number to life.
    open: BTreeMap<u16, usize>,
    asked: BTreeMap<u16, Qos>,
    opening: BTreeMap<u16, Qos>,
    dials: bool,
}

struct World {
    net: Net,
    app: [App; 2],
    lives: Vec<Life>,
    ends: BTreeMap<String, u64>,
    slow: bool,
}

const HEADER: usize = 8;

fn message(life: usize, n: usize, size: usize) -> Vec<u8> {
    let mut m = (life as u32).to_le_bytes().to_vec();
    m.extend((n as u32).to_le_bytes());
    m.extend((0..size).map(|i| (i * 31 + n * 7 + life) as u8));
    m
}

impl World {
    fn new(seed: u64, config: &Config) -> Self {
        World {
            net: Net::new(seed, 2, config),
            app: [App::default(), App::default()],
            lives: vec![],
            ends: BTreeMap::new(),
            slow: false,
        }
    }

    fn below(&mut self, n: u64) -> u64 {
        self.net.dice.below(n)
    }

    fn read(&mut self, i: usize, id: ConnectionId, number: u16, me: usize) -> bool {
        let Some(m) = self.net.side[i].recv(self.net.now, id, number) else { return false };
        let word = |at: usize| u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) as usize;
        let (life, n) = (word(0), word(4));
        let size = m.len() - HEADER;
        assert_eq!(m, message(life, n, size), "the content is wrong");
        assert_eq!(self.lives[life].side, 1 - i, "from the wrong side");
        assert_eq!(self.lives[life].sent[n], size);
        assert_eq!(self.lives[life].qos, self.lives[me].qos);
        for (a, b) in [(life, me), (me, life)] {
            assert!(self.lives[a].partner.is_none_or(|p| p == b), "two lives are mixed");
            self.lives[a].partner = Some(b);
        }
        let l = &mut self.lives[life];
        assert!(!l.read.contains(&n), "twice: {:?}", l.qos);
        match l.qos {
            Qos::ReliableOrdered => assert_eq!(n, l.read.len(), "a gap"),
            Qos::LatestOnly | Qos::ReliableLatestOnly => assert!(l.read.last().is_none_or(|x| *x < n), "old after new"),
            _ => {}
        }
        l.read.push(n);
        true
    }

    fn begin(&mut self, i: usize, number: u16, qos: Qos) {
        self.lives.push(Life { side: i, qos, sent: vec![], read: vec![], end: None, confirmed: 0, partner: None });
        let old = self.app[i].open.insert(number, self.lives.len() - 1);
        assert_eq!(old, None);
    }

    fn events(&mut self) {
        self.net.settle();
        for i in 0..2 {
            for e in std::mem::take(&mut self.net.events[i]) {
                match e {
                    Event::Connected { connection, .. } => {
                        self.net.side[i].take(connection);
                        let old = self.app[i].connection.replace(connection);
                        assert!(old.is_none() || old == Some(connection), "two connections at once");
                        self.app[i].dials = false;
                    }
                    Event::ConnectFailed { .. } => self.app[i].dials = false,
                    Event::Ended { connection, cause } => {
                        assert_eq!(self.app[i].connection, Some(connection));
                        assert!(self.app[i].open.is_empty() && self.app[i].opening.is_empty(), "a stream is left");
                        assert_ne!(cause, Cause::ProtocolError);
                        assert_ne!(cause, Cause::ClosedByPeer(Reason::ProtocolError));
                        self.net.side[i].release(self.net.now, connection);
                        self.app[i] = App::default();
                        *self.ends.entry(format!("{cause:?}")).or_default() += 1;
                    }
                    Event::Stream { connection, stream, event } => {
                        assert_eq!(self.app[i].connection, Some(connection));
                        self.stream_event(i, connection, stream, event);
                    }
                }
            }
        }
    }

    fn stream_event(&mut self, i: usize, id: ConnectionId, number: u16, event: StreamEvent) {
        match event {
            StreamEvent::Asked { qos } => {
                assert!(!self.app[i].open.contains_key(&number));
                assert_eq!(self.app[i].asked.insert(number, qos), None);
            }
            StreamEvent::Withdrawn => assert!(self.app[i].asked.remove(&number).is_some()),
            StreamEvent::Opened => {
                let qos = self.app[i].opening.remove(&number).unwrap();
                self.begin(i, number, qos);
            }
            StreamEvent::PeerCloses | StreamEvent::Readable | StreamEvent::Writable => {
                assert!(self.app[i].open.contains_key(&number));
            }
            StreamEvent::Ended { end, unconfirmed } => {
                let bad =
                    [End::ProtocolError, End::PeerReset(Reason::ProtocolError), End::Refused(Reason::ProtocolError)];
                assert!(!bad.iter().any(|b| end == Ended::Stream(*b)), "{end:?}");
                *self.ends.entry(format!("{end:?}")).or_default() += 1;
                let Some(life) = self.app[i].open.remove(&number) else {
                    assert!(self.app[i].opening.remove(&number).is_some());
                    return;
                };
                while self.read(i, id, number, life) {}
                self.lives[life].end = Some(end);
                if reliable(self.lives[life].qos) && end == Ended::Stream(End::Closed) {
                    assert_eq!(unconfirmed, 0);
                }
                self.lives[life].confirmed = self.lives[life].sent.len() - unconfirmed;
            }
        }
    }

    fn stream_config(&mut self) -> StreamConfig {
        StreamConfig {
            window: [1, 5, 64, 4096][self.below(4) as usize],
            depth: 1 + self.below(5) as u16,
            buffer: [1, 16, 4096][self.below(3) as usize],
            unsent: [1, 10, u32::MAX][self.below(3) as usize],
            level: [Level::High, Level::Normal, Level::Low][self.below(3) as usize],
            rate: core::num::NonZeroU64::new(if self.below(8) == 0 { 20_000 } else { 0 }),
            reassembly_timeout: 500 * MS,
        }
    }

    /// The application of side `i` does something.
    fn act(&mut self, i: usize) {
        let now = self.net.now;
        let Some(id) = self.app[i].connection else {
            if !self.app[i].dials && self.below(3) == 0 {
                self.app[i].dials = true;
                self.net.connect(i, 1 - i as u8);
            }
            return;
        };
        let number = self.below(6) as u16;
        let life = self.app[i].open.get(&number).copied();
        match self.below(100) {
            0..=14 if life.is_none() && !self.app[i].opening.contains_key(&number) => {
                let asked = self.app[i].asked.get(&number).copied();
                let qos = asked.filter(|_| self.net.dice.below(5) > 0).unwrap_or(ALL[self.net.dice.below(5) as usize]);
                let config = self.stream_config();
                if self.net.side[i].open(now, id, number, qos, &config).is_ok() {
                    self.app[i].asked.remove(&number);
                    self.app[i].opening.insert(number, qos);
                } else {
                    assert!(self.app[i].closing);
                }
            }
            15..=34 => {
                if let Some(qos) = self.app[i].asked.get(&number).copied() {
                    let config = self.stream_config();
                    if self.below(5) == 0 {
                        self.net.side[i].refuse(now, id, number, Reason::Refused);
                        self.app[i].asked.remove(&number);
                    } else if self.net.side[i].accept(now, id, number, &config).is_ok() {
                        self.app[i].asked.remove(&number);
                        self.begin(i, number, qos);
                    } else {
                        assert!(self.app[i].closing);
                    }
                }
            }
            35..=74 => {
                if let Some(life) = life {
                    for _ in 0..1 + self.below(4) {
                        let size = if self.below(4) == 0 { self.below(6000) } else { self.below(100) } as usize;
                        let n = self.lives[life].sent.len();
                        match self.net.side[i].send(now, id, number, Arc::new(message(life, n, size))) {
                            Ok(()) => self.lives[life].sent.push(size),
                            Err((e, back)) => {
                                assert_eq!(*back, message(life, n, size));
                                assert!(e != SendError::Full || lossless(self.lives[life].qos));
                            }
                        }
                    }
                }
            }
            75..=93 => {
                if let Some(life) = life {
                    let most = if self.slow { 1 } else { 100 };
                    for _ in 0..most {
                        if !self.read(i, id, number, life) {
                            break;
                        }
                    }
                }
            }
            94 | 95 if life.is_some() => self.net.side[i].close_stream(now, id, number),
            96 => self.net.side[i].reset_stream(now, id, number),
            97 if self.below(20) == 0 => {
                self.app[i].closing = true;
                self.net.side[i].close(now, id);
            }
            98 if self.below(60) == 0 => self.net.side[i].abort(now, id),
            98 => {
                let rate = [0, 5_000, 50_000][self.below(3) as usize];
                self.net.side[i].set_rate(now, id, number, core::num::NonZeroU64::new(rate));
            }
            99 => {
                let level = [Level::High, Level::Normal, Level::Low][self.below(3) as usize];
                self.net.side[i].set_level(id, number, level);
            }
            _ => {}
        }
    }

    fn restart(&mut self, i: usize, config: &Config) {
        self.events();
        // What arrived was promised to the peer, so the application takes it first.
        if let Some(id) = self.app[i].connection {
            for (number, life) in self.app[i].open.clone() {
                while self.read(i, id, number, life) {}
            }
        }
        self.net.side[i] = Endpoint::new(config).unwrap();
        self.app[i] = App::default();
    }

    fn run(&mut self, time: u64, active: bool) {
        let end = self.net.now + time;
        while self.net.now < end {
            let pause = self.net.now + 1 + self.below(15 * MS);
            while self.net.step(pause.min(end)) {
                self.events();
            }
            for i in 0..2 {
                if self.net.asleep[i] > self.net.now {
                    continue;
                }
                if active {
                    self.act(i);
                } else if let Some(id) = self.app[i].connection {
                    for (number, life) in self.app[i].open.clone() {
                        while self.read(i, id, number, life) {}
                    }
                }
            }
            self.events();
        }
    }

    /// Everything that a reliable stream accepted was read, except what a newer message replaced.
    fn complete(&self, life: usize) {
        let l = &self.lives[life];
        let read: BTreeSet<_> = l.read.iter().collect();
        match l.qos {
            Qos::ReliableOrdered | Qos::ReliableUnordered => assert_eq!(read.len(), l.sent.len(), "{life}: {l:?}"),
            Qos::ReliableLatestOnly if !l.sent.is_empty() => {
                assert_eq!(l.read.last(), Some(&(l.sent.len() - 1)), "{life}: {l:?}")
            }
            _ => {}
        }
    }

    fn check(&self) {
        for (n, l) in self.lives.iter().enumerate() {
            if lossless(l.qos) {
                assert!(l.confirmed <= l.read.len(), "confirmed too much: {l:?}");
            }
            if l.end == Some(Ended::Stream(End::Closed)) {
                self.complete(n);
                if let Some(p) = l.partner {
                    self.complete(p);
                }
            }
        }
        assert_eq!(self.app[0].connection.is_some(), self.app[1].connection.is_some(), "one side is connected");
        for i in 0..2 {
            for (number, life) in &self.app[i].open {
                assert!(self.app[1 - i].open.contains_key(number), "stream {number} is open on side {i} only");
                self.complete(*life);
            }
            for number in self.app[i].opening.keys() {
                assert!(self.app[1 - i].asked.contains_key(number), "the open of {number} hangs");
            }
        }
    }
}

fn lossless(qos: Qos) -> bool {
    matches!(qos, Qos::ReliableOrdered | Qos::ReliableUnordered)
}

fn reliable(qos: Qos) -> bool {
    !matches!(qos, Qos::Unreliable | Qos::LatestOnly)
}

/// Links like Ethernet, a bad one, a very bad one, and the radio.
const LINKS: [Link; 4] = [
    Link { loss: 0, twice: 0, way: MS / 2, more: 0, speed: 0, queue: u64::MAX, damage: 0 },
    Link { loss: 10, twice: 5, way: 10 * MS, more: 20 * MS, speed: 0, queue: u64::MAX, damage: 0 },
    Link { loss: 40, twice: 20, way: 20 * MS, more: 100 * MS, speed: 0, queue: u64::MAX, damage: 0 },
    Link { loss: 5, twice: 0, way: 100 * MS, more: 0, speed: 20_000, queue: u64::MAX, damage: 0 },
];

fn config(link: usize) -> Config {
    let mut config = Config::default();
    if link == 3 {
        config.params.max_datagram = 114;
        config.params.max_ack_delay_ms = 500;
        config.params.idle_timeout_ms = 30_000;
        config.open_timeout = 30 * SECOND;
        config.close_timeout = 30 * SECOND;
        config.initial_rtt = SECOND;
        config.max_rate = core::num::NonZeroU64::new(19_000);
    }
    config
}

fn run(seed: u64, link: usize) -> BTreeMap<String, u64> {
    let config = config(link);
    let mut w = World::new(seed, &config);
    w.net.link = LINKS[link];
    w.slow = seed.is_multiple_of(2);
    if link != 3 && w.below(2) == 0 {
        // The peer is configured in another way.
        let mut other = config;
        other.params.max_datagram = [64, 114, 1200, 1472][w.below(4) as usize];
        other.params.idle_timeout_ms = [1000, 5000, 30_000][w.below(3) as usize];
        other.params.max_ack_delay_ms = [0, 25, 200][w.below(3) as usize];
        w.net.side[1] = Endpoint::new(&other).unwrap();
    }
    for _ in 0..4 {
        w.run(3 * SECOND, true);
        match w.below(8) {
            0 => {
                let i = w.below(2) as usize;
                w.restart(i, &config);
            }
            1 => {
                // An outage, sometimes longer than the idle timeout.
                w.net.link.loss = 100;
                let time = 1 + w.below(7);
                w.run(time * SECOND, true);
                w.net.link = LINKS[link];
            }
            2 | 3 => {
                // A program that stands still, sometimes longer than the idle timeout.
                let i = w.below(2) as usize;
                w.net.asleep[i] = w.net.now + (1 + w.below(700)) * 10 * MS;
            }
            _ => {}
        }
    }
    w.net.link = Link { loss: 0, twice: 0, ..LINKS[link] };
    w.run(if link == 3 { 100 } else { 30 } * SECOND, false);
    w.check();
    w.ends
}

fn runs(from: u64, count: u64) {
    let mut ends = BTreeMap::<String, u64>::new();
    for link in 0..LINKS.len() {
        for seed in from..from + count {
            let r = std::panic::catch_unwind(|| run(seed, link)).unwrap_or_else(|_| panic!("seed {seed}, link {link}"));
            for (end, n) in r {
                *ends.entry(end).or_default() += n;
            }
        }
    }
    println!("{ends:#?}");
    for end in ["Closed", "PeerRestarted", "Replaced", "IdleTimeout", "Stream(Closed)", "Stream(QosMismatch)"] {
        assert!(ends.contains_key(end), "never seen: {end}");
    }
}

#[test]
fn an_open_that_follows_a_cancelled_one() {
    // Found by the runs below: the second open had a smaller window, and late fragments kept to the first.
    // It is not enough to remember the window until the stream opens, the first seed shows that.
    run(300_139, 2);
    run(867, 2);
}

#[test]
fn some_runs() {
    runs(1, 25);
}

#[test]
#[ignore = "thousands of runs, for release mode"]
fn many_runs() {
    let runs_per_thread = std::env::var("RUNS").map_or(250, |n| n.parse().unwrap());
    std::thread::scope(|s| {
        for t in 0..4 {
            s.spawn(move || runs(1 + t * 100_000, runs_per_thread));
        }
    });
}
