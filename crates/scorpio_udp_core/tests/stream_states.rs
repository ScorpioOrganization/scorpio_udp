//! Two sides of one stream number, both running the real code, over a network that may lose, repeat, delay and reorder
//! every frame. Every reachable state is visited (spec section 11: P13, P14 and P18 for the life of a stream).
//!
//! Bounds: one or two OPEN and one message per side, and time that never holds an OPEN back. `stream_random.rs` has real
//! time, resends, windows and more messages, but only samples.
//!
//! Checked in every state:
//! - S1 a correct peer never causes `Broken` or ProtocolError
//! - S2 a stream ends as Closed only if everything queued on both sides was delivered
//! - S3 data of an epoch is delivered at most once
//! - S4 if everything that was sent arrives from now on, both sides agree: open here means open there with the same
//!   epochs, no `open` hangs that the application of the peer could not answer, nothing stays unacknowledged
//! - S5 then a stream that one side closed has ended, and a side that drains is quiet
//!
//! The largest search takes minutes, so it is ignored by default:
//! `cargo test --release --test stream_states -- --ignored`

use scorpio_udp_core::seq::Epoch;
use scorpio_udp_core::stream::{End, Fragment, Kind, Notice, Stream, Timeouts};
use scorpio_udp_core::wire::{Frame, Qos, Reason};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

const TIMEOUTS: Timeouts = Timeouts { open: 5_000_000, close: 5_000_000 };
const SECOND: u64 = 1_000_000;

// Everything one side can put on the wire for one epoch. OPEN and FIN have two forms.
const OPEN: u32 = 0; // + 1 for the second mode
const REFUSE: u32 = 2;
const RESET: u32 = 3;
const FIN: u32 = 4; // + number of fragments
const DONE: u32 = 6;
const DATA: u32 = 7;
const KINDS: u32 = 8;

fn qos(second: bool) -> Qos {
    if second {
        Qos::ReliableOrdered
    } else {
        Qos::ReliableUnordered
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Side {
    stream: Stream,
    opens: u8,
    drain: bool,
    /// The application was told that the peer asks.
    asked: bool,
    /// The application has a stream or waits for one.
    user: bool,
    /// A message is queued or sent in this incarnation.
    queued: bool,
    /// The message of the peer arrived in this incarnation.
    got: bool,
    /// Epochs of this side in which a message was queued, and of the peer from which one was delivered.
    queued_in: u8,
    delivered: u8,
    /// Frames sent, and those of them that the peer handled. One bit for each kind and epoch.
    net: u64,
    handled: u64,
}

impl Side {
    fn new() -> Self {
        Side {
            stream: Stream::new(7),
            opens: 0,
            drain: false,
            asked: false,
            user: false,
            queued: false,
            got: false,
            queued_in: 0,
            delivered: 0,
            net: 0,
            handled: 0,
        }
    }

    /// The clock runs one second for each OPEN, so the pause of 125 ms never blocks and states stay comparable.
    fn now(&self) -> u64 {
        (self.opens as u64 + 1) * SECOND
    }

    fn put(&mut self, kind: u32, epoch: Epoch) {
        self.net |= 1 << (epoch.0 as u32 * KINDS + kind);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct World([Side; 2]);

type Check = Result<(), String>;

impl World {
    /// What the rest of the core does after each call: tell the application, send what is wanted.
    fn after(&mut self, i: usize, notice: Option<Notice>) -> Check {
        let mut notice = notice;
        while let Some(n) = notice.take() {
            let me = &mut self.0[i];
            match n {
                Notice::Asked { .. } => {
                    if me.asked || me.user {
                        return Err(format!("side {i} was asked at the wrong moment"));
                    }
                    me.asked = true;
                }
                Notice::Withdrawn => {
                    if !me.asked {
                        return Err(format!("side {i}: withdrawn without having been asked"));
                    }
                    me.asked = false;
                }
                Notice::Opened { .. } => self.opened(i),
                Notice::PeerCloses => {
                    let (end, now) = (me.queued as u64, me.now());
                    notice = me.stream.finish(end, now);
                }
                Notice::Ended(end) => {
                    if !me.user {
                        return Err(format!("side {i}: {end:?} without a stream"));
                    }
                    me.user = false;
                    if end == End::ProtocolError {
                        return Err(format!("S1 side {i} sees a protocol error"));
                    }
                    if end == End::Closed {
                        self.closed_well(i)?;
                    }
                }
                Notice::Broken => return Err(format!("S1 side {i} is broken")),
            }
        }
        self.pump(i);
        Ok(())
    }

    fn opened(&mut self, i: usize) {
        let me = &mut self.0[i];
        me.user = true;
        me.asked = false;
        me.queued = false;
        me.got = false;
    }

    fn pump(&mut self, i: usize) {
        let me = &mut self.0[i];
        while let Some((kind, frame)) = me.stream.wanted() {
            match frame {
                Frame::Open { epoch, qos: q, .. } => {
                    me.opens = epoch.0 + 1;
                    me.put(OPEN + (q == qos(true)) as u32, epoch)
                }
                Frame::Refuse { epoch, .. } => me.put(REFUSE, epoch),
                Frame::Reset { epoch, .. } => me.put(RESET, epoch),
                Frame::Fin { epoch, end, .. } => me.put(FIN + end, epoch),
                Frame::Done { epoch, .. } => me.put(DONE, epoch),
                _ => unreachable!(),
            }
            me.stream.sent(kind);
        }
        if let (Some(epoch), true) = (me.stream.may_send_data(), me.queued) {
            me.put(DATA, epoch);
        }
    }

    /// S2, called at the moment an open stream ends.
    fn closed_well(&self, i: usize) -> Check {
        let (me, peer) = (&self.0[i], &self.0[1 - i]);
        let mine = me.opens - 1;
        if me.stream.qos().is_some() {
            return Err("ended but live".into());
        }
        if me.queued && peer.delivered >> mine & 1 == 0 {
            return Err(format!("S2 side {i} closed, but its data did not arrive"));
        }
        // The other direction, if the peer still has the stream.
        if peer.queued && peer.stream.epochs().is_some_and(|(_, me)| me.0 == mine) && !me.got {
            return Err(format!("S2 side {i} closed, but data of the peer is missing"));
        }
        Ok(())
    }

    /// Side `i` handles a frame of the other side.
    fn deliver(&mut self, i: usize, bit: u32) -> Check {
        let (kind, epoch) = (bit % KINDS, Epoch((bit / KINDS) as u8));
        self.0[1 - i].handled |= 1 << bit;
        let me = &mut self.0[i];
        let now = me.now();
        let no = if me.drain { Some(Reason::NotAccepting) } else { None };
        let notice = match kind {
            0 | 1 => me.stream.on_open(epoch, qos(kind == 1), 8, no, now),
            REFUSE => me.stream.on_refuse(epoch, Reason::Refused),
            RESET => me.stream.on_reset(epoch, Reason::Reset),
            4 | 5 => {
                let peer = &self.0[1 - i];
                if (kind == 5) != (peer.queued_in >> epoch.0 & 1 == 1) {
                    return Err("FIN with a wrong number".into());
                }
                self.0[i].stream.on_fin(epoch, (kind - FIN) as u64, now)
            }
            DONE => me.stream.on_done(epoch, now),
            _ => match me.stream.on_fragment(epoch, 0, now) {
                Fragment::Ignore => None,
                Fragment::Take => {
                    if me.got {
                        None
                    } else {
                        if me.delivered >> epoch.0 & 1 == 1 {
                            return Err("S3 delivered twice".into());
                        }
                        me.got = true;
                        me.delivered |= 1 << epoch.0;
                        me.stream.received_below(1, now)
                    }
                }
                Fragment::Ended(_) => return Err("S1 a fragment behind the end".into()),
            },
        };
        self.after(i, notice)
    }

    /// Side `i` learns that its frame was handled. This may come late and more than once.
    fn acknowledge(&mut self, i: usize, bit: u32) -> Check {
        let me = &mut self.0[i];
        let now = me.now();
        let kind = match bit % KINDS {
            0 | 1 => Kind::Open,
            REFUSE => Kind::Refuse,
            RESET => Kind::Reset,
            4 | 5 => Kind::Fin,
            DONE => Kind::Done,
            _ => return Ok(()),
        };
        let notice = me.stream.acknowledged(kind, Epoch((bit / KINDS) as u8), now);
        self.after(i, notice)
    }

    /// Everything the application, the clock and the network can do, one after the other.
    fn steps(&self, epochs: u8, modes: u8, drains: bool, mut visit: impl FnMut(String, World, Check)) {
        for i in 0..2 {
            let me = &self.0[i];
            let now = me.now();
            let mut go = |name: &str, f: &mut dyn FnMut(&mut World) -> Check| {
                let mut w = *self;
                let r = f(&mut w);
                visit(format!("{} {name}", ["A", "B"][i]), w, r);
            };
            if me.opens < epochs && !me.drain {
                if !me.user {
                    for m in 0..modes {
                        go(&format!("open mode {m}"), &mut |w| {
                            w.0[i].asked = false;
                            w.0[i].user = true;
                            w.0[i].queued = false;
                            let n = w.0[i].stream.open(qos(m == 1), 8, now).map_err(|e| format!("open: {e:?}"))?;
                            w.after(i, n)
                        });
                    }
                }
                if me.asked {
                    go("accept", &mut |w| {
                        w.0[i].stream.accept(8, now).map_err(|e| format!("accept: {e:?}"))?;
                        w.opened(i);
                        w.after(i, None)
                    });
                }
            }
            if me.stream.peer_waits() {
                go("refuse", &mut |w| {
                    w.0[i].asked = false;
                    let n = w.0[i].stream.refuse(Reason::Refused, now);
                    w.after(i, n)
                });
            }
            if me.user {
                go("reset", &mut |w| {
                    let n = w.0[i].stream.reset();
                    w.after(i, n)
                });
                go("close", &mut |w| w.close(i));
            }
            if me.stream.qos().is_some() && me.stream.deadline(&TIMEOUTS).is_some() {
                go("timeout", &mut |w| {
                    let n = w.0[i].stream.on_timer(&TIMEOUTS, 1000 * SECOND);
                    assert!(n.is_some());
                    w.after(i, n)
                });
            }
            if me.stream.accepts_messages() && !me.queued {
                go("send", &mut |w| {
                    w.0[i].queued = true;
                    w.0[i].queued_in |= 1 << (w.0[i].opens - 1);
                    w.after(i, None)
                });
            }
            if drains && !me.drain {
                go("drain", &mut |w| {
                    w.0[i].drain = true;
                    w.0[i].asked = false;
                    let n = w.0[i].stream.refuse(Reason::NotAccepting, now);
                    w.after(i, n)?;
                    if w.0[i].user {
                        w.close(i)
                    } else {
                        Ok(())
                    }
                });
            }
            for bit in bits(self.0[1 - i].net) {
                go(&format!("gets {}", name(bit)), &mut |w| w.deliver(i, bit));
            }
            for bit in bits(me.net & me.handled) {
                go(&format!("gets the ack of {}", name(bit)), &mut |w| w.acknowledge(i, bit));
            }
        }
    }

    fn close(&mut self, i: usize) -> Check {
        let me = &mut self.0[i];
        let now = me.now();
        if let Some(n) = me.stream.close(now) {
            // It was not open yet, so there is no data to check.
            assert_eq!(n, Notice::Ended(End::Closed));
            me.user = false;
            return self.after(i, None);
        }
        let n = me.stream.finish(me.queued as u64, now);
        self.after(i, n)
    }

    /// S4 and S5: from now on everything arrives.
    fn settles(&self) -> Check {
        let mut w = *self;
        for round in 0.. {
            let before = w;
            for i in 0..2 {
                for bit in bits(w.0[1 - i].net & !w.0[1 - i].handled) {
                    w.deliver(i, bit)?;
                }
                for bit in bits(w.0[i].net & w.0[i].handled) {
                    w.acknowledge(i, bit)?;
                }
            }
            if w == before {
                break;
            }
            if round > 50 {
                return Err("S4 does not come to rest".into());
            }
        }
        for i in 0..2 {
            let (me, peer) = (&w.0[i], &w.0[1 - i]);
            if me.stream.wanted().is_some() {
                return Err("S4 a frame was not sent".into());
            }
            if let Some((mine, theirs)) = me.stream.epochs() {
                if peer.stream.epochs() != Some((theirs, mine)) {
                    return Err(format!("S4 open on side {i} only"));
                }
                if !me.stream.accepts_messages() {
                    return Err(format!("S5 the stream of side {i} closes forever"));
                }
                if me.drain {
                    return Err(format!("S5 side {i} drains forever"));
                }
            } else if me.user && !peer.asked {
                return Err(format!("S4 the open of side {i} hangs"));
            } else if !me.user && !me.asked && !me.stream.is_quiet() {
                return Err(format!("S4 side {i} keeps an old frame"));
            }
        }
        Ok(())
    }

    /// The same number for a state and its mirror image.
    fn key(&self) -> (u64, u64) {
        let [a, b] = [fingerprint(&self.0[0]), fingerprint(&self.0[1])];
        fingerprint(&if a <= b { (a, b) } else { (b, a) })
    }
}

fn fingerprint(x: &impl Hash) -> (u64, u64) {
    let half = |salt: u64| {
        let mut h = DefaultHasher::new();
        salt.hash(&mut h);
        x.hash(&mut h);
        h.finish()
    };
    (half(1), half(2))
}

fn bits(mut set: u64) -> impl Iterator<Item = u32> {
    std::iter::from_fn(move || {
        let bit = set.trailing_zeros();
        set &= set.wrapping_sub(1);
        (bit < 64).then_some(bit)
    })
}

fn name(bit: u32) -> String {
    let kind = ["OPEN", "OPEN(1)", "REFUSE", "RESET", "FIN(0)", "FIN(1)", "DONE", "DATA"][(bit % KINDS) as usize];
    format!("{kind} epoch {}", bit / KINDS)
}

/// Visits every state that can be reached. Returns how many there are.
fn search(epochs: u8, modes: u8, drains: bool) -> usize {
    let start = World([Side::new(); 2]);
    let mut seen = HashSet::from([start.key()]);
    let mut todo = vec![(start, None::<std::rc::Rc<Path>>)];
    while let Some((w, path)) = todo.pop() {
        let story = |last: &str| Path::tell(&path, last);
        if let Err(e) = w.settles() {
            panic!("{e}\n{}", story("then everything arrives"));
        }
        w.steps(epochs, modes, drains, |step, next, r| {
            if let Err(e) = r {
                panic!("{e}\n{}", story(&step));
            }
            if seen.insert(next.key()) {
                todo.push((next, Some(std::rc::Rc::new(Path { step, before: path.clone() }))));
            }
        });
    }
    seen.len()
}

struct Path {
    step: String,
    before: Option<std::rc::Rc<Path>>,
}

impl Path {
    fn tell(path: &Option<std::rc::Rc<Path>>, last: &str) -> String {
        let mut lines = vec![last.to_string()];
        let mut at = path.as_ref();
        while let Some(p) = at {
            lines.push(p.step.clone());
            at = p.before.as_ref();
        }
        lines.reverse();
        lines.join("\n")
    }
}

#[test]
fn every_state_with_one_open_per_side() {
    let n = search(1, 2, false);
    println!("{n} states");
    assert!(n > 1000);
}

#[test]
#[ignore = "seconds in release mode, slow without"]
fn every_state_with_one_open_per_side_and_draining() {
    println!("{} states", search(1, 2, true));
}

#[test]
#[ignore = "minutes in release mode, about 2 GB"]
fn every_state_with_two_opens_per_side() {
    println!("{} states", search(2, 1, false));
}

/// Long random runs with more opens than the search can cover.
#[test]
fn random_runs_with_seven_opens_per_side() {
    let mut random = 0x9E37_79B9_7F4A_7C15u64;
    let mut pick = move |n: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) as usize % n
    };
    for run in 0..1500 {
        let mut w = World([Side::new(); 2]);
        let mut story = Vec::new();
        for _ in 0..120 {
            let mut choices = Vec::new();
            w.steps(7, 2, false, |step, next, r| choices.push((step, next, r)));
            let (step, next, r) = choices.swap_remove(pick(choices.len()));
            story.push(step);
            if let Err(e) = r.and_then(|()| next.settles()) {
                panic!("run {run}: {e}\n{}", story.join("\n"));
            }
            w = next;
        }
    }
}
