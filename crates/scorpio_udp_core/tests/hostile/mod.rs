//! An endpoint whose peers send anything: broken datagrams, and valid ones that no correct peer would send. They know
//! the tags, so nothing keeps them out. What they do comes from bytes, so that a fuzzer can look for the worst.
#![allow(dead_code)]

use scorpio_udp_core::connection::Cause;
use scorpio_udp_core::endpoint::{Config, ConnectionId, Endpoint, Event, Random, StreamConfig, StreamEvent};
use scorpio_udp_core::scheduler::Level;
use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::wire::{
    push_ack_pair, AckPair, AckPairs, Control, DataWriter, Frame, Packet, Params, Qos, Reason, StreamFrame,
};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::Arc;

const PEERS: usize = 3;
const MS: u64 = 1000;
const SECOND: u64 = 1_000_000;

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> u8 {
        self.take(1).first().copied().unwrap_or(0)
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        let (now, later) = self.0.split_at(n.min(self.0.len()));
        self.0 = later;
        now
    }

    fn word(&mut self) -> u32 {
        self.take(4).iter().fold(0, |w, b| w << 8 | u32::from(*b))
    }

    /// Mostly a number near `base`, because those are the interesting ones.
    fn near(&mut self, base: u32) -> u32 {
        match self.byte() {
            0..=2 => self.word(),
            b => base.wrapping_add((b as i8 / 4) as u32),
        }
    }

    fn half(&mut self) -> u16 {
        match self.byte() {
            b @ 0..=200 => u16::from(b),
            _ => self.word() as u16,
        }
    }

    fn qos(&mut self) -> Qos {
        Qos::from_byte(self.byte() % 5).unwrap()
    }
}

/// What a peer knows.
#[derive(Default)]
struct Peer {
    own_tag: u32,
    tag: u32,
    nonce: u64,
    pn: u32,
    /// The last packet of the endpoint.
    seen: u32,
    /// Of the endpoint, for each stream.
    epochs: BTreeMap<u16, Epoch>,
}

struct Game {
    side: Endpoint<u8>,
    now: u64,
    count: u32,
    peers: [Peer; PEERS],
    ids: Vec<ConnectionId>,
    ended: BTreeSet<ConnectionId>,
    max_datagram: usize,
    reached: Reached,
}

/// How often a game got far.
#[derive(Debug, Default)]
pub struct Reached {
    pub opened: usize,
    pub readable: usize,
    pub received: usize,
}

impl Game {
    fn fresh(&mut self) -> u32 {
        self.count += 1;
        self.count.wrapping_mul(0x9E37_79B1) | 1
    }

    /// Sends what is there, takes the events and runs the timers, as the driver does. None of it may go on for ever.
    fn settle(&mut self) {
        for _ in 0..2 {
            let mut packets = 0;
            loop {
                let (to, bytes) = self.side.transmit(self.now, Vec::new());
                let Some(to) = to else { break };
                assert!(!bytes.is_empty() && bytes.len() <= self.max_datagram, "{} bytes", bytes.len());
                self.learn(to, &bytes);
                packets += 1;
                assert!(packets < 100_000, "it never stops to send");
            }
            while let Some(event) = self.side.event() {
                self.on_event(event);
            }
            if self.side.deadline().is_none_or(|d| d > self.now) {
                return;
            }
            self.side.on_timer(self.now);
            while let Some(event) = self.side.event() {
                self.on_event(event);
            }
        }
        while self.side.transmit(self.now, Vec::new()).0.is_some() {}
        assert!(self.side.deadline().is_none_or(|d| d > self.now), "a busy loop");
    }

    fn on_event(&mut self, event: Event<u8>) {
        match event {
            Event::Connected { connection, awaited, .. } => {
                assert!(awaited || !self.ids.contains(&connection), "connected twice");
                if !self.ids.contains(&connection) {
                    self.ids.push(connection);
                }
            }
            Event::Ended { connection, .. } => assert!(self.ended.insert(connection), "ended twice"),
            Event::Stream { connection, event, .. } => {
                match event {
                    StreamEvent::Opened => self.reached.opened += 1,
                    StreamEvent::Readable => self.reached.readable += 1,
                    _ => {}
                }
                assert!(self.ids.contains(&connection) && !self.ended.contains(&connection));
            }
            Event::ConnectFailed { .. } => {}
        }
    }

    /// Whatever a peer does, the endpoint itself sends only what decodes.
    fn learn(&mut self, to: u8, bytes: &[u8]) {
        let peer = &mut self.peers[to as usize];
        match Packet::decode(bytes).expect("it decodes") {
            Packet::Control(Control::Init { src_tag, nonce, .. }) => (peer.tag, peer.nonce) = (src_tag, nonce),
            Packet::Control(Control::InitOk { src_tag, .. }) => peer.tag = src_tag,
            Packet::Control(_) => {}
            Packet::Data { pn, body, .. } => {
                peer.seen = pn;
                let mut frames = body.check().expect("the frames decode");
                while let Some(frame) = frames.next_frame() {
                    if let Frame::Open { stream, epoch, .. } = frame {
                        peer.epochs.insert(stream, epoch);
                    }
                }
            }
        }
    }

    fn receive(&mut self, from: u8, bytes: &[u8]) {
        let fresh = self.fresh();
        self.side.receive(self.now, from, bytes, fresh);
    }

    fn control(&mut self, from: u8, packet: Control) {
        let mut bytes = Vec::new();
        // A tag of 0 cannot be written.
        if packet.encode(&mut bytes).is_ok() {
            self.receive(from, &bytes);
        }
    }

    fn data(&mut self, from: u8, input: &mut Input<'_>) {
        let peer = &mut self.peers[from as usize];
        let step = input.byte();
        peer.pn = if step < 200 { peer.pn.wrapping_add(1) } else { input.near(peer.pn) };
        let Some(mut packet) = DataWriter::new(Vec::new(), 1200, peer.tag, peer.pn) else { return };
        for _ in 0..=input.byte() % 4 {
            let kind = input.byte();
            let stream = u16::from(input.byte() % 4);
            // The epochs of the peer itself are small numbers too.
            let own = Epoch(input.byte() % 4);
            let its = match input.byte() {
                0..=20 => Epoch(input.byte()),
                _ => peer.epochs.get(&stream).copied().unwrap_or(Epoch(0)),
            };
            let reason = Reason::from_byte(input.byte() % 10);
            let mut pairs = Vec::new();
            let frame = match kind % 16 {
                0 => Frame::Ping,
                1..=3 => {
                    for _ in 0..input.byte() % 40 {
                        push_ack_pair(
                            &mut pairs,
                            AckPair { missing: input.half().max(1), received: input.half().max(1) },
                        );
                    }
                    Frame::Ack {
                        largest: input.near(peer.seen),
                        delay: input.half(),
                        first: input.half().max(1),
                        pairs: AckPairs::from_bytes(&pairs).unwrap(),
                    }
                }
                4..=6 => Frame::Open { stream, epoch: own, qos: input.qos(), window: input.half().max(1) },
                7 => Frame::Refuse { stream, epoch: its, reason },
                8 => Frame::Window { stream, epoch: its, limit: input.near(10) },
                9 => Frame::Fin { stream, epoch: own, end: input.near(5) },
                10 => Frame::Done { stream, epoch: its },
                11 => Frame::Reset { stream, epoch: own, reason },
                12 if input.byte() < 20 => Frame::Close { reason },
                _ => {
                    let seq = input.near(8);
                    let bits = input.byte();
                    let size = match bits >> 4 {
                        0 => 0,
                        1..=4 => usize::from(input.byte()),
                        _ => 1200,
                    };
                    let payload = vec![bits; size.min(packet.room().saturating_sub(20))];
                    let first = bits & 1 == 0;
                    let last = bits & 2 == 0;
                    let frame = StreamFrame { stream, epoch: own, seq, first, last, payload: &payload };
                    let _ = packet.push(&Frame::Stream(frame));
                    continue;
                }
            };
            let _ = packet.push(&frame);
        }
        if let Ok(bytes) = packet.finish() {
            self.receive(from, &bytes);
        }
    }

    /// The application does something.
    fn act(&mut self, input: &mut Input<'_>) {
        let now = self.now;
        let number = u16::from(input.byte() % 4);
        let which = usize::from(input.byte());
        let Some(id) = self.ids.get(which % self.ids.len().max(1)).copied() else { return };
        let side = &mut self.side;
        let config = StreamConfig {
            window: input.half().max(1),
            depth: 1 + input.half() % 20,
            buffer: 1 + u32::from(input.half()),
            unsent: input.near(4),
            level: [Level::High, Level::Normal, Level::Low][which % 3],
            rate: NonZeroU64::new(if which < 200 { 0 } else { u64::from(input.word()) }),
            reassembly_timeout: 500 * MS,
        };
        match input.byte() % 24 {
            0..=3 => drop(side.open(now, id, number, input.qos(), &config)),
            4..=7 => drop(side.accept(now, id, number, &config)),
            8 => side.refuse(now, id, number, Reason::Refused),
            9..=13 => {
                let size = [0, 1, 100, 1200, 5000, 100_000][which % 6];
                drop(side.send(now, id, number, Arc::new(vec![1; size])));
            }
            14..=16 => {
                while side.recv(now, id, number).is_some() {
                    self.reached.received += 1;
                }
            }
            17 => side.close_stream(now, id, number),
            18 => side.reset_stream(now, id, number),
            19 => side.set_level(id, number, config.level),
            20 => side.set_rate(now, id, number, config.rate),
            21 => side.take(id),
            22 if which < 40 => side.close(now, id),
            22 if which < 60 => side.abort(now, id),
            _ if which < 30 => side.release(now, id),
            _ => {}
        }
    }
}

/// Plays one game. It panics if the endpoint does anything wrong.
pub fn play(bytes: &[u8]) -> Reached {
    let mut input = Input(bytes);
    let style = input.byte();
    let config = Config {
        accept: style & 1 == 0 || style & 2 == 0,
        max_rate: NonZeroU64::new(if style & 12 == 0 { 20_000 } else { 0 }),
        max_waiting_streams: if style & 16 == 0 { 2 } else { 1024 },
        max_connections: if style & 32 == 0 { 2 } else { 64 },
        ..Config::default()
    };
    let mut game = Game {
        side: Endpoint::new(&config).unwrap(),
        // The clock can have run for a hundred thousand years.
        now: if style & 64 == 0 { 1 } else { 1 << 62 },
        count: 0,
        peers: Default::default(),
        ids: vec![],
        ended: BTreeSet::new(),
        max_datagram: 1200,
        reached: Reached::default(),
    };
    while !input.0.is_empty() {
        let op = input.byte();
        let from = op >> 4 & 3;
        let from = if usize::from(from) < PEERS { from } else { 0 };
        match op % 16 {
            0 => {
                let size = usize::from(input.byte());
                let bytes = input.take(size);
                game.receive(from, bytes);
            }
            1 => {
                let fresh = game.fresh();
                let peer = &mut game.peers[usize::from(from)];
                if input.byte() < 200 {
                    (peer.own_tag, peer.nonce) = (fresh, u64::from(fresh));
                }
                let (src_tag, nonce) = (peer.own_tag, peer.nonce);
                let params = if input.byte() < 230 {
                    Params { max_datagram: 1200, max_ack_delay_ms: 25, idle_timeout_ms: 5000 }
                } else {
                    Params { max_datagram: input.half(), max_ack_delay_ms: input.half(), idle_timeout_ms: input.word() }
                };
                game.control(from, Control::Init { src_tag, nonce, params });
            }
            2 => {
                let random = Random { tag: game.fresh(), nonce: u64::from(game.fresh()) };
                game.side.connect(game.now, from, random);
            }
            3 => {
                let fresh = game.fresh();
                let peer = &mut game.peers[usize::from(from)];
                peer.own_tag = fresh;
                let (dst_tag, nonce) = (peer.tag, peer.nonce);
                let params = Params {
                    max_datagram: 64u16.saturating_add(input.half()),
                    max_ack_delay_ms: 25,
                    idle_timeout_ms: 5000,
                };
                let packet = match input.byte() {
                    0..=15 => Control::Reject { dst_tag, nonce, reason: Reason::Busy },
                    16..=30 => Control::Gone { tag: input.near(dst_tag) },
                    _ => Control::InitOk { dst_tag, src_tag: fresh, nonce, params },
                };
                game.control(from, packet);
            }
            4..=9 => game.data(from, &mut input),
            10 | 11 => {
                let time = [1, 100, MS, 10 * MS, 25 * MS, 100 * MS, SECOND, 7 * SECOND];
                game.now += time[usize::from(input.byte() % 8)];
            }
            12 if input.byte() == 0 => game.side.cancel(from),
            12 if input.byte() < 3 => game.side.stop_accepting(),
            12 if input.byte() < 3 => game.side.end_all(game.now, Cause::Closed),
            _ => game.act(&mut input),
        }
        game.settle();
    }
    // The peers are silent now. Everything has to come to an end, and nothing may be left.
    game.side.end_all(game.now, Cause::Closed);
    game.settle();
    for id in game.ids.clone() {
        assert!(game.ended.contains(&id), "it never ended");
        game.side.release(game.now, id);
    }
    for _ in 0..1000 {
        game.settle();
        let Some(at) = game.side.deadline() else { break };
        game.now = at;
    }
    assert_eq!((game.side.deadline(), game.side.connections()), (None, 0), "something is left");
    game.reached
}
