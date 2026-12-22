//! The conversation that `docs/introduction.md` explains byte by byte. If this fails, the document has to change too.

use scorpio_udp_core::endpoint::{Config, ConnectionId, Endpoint, Event, Random, StreamConfig, StreamEvent};
use scorpio_udp_core::wire::Qos;
use std::sync::Arc;

const MS: u64 = 1000;
/// Time from one side to the other.
const WAY: u64 = 5 * MS;
const STREAM: u16 = 7;

/// Rover is 0 and dials, base is 1.
struct Two {
    now: u64,
    sides: [Endpoint<usize>; 2],
    ids: [Option<ConnectionId>; 2],
    way: Vec<(u64, usize, Vec<u8>)>,
    log: Vec<String>,
}

impl Two {
    /// Sends what waits, and tells what happened.
    fn settle(&mut self) -> Vec<(usize, StreamEvent)> {
        let mut events = Vec::new();
        for i in 0..2 {
            while let (Some(to), bytes) = self.sides[i].transmit(self.now, Vec::new()) {
                let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let name = ["rover", "base"][i];
                self.log.push(format!("{:>3} ms  {name:<5}  {}", self.now / MS, hex.join(" ")));
                self.way.push((self.now + WAY, to, bytes));
            }
            while let Some(event) = self.sides[i].event() {
                match event {
                    Event::Connected { connection, .. } => {
                        self.sides[i].take(connection);
                        self.ids[i] = Some(connection);
                    }
                    Event::Stream { event, .. } => events.push((i, event)),
                    _ => panic!("{event:?}"),
                }
            }
        }
        events
    }

    /// Goes on until the next datagram or timer.
    fn step(&mut self, end: u64) -> bool {
        let next = self.way.iter().map(|w| w.0).chain(self.sides.iter().filter_map(|s| s.deadline())).min();
        let Some(at) = next.filter(|at| *at <= end) else { return false };
        self.now = self.now.max(at);
        let arrived;
        (arrived, self.way) = std::mem::take(&mut self.way).into_iter().partition(|w| w.0 <= self.now);
        for (_, to, bytes) in arrived {
            self.sides[to].receive(self.now, 1 - to, &bytes, 0xBBBB_BBBB);
        }
        for side in &mut self.sides {
            side.on_timer(self.now);
        }
        true
    }
}

#[test]
fn the_bytes_in_the_introduction() {
    let side = || Endpoint::new(&Config::default()).unwrap();
    let mut two = Two { now: 0, sides: [side(), side()], ids: [None; 2], way: vec![], log: vec![] };
    two.sides[0].connect(0, 1, Random { tag: 0xAAAA_AAAA, nonce: 0x1122_3344_5566_7788 });
    let config = StreamConfig::default();
    let mut opened = false;
    loop {
        for (i, event) in two.settle() {
            let (now, id) = (two.now, two.ids[i].unwrap());
            match (i, event) {
                (1, StreamEvent::Asked { .. }) => two.sides[1].accept(now, id, STREAM, &config).unwrap(),
                (0, StreamEvent::Opened) => two.sides[0].send(now, id, STREAM, Arc::new(b"hello".to_vec())).unwrap(),
                (1, StreamEvent::Readable) => {
                    assert_eq!(two.sides[1].recv(now, id, STREAM).unwrap(), b"hello");
                }
                _ => {}
            }
        }
        if let (false, Some(id)) = (opened, two.ids[0]) {
            two.sides[0].open(two.now, id, STREAM, Qos::ReliableOrdered, &config).unwrap();
            opened = true;
        }
        two.settle();
        if !two.step(200 * MS) {
            break;
        }
    }
    let document = include_str!("../../../docs/introduction.md");
    let lines: Vec<&str> = document.lines().map(str::trim).filter(|l| l.contains(" ms  ")).collect();
    let log: Vec<&str> = two.log.iter().map(|l| l.trim()).collect();
    assert_eq!(lines, log, "docs/introduction.md does not show what the code sends");
}
