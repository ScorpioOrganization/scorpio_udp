//! Random runs of two sides with real time: packets take a while, get lost and are sent again, timers are served late,
//! messages wait for the window, and the number of fragments becomes known after the close.
//!
//! At the end the network works, and both sides must agree. The seed of a failed run is in its message.

use scorpio_udp_core::flow::ReceiveLimit;
use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::stream::{End, Fragment, Kind, Notice, Stream, Timeouts};
use scorpio_udp_core::wire::{Frame, Qos, Reason};
use std::collections::BTreeMap;

const MS: u64 = 1000;
const TIMEOUTS: Timeouts = Timeouts { open: 5000 * MS, close: 5000 * MS };
const WINDOW: u16 = 3;
const QOS: Qos = Qos::ReliableOrdered;

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// What the send history remembers of a packet.
#[derive(Clone, Copy, Debug)]
enum Record {
    Control(Kind, Epoch, Frame<'static>),
    Window(Epoch, u64),
    Data(Epoch, u64),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Queued,
    Flying,
    Here,
}

struct Side {
    stream: Stream,
    user: bool,
    asked: bool,
    drain: bool,
    closes: bool,
    finished: bool,
    /// Own fragments, and the limit of the peer.
    sent: Vec<State>,
    limit: u64,
    /// Fragments of the peer, and how many of them the application took.
    got: Vec<bool>,
    taken: u64,
    flow: ReceiveLimit,
}

impl Side {
    fn new() -> Self {
        Side {
            stream: Stream::new(7),
            user: false,
            asked: false,
            drain: false,
            closes: false,
            finished: false,
            sent: vec![],
            limit: 0,
            got: vec![],
            taken: 0,
            flow: ReceiveLimit::new(Epoch(0), WINDOW),
        }
    }

    fn opened(&mut self, window: u16) {
        let stream = self.stream;
        let (_, peer) = stream.epochs().unwrap();
        *self = Side { stream, user: true, limit: window as u64, drain: self.drain, ..Side::new() };
        self.flow = ReceiveLimit::new(peer, WINDOW);
    }

    fn base(&self) -> u64 {
        self.got.iter().take_while(|x| **x).count() as u64
    }

    fn progress(&mut self, now: u64) {
        let can = |(n, s): (usize, &State)| *s == State::Flying || *s == State::Queued && (n as u64) < self.limit;
        let busy = self.sent.iter().enumerate().any(can) || self.flow.is_busy();
        self.stream.data(busy, now);
    }
}

enum Event {
    Arrives(usize, usize),
    Acknowledged(usize, usize),
    Lost(usize, usize),
}

struct World {
    side: [Side; 2],
    now: u64,
    events: BTreeMap<(u64, u64), Event>,
    count: u64,
    packets: Vec<Vec<Record>>,
    handled: Vec<bool>,
    random: Random,
    /// Percent of packets lost, longest way, longest delay of a timer.
    loss: u64,
    way: u64,
    late: u64,
    ends: BTreeMap<String, u64>,
}

impl World {
    fn plan(&mut self, wait: u64, event: Event) {
        self.count += 1;
        self.events.insert((self.now + wait, self.count), event);
    }

    fn travel(&mut self, event: Event) {
        if self.random.below(100) >= self.loss {
            let wait = 1 + self.random.below(self.way);
            self.plan(wait, event);
        }
    }

    fn notice(&mut self, i: usize, n: Option<Notice>) {
        let Some(n) = n else { return };
        let [a, b] = &mut self.side;
        let (me, peer) = if i == 0 { (a, b) } else { (b, a) };
        match n {
            Notice::Asked { window, .. } => {
                assert!(!me.user && !me.asked && !me.drain);
                me.asked = true;
                me.limit = window as u64;
            }
            Notice::Withdrawn => {
                assert!(me.asked);
                me.asked = false;
            }
            Notice::Opened { window } => me.opened(window),
            Notice::PeerCloses => {
                assert!(!me.closes);
                me.closes = true;
            }
            Notice::Broken => panic!("broken"),
            Notice::Ended(end) => {
                assert!(me.user);
                me.user = false;
                assert_ne!(end, End::ProtocolError);
                if end == End::Closed && me.finished {
                    let arrived = |s: &Side| s.got.iter().filter(|x| **x).count();
                    assert!(arrived(peer) >= me.sent.len(), "own data is missing");
                    assert_eq!(arrived(me), peer.sent.len(), "data of the peer is missing");
                }
                *self.ends.entry(format!("{end:?}")).or_default() += 1;
            }
        }
    }

    fn send(&mut self, i: usize) {
        let now = self.now;
        if self.side[i].closes && !self.side[i].finished && self.random.below(3) == 0 {
            let me = &mut self.side[i];
            if me.stream.epochs().is_some() {
                me.finished = true;
                let n = me.stream.finish(me.sent.len() as u64, now);
                self.notice(i, n);
            }
        }
        let me = &mut self.side[i];
        let mut records = vec![];
        while let Some((kind, frame)) = me.stream.wanted() {
            let (Frame::Open { epoch, .. }
            | Frame::Refuse { epoch, .. }
            | Frame::Fin { epoch, .. }
            | Frame::Done { epoch, .. }
            | Frame::Reset { epoch, .. }) = frame
            else {
                unreachable!()
            };
            me.stream.sent(kind);
            records.push(Record::Control(kind, epoch, frame));
        }
        if let (Some((_, peer)), Some(limit)) = (me.stream.epochs(), me.flow.wanted()) {
            me.flow.sent(limit);
            records.push(Record::Window(peer, limit));
        }
        if let Some(epoch) = me.stream.may_send_data() {
            for (n, s) in me.sent.iter_mut().enumerate().take(me.limit as usize) {
                if *s == State::Queued {
                    *s = State::Flying;
                    records.push(Record::Data(epoch, n as u64));
                }
            }
        }
        if records.is_empty() {
            return;
        }
        if me.stream.epochs().is_some() {
            me.progress(now);
        }
        // Sometimes each frame gets its own packet, so they can overtake each other.
        let packets =
            if self.random.below(3) == 0 { records.iter().map(|r| vec![*r]).collect() } else { vec![records] };
        for p in packets {
            let id = self.packets.len();
            self.packets.push(p);
            self.handled.push(false);
            self.travel(Event::Arrives(1 - i, id));
            if self.random.below(10) == 0 {
                self.travel(Event::Arrives(1 - i, id));
            }
            self.plan(2 * self.way, Event::Lost(i, id));
        }
    }

    fn happen(&mut self, event: Event) {
        let now = self.now;
        match event {
            Event::Arrives(i, id) => {
                if !self.handled[id] {
                    self.handled[id] = true;
                    for r in self.packets[id].clone() {
                        self.frame(i, r);
                    }
                }
                self.travel(Event::Acknowledged(1 - i, id));
            }
            Event::Acknowledged(i, id) => {
                for r in self.packets[id].clone() {
                    let me = &mut self.side[i];
                    let own = me.stream.epochs().map(|e| e.0);
                    let n = match r {
                        Record::Control(kind, epoch, _) => me.stream.acknowledged(kind, epoch, now),
                        Record::Window(peer, limit) => {
                            me.flow.acknowledged(peer, limit);
                            me.progress(now);
                            None
                        }
                        Record::Data(epoch, n) => {
                            if own == Some(epoch) {
                                me.sent[n as usize] = State::Here;
                                me.progress(now);
                            }
                            None
                        }
                    };
                    self.notice(i, n);
                }
            }
            // Also for packets that did arrive, which is what a probe or a wrong guess does.
            Event::Lost(i, id) => {
                for r in self.packets[id].clone() {
                    let me = &mut self.side[i];
                    match r {
                        Record::Control(kind, epoch, _) => me.stream.lost(kind, epoch),
                        Record::Window(peer, limit) => me.flow.lost(peer, limit),
                        Record::Data(epoch, n) => {
                            let live = me.stream.epochs().is_some_and(|e| e.0 == epoch);
                            if live && me.sent[n as usize] == State::Flying {
                                me.sent[n as usize] = State::Queued;
                            }
                        }
                    }
                }
            }
        }
    }

    fn frame(&mut self, i: usize, r: Record) {
        let now = self.now;
        let me = &mut self.side[i];
        let n = match r {
            Record::Control(_, epoch, frame) => match frame {
                Frame::Open { qos, window, .. } => {
                    me.stream.on_open(epoch, qos, window, me.drain.then_some(Reason::NotAccepting), now)
                }
                Frame::Refuse { reason, .. } => me.stream.on_refuse(epoch, reason),
                Frame::Fin { end, .. } => me.stream.on_fin(epoch, end as u64, now),
                Frame::Done { .. } => me.stream.on_done(epoch, now),
                Frame::Reset { reason, .. } => me.stream.on_reset(epoch, reason),
                _ => unreachable!(),
            },
            Record::Window(epoch, limit) => {
                if me.stream.epochs().is_some_and(|e| e.0 == epoch) {
                    me.limit = me.limit.max(limit);
                    me.progress(now);
                }
                None
            }
            Record::Data(epoch, n) => match me.stream.on_fragment(epoch, n, now) {
                Fragment::Ignore => None,
                Fragment::Ended(_) => panic!("a fragment behind the end"),
                Fragment::Take => {
                    assert!(n < me.flow.limit());
                    if me.got.len() <= n as usize {
                        me.got.resize(n as usize + 1, false);
                    }
                    me.got[n as usize] = true;
                    me.flow.update(me.taken, me.got.len() as u64);
                    me.stream.received_below(me.base(), now)
                }
            },
        };
        self.notice(i, n);
    }

    fn application(&mut self, i: usize, active: bool) {
        let now = self.now;
        let me = &mut self.side[i];
        if me.stream.epochs().is_some() && me.taken < me.base() {
            me.taken += 1;
            me.flow.update(me.taken, me.got.len() as u64);
        }
        if !active {
            return;
        }
        let n = match self.random.below(14) {
            0 | 1 if !me.user && !me.drain => {
                let qos = if self.random.below(5) == 0 { Qos::ReliableUnordered } else { QOS };
                (me.user, me.asked, me.closes, me.finished) = (true, false, false, false);
                me.stream.open(qos, WINDOW, now).unwrap()
            }
            2..=4 if me.asked => {
                me.stream.accept(WINDOW, now).unwrap();
                me.opened(me.limit as u16);
                None
            }
            5 if me.stream.peer_waits() => {
                me.asked = false;
                me.stream.refuse(Reason::Refused, now)
            }
            6 if me.user && self.random.below(3) == 0 => me.stream.reset(),
            7 | 8 if me.user => {
                me.closes = true;
                me.stream.close(now)
            }
            9..=12 if me.stream.accepts_messages() => {
                for _ in 0..1 + self.random.below(4) {
                    me.sent.push(State::Queued);
                }
                me.progress(now);
                None
            }
            _ => None,
        };
        self.notice(i, n);
    }

    fn run(&mut self, until: u64, active: bool) {
        while self.now < until {
            let step = self.now + 1 + self.random.below(20 * MS);
            while let Some(first) = self.events.first_entry() {
                if first.key().0 > step {
                    break;
                }
                let ((at, _), event) = first.remove_entry();
                self.now = self.now.max(at);
                self.happen(event);
            }
            self.now = step;
            for i in 0..2 {
                let late = self.random.below(self.late + 1);
                if self.side[i].stream.deadline(&TIMEOUTS).is_some_and(|d| d + late <= step) {
                    let n = self.side[i].stream.on_timer(&TIMEOUTS, step);
                    self.notice(i, n);
                    assert!(self.side[i].stream.deadline(&TIMEOUTS).is_none_or(|d| d > step), "a busy loop");
                }
                if self.random.below(4) == 0 {
                    self.application(i, active);
                }
                self.send(i);
            }
        }
    }

    fn drain(&mut self, i: usize) {
        let now = self.now;
        let me = &mut self.side[i];
        (me.drain, me.asked) = (true, false);
        let n = me.stream.refuse(Reason::NotAccepting, now);
        self.notice(i, n);
        let me = &mut self.side[i];
        if me.user {
            me.closes = true;
            let n = me.stream.close(now);
            self.notice(i, n);
        }
    }

    fn agree(&self) {
        for i in 0..2 {
            let (me, peer) = (&self.side[i], &self.side[1 - i]);
            if let Some((mine, theirs)) = me.stream.epochs() {
                assert_eq!(peer.stream.epochs(), Some((theirs, mine)), "open on one side only");
                assert!(!me.closes && !me.drain, "never closes");
                assert_eq!(peer.taken, me.sent.len() as u64, "data is stuck");
            } else if me.user {
                assert!(peer.asked, "the open hangs");
            } else if !me.asked {
                assert!(me.stream.is_quiet(), "an old frame is left");
            }
        }
    }
}

fn run(seed: u64, loss: u64, way: u64, late: u64, drain: bool) -> BTreeMap<String, u64> {
    let mut w = World {
        side: [Side::new(), Side::new()],
        now: 1,
        events: BTreeMap::new(),
        count: 0,
        packets: vec![],
        handled: vec![],
        random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        loss,
        way,
        late,
        ends: BTreeMap::new(),
    };
    for _ in 0..20 {
        w.random.below(2);
    }
    w.run(20_000 * MS, true);
    if drain {
        let i = w.random.below(2) as usize;
        w.drain(i);
        w.run(30_000 * MS, true);
    }
    w.loss = 0;
    w.run(w.now + 40_000 * MS, false);
    w.agree();
    w.ends
}

fn runs(count: u64) {
    let mut ends = BTreeMap::<String, u64>::new();
    // A good link, one with loss, a bad one, and a slow one like the radio.
    for (loss, way, late) in [(0, 20, 0), (20, 50, 50), (40, 200, 1000), (20, 1000, 100)] {
        for seed in 1..=count {
            for drain in [false, true] {
                let r = std::panic::catch_unwind(|| run(seed, loss, way * MS, late * MS, drain));
                let r = r.unwrap_or_else(|_| panic!("seed {seed}, loss {loss}, way {way}, late {late}, drain {drain}"));
                for (end, n) in r {
                    *ends.entry(end).or_default() += n;
                }
            }
        }
    }
    println!("{ends:?}");
    for end in ["Closed", "Reset", "Refused(Refused)", "PeerReset(Reset)", "QosMismatch"] {
        assert!(ends.contains_key(end), "never seen: {end}");
    }
}

#[test]
fn some_runs() {
    runs(60);
}

#[test]
#[ignore = "10,000 runs, for release mode"]
fn many_runs() {
    runs(1250);
}
