//! Two addresses that run the real handshake over a network that may lose, repeat, delay and reorder every packet.
//! Every reachable state is visited (spec section 5.2, property P19).
//!
//! Each side calls `connect` at most once per life. Depending on the search, side B restarts once, links time out on one
//! side only, and half open records are forgotten.
//!
//! Bounds: one `connect` per life, one restart. Half open records do not run out while a side connects.
//!
//! Checked in every state:
//! - H1 when the network works from now on, both sides end up on the same connection, if one side dials and the other
//!   one accepts or dials too. Once with every packet on its way lost, and once with all of them arriving first.
//! - H2 without a restart and without any timer, no confirmed connection ever ends.

use scorpio_udp_core::handshake::{Config, Connect, Due, Handshake, Offer, Owner};
use scorpio_udp_core::wire::{Control, Params, Reason};
use std::collections::HashSet;

const PARAMS: Params = Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms: 5000 };
const CONFIG: Config = Config { params: PARAMS, connect_timeout: None, half_open_timeout: 5_000_000 };

/// A side waits for the peer to dial until then, because everything outside `settles` happens at time 0.
const WAIT_ENDS: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Packet {
    Init { tag: u32, nonce: u64 },
    Ok { to: u32, tag: u32, nonce: u64 },
    Reject { to: u32, nonce: u64 },
    Data { tag: u32 },
    Gone { tag: u32 },
}

fn packet(c: Control) -> Packet {
    match c {
        Control::Init { src_tag, nonce, .. } => Packet::Init { tag: src_tag, nonce },
        Control::InitOk { dst_tag, src_tag, nonce, .. } => Packet::Ok { to: dst_tag, tag: src_tag, nonce },
        Control::Reject { dst_tag, nonce, .. } => Packet::Reject { to: dst_tag, nonce },
        Control::Gone { tag } => Packet::Gone { tag },
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Side {
    hs: Handshake,
    called: bool,
    life: u32,
}

impl Side {
    fn connect(&mut self, nonce: u64, now: u64) -> Option<Packet> {
        self.called = true;
        match self.hs.connect(nonce, 10_000_000 + nonce as u32, &CONFIG, now) {
            Connect::Send(c) => Some(packet(c)),
            _ => None,
        }
    }

    /// Returns the answer, and whether a confirmed connection ended.
    fn receive(&mut self, i: usize, accepts: bool, p: Packet, now: u64) -> (Option<Packet>, bool) {
        match p {
            Packet::Init { tag, nonce } => {
                let offer = if accepts { Offer::Yes } else { Offer::No(Reason::NotAccepting) };
                let own = 1_000_000_000 * (i as u32 + 1) + 100_000_000 * self.life + nonce as u32;
                (self.hs.on_init(tag, nonce, PARAMS, offer, own, &CONFIG, now).map(packet), false)
            }
            Packet::Ok { to, tag, nonce } => match self.hs.on_init_ok(to, tag, nonce, PARAMS) {
                Some(c) => (Some(Packet::Data { tag: c.link.peer_tag }), c.replaced.is_some()),
                None => (None, false),
            },
            Packet::Reject { to, nonce } => {
                self.hs.on_reject(to, nonce, Reason::NotAccepting);
                (None, false)
            }
            Packet::Data { tag } => match self.hs.on_data(tag) {
                Owner::Unknown => (Some(Packet::Gone { tag }), false),
                Owner::Link => (None, false),
                Owner::New(c) => (Some(Packet::Data { tag: c.link.peer_tag }), c.replaced.is_some()),
            },
            Packet::Gone { tag } => (None, self.hs.on_gone(tag)),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct World {
    side: [Side; 2],
    /// Everything that each side ever sent.
    net: [Vec<Packet>; 2],
    /// Something happened that can end a connection.
    troubled: bool,
}

struct Search {
    accepts: [bool; 2],
    nonces: [u64; 3],
    restart: bool,
    timers: bool,
}

impl World {
    fn send(&mut self, i: usize, p: Option<Packet>) {
        if let Some(p) = p {
            if let Err(at) = self.net[i].binary_search(&p) {
                self.net[i].insert(at, p);
            }
        }
    }
}

impl Search {
    /// H1. `late`: everything that is on its way arrives before the rest. `high`: the nonces of new attempts are larger
    /// than those of the search, otherwise smaller.
    fn settles(&self, w: &World, late: bool, high: bool) -> Result<(), String> {
        let mut side = w.side.clone();
        let mut fresh = if high { [1_000_000, 2_000_000] } else { [1000, 2000] };
        let give = |side: &mut [Side; 2], from: usize, p: Packet, now: u64| {
            let (mut from, mut p) = (from, Some(p));
            let mut hops = 0;
            while let Some(q) = p {
                from = 1 - from;
                p = side[from].receive(from, self.accepts[from], q, now).0;
                hops += 1;
                assert!(hops < 10, "packets without end");
            }
        };
        if late {
            for (i, sent) in w.net.iter().enumerate() {
                for p in sent {
                    give(&mut side, i, *p, 0);
                }
            }
        }
        for round in 0..150 {
            let now = round * 100_000;
            for i in 0..2 {
                if side[i].called && side[i].hs.link().is_none() && !side[i].hs.is_connecting() {
                    fresh[i] += 1;
                    if let Some(p) = side[i].connect(fresh[i], now) {
                        give(&mut side, i, p, now);
                    }
                }
                if let Some(Due::Send(c)) = side[i].hs.on_timer(&CONFIG, now) {
                    give(&mut side, i, packet(c), now);
                }
                if let Some(l) = side[i].hs.link() {
                    give(&mut side, i, Packet::Data { tag: l.peer_tag }, now);
                }
            }
            let [a, b] = [side[0].hs.link(), side[1].hs.link()];
            if let (Some(a), Some(b)) = (a, b) {
                let same = a.nonce == b.nonce && a.peer_tag == b.own_tag && b.peer_tag == a.own_tag;
                if same && side.iter().all(|s| !s.hs.is_connecting() && s.hs.half_open() == 0) {
                    return Ok(());
                }
            }
        }
        Err(format!("H1 A {:?}\n   B {:?}", side[0].hs, side[1].hs))
    }

    fn run(&self) -> usize {
        let new = Side { hs: Handshake::new(), called: false, life: 0 };
        let start = World { side: [new.clone(), new], net: [vec![], vec![]], troubled: false };
        let mut seen = HashSet::from([start.clone()]);
        let mut todo = vec![(start, Vec::<String>::new())];
        while let Some((w, story)) = todo.pop() {
            let fail = |e: &str, last: &str| -> ! {
                panic!("{e}\naccepts {:?}, nonces {:?}\n{}\n{last}", self.accepts, self.nonces, story.join("\n"))
            };
            if (0..2).any(|i| w.side[i].called && (self.accepts[1 - i] || w.side[1 - i].called)) {
                for (late, high) in [(false, false), (false, true), (true, false), (true, true)] {
                    if let Err(e) = self.settles(&w, late, high) {
                        fail(&e, &format!("then the network works, late packets {late}, high nonces {high}"));
                    }
                }
            }
            let mut next = Vec::new();
            for i in 0..2 {
                let me = ["A", "B"][i];
                let s = &w.side[i];
                if !s.called {
                    let nonce = self.nonces[if i == 1 && s.life > 0 { 2 } else { i }];
                    let mut n = w.clone();
                    let p = n.side[i].connect(nonce, 0);
                    n.send(i, p);
                    next.push((format!("{me} connects with nonce {nonce}"), n));
                }
                if s.hs.deadline() == Some(WAIT_ENDS) && s.hs.is_connecting() {
                    let mut n = w.clone();
                    let Some(Due::Send(c)) = n.side[i].hs.on_timer(&CONFIG, WAIT_ENDS) else {
                        fail("no INIT after the wait", me)
                    };
                    n.send(i, Some(packet(c)));
                    n.troubled = true;
                    next.push((format!("{me} stops waiting"), n));
                }
                if self.timers && s.hs.link().is_some() {
                    let mut n = w.clone();
                    let tag = s.hs.link().unwrap().own_tag;
                    assert!(n.side[i].hs.disconnected(tag));
                    n.troubled = true;
                    next.push((format!("{me} hears nothing for too long"), n));
                }
                if self.timers && s.hs.is_connecting() {
                    let mut n = w.clone();
                    n.side[i].hs.cancel();
                    n.troubled = true;
                    next.push((format!("{me} gives up"), n));
                }
                if self.timers && s.hs.half_open() > 0 && !s.hs.is_connecting() {
                    let mut n = w.clone();
                    n.side[i].hs.on_timer(&CONFIG, CONFIG.half_open_timeout);
                    n.troubled = true;
                    next.push((format!("{me} forgets half open records"), n));
                }
                if self.restart && i == 1 && s.life == 0 {
                    let mut n = w.clone();
                    n.side[1] = Side { hs: Handshake::new(), called: false, life: 1 };
                    n.troubled = true;
                    next.push(("B restarts".into(), n));
                }
                for p in &w.net[1 - i] {
                    let mut n = w.clone();
                    let (answer, ended) = n.side[i].receive(i, self.accepts[i], *p, 0);
                    if ended && !w.troubled {
                        fail("H2 a connection ended", &format!("{me} gets {p:?}"));
                    }
                    n.send(i, answer);
                    next.push((format!("{me} gets {p:?}"), n));
                }
            }
            for (step, n) in next {
                if !seen.contains(&n) {
                    seen.insert(n.clone());
                    let mut s = story.clone();
                    s.push(step);
                    todo.push((n, s));
                }
            }
        }
        seen.len()
    }
}

/// All combinations of who accepts and of the order of the nonces.
fn all(restart: bool, timers: bool) -> usize {
    let orders: &[[u64; 3]] = if restart {
        &[
            [10_001, 10_002, 10_003],
            [10_001, 10_003, 10_002],
            [10_002, 10_001, 10_003],
            [10_002, 10_003, 10_001],
            [10_003, 10_001, 10_002],
            [10_003, 10_002, 10_001],
        ]
    } else {
        &[[10_001, 10_002, 0], [10_002, 10_001, 0]]
    };
    let mut n = 0;
    for accepts in [[true, true], [true, false], [false, true], [false, false]] {
        for &nonces in orders {
            n += Search { accepts, nonces, restart, timers }.run();
        }
    }
    println!("{n} states");
    n
}

#[test]
fn every_state() {
    assert!(all(false, false) > 500);
}

#[test]
fn every_state_with_timeouts() {
    all(false, true);
}

#[test]
#[ignore = "seconds in release mode, slow without"]
fn every_state_with_a_restart() {
    all(true, false);
}

#[test]
#[ignore = "10 seconds in release mode, slow without"]
fn every_state_with_a_restart_and_timeouts() {
    all(true, true);
}
