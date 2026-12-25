//! Two or more endpoints on a network in memory. Time only moves when nothing is left to do, so a run is always the same
//! for the same seed.
#![allow(dead_code)]

use scorpio_udp_core::endpoint::{Config, ConnectionId, Endpoint, Event, Random};
use std::collections::BTreeMap;

pub const MS: u64 = 1000;
pub const SECOND: u64 = 1_000_000;

pub struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }

    /// Cuts up to 16 bytes off, changes a bit, or appends up to 16 bytes.
    pub fn damage(&mut self, mut bytes: Vec<u8>) -> Vec<u8> {
        let n = 1 + self.below(16) as usize;
        match self.below(3) {
            0 => bytes.truncate(bytes.len().saturating_sub(n)),
            1 if !bytes.is_empty() => {
                let at = self.below(bytes.len() as u64) as usize;
                bytes[at] ^= 1 << self.below(8);
            }
            _ => bytes.extend((0..n).map(|_| self.next() as u8)),
        }
        bytes
    }

    pub fn random(&mut self) -> Random {
        Random { tag: (self.next() >> 32) as u32 | 1, nonce: self.next() | 1 }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Link {
    /// Percent of datagrams that are lost, and that come twice.
    pub loss: u64,
    pub twice: u64,
    /// Shortest way, and how much longer it can take.
    pub way: u64,
    pub more: u64,
    /// Bytes per second, 0 for no limit.
    pub speed: u64,
    /// With a limit: how long a datagram waits at most before its turn. One that had to wait longer is lost.
    pub queue: u64,
    /// Percent of datagrams that arrive damaged, as after a network card or driver with a fault. A checksum of UDP does
    /// not notice it when the card computes the checksum afterwards.
    pub damage: u64,
    /// The same, but these only lack their last 8 bytes.
    pub cut: u64,
}

impl Link {
    pub const GOOD: Link =
        Link { loss: 0, twice: 0, way: 5 * MS, more: 0, speed: 0, queue: u64::MAX, damage: 0, cut: 0 };
}

pub struct Net {
    pub now: u64,
    pub side: Vec<Endpoint<u8>>,
    pub link: Link,
    pub dice: Dice,
    way: BTreeMap<(u64, u64), (u8, u8, Vec<u8>)>,
    count: u64,
    free_at: BTreeMap<(u8, u8), u64>,
    /// What each side reported and nobody looked at yet.
    pub events: Vec<Vec<Event<u8>>>,
    /// Every datagram: when, from, to, content.
    pub log: Vec<(u64, u8, u8, Vec<u8>)>,
    /// How often the clock moved.
    pub steps: u64,
    /// Until then the link holds everything back.
    pub stalled: u64,
    /// Until then a side does nothing, as when its program is stopped or gets no processor time. What arrives waits.
    pub asleep: Vec<u64>,
    /// Datagrams that found the queue full.
    pub dropped: u64,
    /// So many bytes are cut off from datagrams of more than 1000 bytes.
    pub cut_full: usize,
}

impl Net {
    pub fn new(seed: u64, sides: usize, config: &Config) -> Self {
        let mut net = Net {
            now: 1,
            side: (0..sides).map(|_| Endpoint::new(config).unwrap()).collect(),
            link: Link::GOOD,
            dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            way: BTreeMap::new(),
            count: 0,
            free_at: BTreeMap::new(),
            events: vec![vec![]; sides],
            log: vec![],
            steps: 0,
            stalled: 0,
            asleep: vec![0; sides],
            dropped: 0,
            cut_full: 0,
        };
        for _ in 0..10 {
            net.dice.next();
        }
        net
    }

    /// A datagram starts its way.
    pub fn put(&mut self, from: u8, to: u8, mut bytes: Vec<u8>) {
        self.log.push((self.now, from, to, bytes.clone()));
        if bytes.len() > 1000 {
            bytes.truncate(bytes.len() - self.cut_full);
        }
        let mut start = self.now.max(self.stalled);
        if let Some(time) = (bytes.len() as u64 * SECOND).checked_div(self.link.speed) {
            let free = self.free_at.entry((from, to)).or_default();
            if free.saturating_sub(start) > self.link.queue {
                self.dropped += 1;
                return;
            }
            start = start.max(*free) + time;
            *free = start;
        }
        if self.dice.below(100) < self.link.loss {
            return;
        }
        let copies = if self.dice.below(100) < self.link.twice { 2 } else { 1 };
        let bytes = if self.link.damage > 0 && self.dice.below(100) < self.link.damage {
            self.dice.damage(bytes)
        } else {
            bytes
        };
        let bytes = if self.link.cut > 0 && self.dice.below(100) < self.link.cut {
            bytes[..bytes.len().saturating_sub(8)].to_vec()
        } else {
            bytes
        };
        for _ in 0..copies {
            self.count += 1;
            let at = start + self.link.way + if self.link.more > 0 { self.dice.below(self.link.more) } else { 0 };
            self.way.insert((at, self.count), (from, to, bytes.clone()));
        }
    }

    /// Takes everything that the sides want to send and tell.
    pub fn settle(&mut self) {
        for i in 0..self.side.len() {
            if self.asleep[i] > self.now {
                continue;
            }
            let mut packets = 0;
            loop {
                let (to, bytes) = self.side[i].transmit(self.now, Vec::new());
                let Some(to) = to else { break };
                self.put(i as u8, to, bytes);
                packets += 1;
                assert!(packets < 100_000, "it never stops to send");
            }
            while let Some(e) = self.side[i].event() {
                self.events[i].push(e);
            }
        }
    }

    /// One step: the next datagram arrives or the next deadline comes. `false` if nothing happens until `end`.
    pub fn step(&mut self, end: u64) -> bool {
        self.settle();
        let mut at = self.way.keys().next().map(|k| k.0);
        for (s, &asleep) in self.side.iter().zip(&self.asleep) {
            if asleep > self.now {
                at = Some(at.map_or(asleep, |a| a.min(asleep)));
            } else if let Some(d) = s.deadline() {
                assert!(d > self.now, "a busy loop: {d} at {}", self.now);
                at = Some(at.map_or(d, |a| a.min(d)));
            }
        }
        let Some(at) = at.filter(|a| *a <= end) else {
            self.now = end;
            return false;
        };
        self.now = at;
        self.steps += 1;
        while let Some(first) = self.way.first_entry() {
            if first.key().0 > at {
                break;
            }
            let (from, to, bytes) = first.remove();
            let wakes = self.asleep.get(to as usize).copied().unwrap_or(0);
            if wakes > self.now {
                self.count += 1;
                self.way.insert((wakes, self.count), (from, to, bytes));
            } else if (to as usize) < self.side.len() {
                let fresh = self.dice.random().tag;
                self.side[to as usize].receive(self.now, from, &bytes, fresh);
            }
        }
        // The order that the crate asks for: first all packets out, then the timers, and only those that are due.
        self.settle();
        for (s, &asleep) in self.side.iter_mut().zip(&self.asleep) {
            if asleep <= self.now && s.deadline().is_some_and(|d| d <= self.now) {
                s.on_timer(self.now);
            }
        }
        true
    }

    pub fn run(&mut self, time: u64) {
        let end = self.now + time;
        while self.step(end) {}
    }

    /// Runs until the condition holds.
    #[track_caller]
    pub fn until(&mut self, what: &str, time: u64, mut done: impl FnMut(&mut Net) -> bool) {
        let end = self.now + time;
        loop {
            self.settle();
            if done(self) {
                return;
            }
            assert!(self.step(end), "never happened: {what}");
        }
    }

    pub fn connect(&mut self, from: usize, to: u8) {
        let random = self.dice.random();
        assert!(self.side[from].connect(self.now, to, random));
    }

    /// Takes the first event for which `f` has an answer.
    pub fn take<T>(&mut self, i: usize, mut f: impl FnMut(&Event<u8>) -> Option<T>) -> Option<T> {
        self.settle();
        let (n, found) = self.events[i].iter().enumerate().find_map(|(n, e)| f(e).map(|x| (n, x)))?;
        self.events[i].remove(n);
        Some(found)
    }

    /// Connects side 0 to side 1. Both take the connection.
    pub fn pair(seed: u64, config: &Config) -> (Net, ConnectionId, ConnectionId) {
        let mut net = Net::new(seed, 2, config);
        net.connect(0, 1);
        let (a, b) = net.connected(0, 1);
        (net, a, b)
    }

    #[track_caller]
    pub fn connected(&mut self, i: usize, k: usize) -> (ConnectionId, ConnectionId) {
        let mut ids = [None; 2];
        self.until("both are connected", 20 * SECOND, |net| {
            for (slot, side) in ids.iter_mut().zip([i, k]) {
                if slot.is_none() {
                    *slot = net.take(side, |e| match e {
                        Event::Connected { connection, .. } => Some(*connection),
                        _ => None,
                    });
                    if let Some(id) = *slot {
                        net.side[side].take(id);
                    }
                }
            }
            ids[0].is_some() && ids[1].is_some()
        });
        (ids[0].unwrap(), ids[1].unwrap())
    }
}
