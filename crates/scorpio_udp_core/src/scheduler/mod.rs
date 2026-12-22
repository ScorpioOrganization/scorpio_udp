//! Which stream sends the next fragment: priorities and the rate limit per stream (spec section 8, P21 to P23).
//!
//! The scheduler does not see the queues of the streams. Each stream makes at most one [`Offer`], the next fragment
//! it would send, and makes a new one after it was picked. Ready streams stand in one queue per level, so a decision
//! costs the same for three streams and for thousands. Only a stream that must wait for its rate limit costs a walk
//! over those that wait for a shorter time.
//!
//! Only STREAM frames come here. Control frames, probes and acknowledgements go before them, and `max_rate`, pacing
//! and the limit for packet numbers decide outside if anything may be sent at all.

// vstd does not know `is_empty` of a `VecDeque` and `is_multiple_of`.
#![allow(clippy::len_zero, clippy::manual_is_multiple_of)]

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use vstd::prelude::*;

mod model;
#[doc(hidden)]
pub use model::*;

verus! {

/// A lower level is due when other levels sent this many times the size of its next fragment.
// SPEC-GUESS section 8: 9 gives each lower level about 10%.
const SHARE: u32 = 9;

/// The last packets of the congestion window are only for HIGH and for a level that is due.
// SPEC-GUESS section 8.
const RESERVE: usize = 4;

/// A message may start this many microseconds early.
const BURST: u64 = 10_000;

/// Microseconds per second.
const SECOND: u128 = 1_000_000;

/// A time that never comes.
const NEVER: u64 = u64::MAX;

/// Priority of a stream. Local to the sender, the peer does not learn it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    /// Goes before the others.
    High,
    /// The default.
    #[default]
    Normal,
    /// Goes last.
    Low,
}

/// The next fragment a stream would send. `bytes` is the size of its STREAM frame with the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// A fragment of a message that has started, or one that is sent again. No rate limit holds it back.
    Continue {
        /// Size of the frame.
        bytes: u16,
    },
    /// The first fragment of a new message. It waits for the rate limit of the stream.
    Start {
        /// Size of the frame.
        bytes: u16,
        /// Size of all frames of the message together. This is what the rate limit counts. At least `bytes` counts.
        // SPEC-GUESS section 8 says "size". With headers the limit is about what the link really carries.
        message: usize,
    },
}

/// Answer of [`Scheduler::next`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// This stream sends the fragment it offered. The offer is used up.
    Send(u16),
    /// The next fragment is larger than `room`. It goes into the next packet.
    NoRoom,
    /// Something is ready, but the congestion window has no place for it.
    Blocked,
    /// Nothing is ready.
    Idle,
}

#[derive(Clone, Copy)]
enum State {
    /// No offer.
    Quiet,
    /// In the queue of its level.
    Ready(Offer),
    /// In the list of those that wait for their rate limit.
    Waiting(Offer),
}

fn rate_of(rate: Option<NonZeroU64>) -> (r: u64)
    ensures r == spec_rate(rate),
{
    match rate { Some(r) => r.get(), None => 0 }
}

#[derive(Clone, Copy)]
struct Stream {
    level: Level,
    /// Bytes per second, 0 is no limit.
    rate: u64,
    /// `next_start` of the spec, in units of 1 / `rate` microseconds, so nothing is rounded.
    owed: u128,
    state: State,
    /// All messages that started since the rate was set.
    starts: Ghost<Seq<Started>>,
}

struct Queue {
    keys: VecDeque<u16>,
    /// Bytes that other levels sent while this one had data ready. HIGH needs it only for the proof.
    foreign: u32,
}

/// Decides which stream sends next.
pub struct Scheduler {
    /// Indexed by key.
    streams: Vec<Option<Stream>>,
    /// Ready streams of each level, the front one goes next.
    queues: [Queue; 3],
    /// Streams that wait for their rate limit. The earliest is the last one.
    waiting: Vec<(u64, u16)>,
    /// The latest time seen.
    clock: u64,
    /// The largest fragment that was ever offered.
    largest: Ghost<int>,
    waited: Ghost<spec_fn(int) -> Waited>,
}

impl Level {
    #[doc(hidden)]
    pub open spec fn spec_index(self) -> int {
        match self { Level::High => 0, Level::Normal => 1, Level::Low => 2 }
    }

    fn index(self) -> (r: usize)
        ensures r == self.spec_index(), r < 3,
    {
        match self { Level::High => 0, Level::Normal => 1, Level::Low => 2 }
    }
}

impl Offer {
    #[doc(hidden)]
    pub open spec fn spec_size(self) -> int {
        let bytes = match self { Offer::Continue { bytes } => bytes, Offer::Start { bytes, .. } => bytes };
        if bytes == 0 { 1 } else { bytes as int }
    }

    /// The size that counts, at least 1.
    fn size(self) -> (r: u16)
        ensures r == self.spec_size(), 1 <= r,
    {
        let bytes = match self { Offer::Continue { bytes } => bytes, Offer::Start { bytes, .. } => bytes };
        if bytes == 0 { 1 } else { bytes }
    }
}

fn release(owed: u128, rate: u64) -> (r: u64)
    requires rate > 0,
    ensures r == spec_release(owed as int, rate as int),
{
    let whole = owed / rate as u128;
    assert(owed % rate as u128 != 0 ==> whole < u128::MAX) by (nonlinear_arith)
        requires whole == owed / rate as u128, rate > 0;
    let start = if owed % rate as u128 == 0 { whole } else { whole + 1 };
    proof {
        let (o, r) = (owed as int, rate as int);
        let q = (o + r - 1) / r;
        assert(start == q) by (nonlinear_arith)
            requires
                q == (o + r - 1) / r, r > 0, o >= 0,
                start == if o % r == 0 { o / r } else { o / r + 1 };
    }
    if start >= NEVER as u128 { NEVER } else { (start as u64).saturating_sub(BURST) }
}

fn charge(owed: u128, rate: u64, now: u64, message: usize) -> (r: u128)
    ensures r == spec_charge(owed as int, rate as int, now as int, message as int),
{
    assert(0 <= now * rate <= 0xFFFF_FFFF_FFFF_FFFF * 0xFFFF_FFFF_FFFF_FFFF) by (nonlinear_arith)
        requires 0 <= now <= 0xFFFF_FFFF_FFFF_FFFF, 0 <= rate <= 0xFFFF_FFFF_FFFF_FFFF;
    let earliest = now as u128 * rate as u128;
    let from = if owed >= earliest { owed } else { earliest };
    from.saturating_add(message as u128 * SECOND)
}

/// The same bytes owed at time `now`, for another rate.
fn rerate(owed: u128, rate: u64, new_rate: u64, now: u64) -> (r: u128)
    ensures r == spec_rerate(owed as int, rate as int, new_rate as int, now as int),
{
    if rate == 0 || new_rate == 0 {
        return 0;
    }
    assert forall|x: int| 0 <= x <= u64::MAX implies 0 <= #[trigger] (now * x) <= 0xFFFF_FFFF_FFFF_FFFF * 0xFFFF_FFFF_FFFF_FFFF by {
        assert(0 <= now * x <= 0xFFFF_FFFF_FFFF_FFFF * 0xFFFF_FFFF_FFFF_FFFF) by (nonlinear_arith)
            requires 0 <= now <= 0xFFFF_FFFF_FFFF_FFFF, 0 <= x <= 0xFFFF_FFFF_FFFF_FFFF;
    }
    assert(0 <= now * (rate as int) && 0 <= now * (new_rate as int));
    let debt = owed.saturating_sub(now as u128 * rate as u128);
    (now as u128 * new_rate as u128).saturating_add(debt)
}

impl Scheduler {
    /// A scheduler without streams.
    pub fn new() -> (r: Self)
        ensures
            r.wf(),
            forall|k: int| #[trigger] r.known(k) is None,
            forall|k: int| #[trigger] r.stream(k) is None,
            forall|l: int| 0 <= l < 3 ==> (#[trigger] r.queue(l)).len() == 0,
            r.spec_largest() == 0,
            r.spec_clock() == 0,
    {
        let r = Scheduler {
            streams: Vec::new(),
            queues: [
                Queue { keys: VecDeque::new(), foreign: 0 },
                Queue { keys: VecDeque::new(), foreign: 0 },
                Queue { keys: VecDeque::new(), foreign: 0 },
            ],
            waiting: Vec::new(),
            clock: 0,
            largest: Ghost(0),
            waited: Ghost(|k: int| Waited { bytes: 0, ahead: 0 }),
        };
        proof { assert forall|l: int| 0 <= l < 3 implies #[trigger] r.queue_wf(l) by {} }
        r
    }

    /// Adds a stream that has nothing to send yet. `rate` is in bytes per second, `None` is no limit.
    ///
    /// The caller picks the key. Small ones save memory, because it follows the largest key.
    /// `false` if the key is in use, then nothing changes.
    pub fn add(&mut self, key: u16, level: Level, rate: Option<NonZeroU64>) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).knows_the_same(*old(self), key as int), final(self).known(key as int) is Some,
            old(self).known(key as int) is None ==> final(self).known(key as int) == Some(None::<Offer>),
            r == (old(self).stream(key as int) is None),
            !r ==> *final(self) == *old(self),
            r ==> {
                &&& final(self).stream(key as int) == Some(StreamV {
                    level: level.spec_index(), rate: spec_rate(rate), owed: 0, offer: None, ready: false,
                    starts: Seq::empty(),
                })
                &&& final(self).same_others(*old(self), key)
                &&& final(self).queues_follow(*old(self), key)
                &&& final(self).spec_largest() == old(self).spec_largest()
            },
    {
        if self.get(key).is_some() {
            return false;
        }
        let s = Stream { level, rate: rate_of(rate), owed: 0, state: State::Quiet, starts: Ghost(Seq::empty()) };
        while self.streams.len() <= key as usize
            invariant
                self.queues == old(self).queues, self.waiting == old(self).waiting, self.clock == old(self).clock,
                self.largest == old(self).largest, self.waited == old(self).waited,
                self.streams@.len() <= 0x1_0000,
                forall|k: int| #[trigger] at(self.streams@, k) == at(old(self).streams@, k),
            decreases 0x1_0000 - self.streams@.len(),
        {
            let ghost before = self.streams@;
            self.streams.push(None);
            assert forall|k: int| #[trigger] at(self.streams@, k) == at(old(self).streams@, k) by {
                assert(at(before, k) == at(old(self).streams@, k));
            }
        }
        let ghost before = self.streams@;
        self.streams[key as usize] = Some(s);
        proof {
            assert forall|k: u16| k != key implies
                #[trigger] at(self.streams@, k as int) == at(old(self).streams@, k as int) by {
                assert(at(before, k as int) == at(old(self).streams@, k as int));
            }
            assert(changed(old(self).streams@, self.streams@, key, Some(s)));
            waiting_stays(old(self).streams@, self.streams@, self.waiting@, key, Some(s));
            self.queues_stay(*old(self), key, Some(s));
            self.others_are_same(*old(self), key, Some(s));
            self.foreign_of_empty(*old(self));
        }
        true
    }

    /// Forgets a stream and its offer. `false` if there is none with this key.
    pub fn remove(&mut self, key: u16) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).knows_the_same(*old(self), key as int), final(self).known(key as int) is None,
            r == (old(self).stream(key as int) is Some),
            !r ==> *final(self) == *old(self),
            r ==> {
                &&& final(self).stream(key as int) is None
                &&& final(self).same_others(*old(self), key)
                &&& final(self).queues_follow(*old(self), key)
                &&& final(self).spec_largest() == old(self).spec_largest()
            },
    {
        if self.get(key).is_none() {
            return false;
        }
        self.detach(key);
        let ghost mid = *self;
        self.streams[key as usize] = None;
        proof {
            assert(changed(mid.streams@, self.streams@, key, None));
            assert(changed(old(self).streams@, self.streams@, key, None));
            waiting_stays(mid.streams@, self.streams@, self.waiting@, key, None);
            self.queues_stay(mid, key, None);
            self.others_are_same(*old(self), key, None);
            assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue(l) == mid.queue(l) by {}
            assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l) == mid.foreign(l) by {}
        }
        true
    }

    /// Changes the level of a stream. If it is ready it goes to the end of the queue of the new level.
    /// `false` if there is no stream with this key.
    pub fn set_level(&mut self, key: u16, level: Level) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            forall|k: int| #[trigger] final(self).known(k) == old(self).known(k),
            r == (old(self).stream(key as int) is Some),
            !r ==> *final(self) == *old(self),
            r ==> {
                &&& final(self).stream(key as int)
                    == Some(StreamV { level: level.spec_index(), ..old(self).stream(key as int)->0 })
                &&& final(self).same_others(*old(self), key)
                &&& final(self).queues_follow(*old(self), key)
                &&& final(self).spec_largest() == old(self).spec_largest()
            },
    {
        let Some(s) = self.get(key) else { return false; };
        proof { self.foreign_of_empty(*self); }
        if s.level.index() == level.index() {
            proof { self.others_are_same(*old(self), key, Some(s)); }
            return true;
        }
        if let State::Ready(offer) = s.state {
            self.detach(key);
            let ghost mid = *self;
            self.replace(key, Stream { level, state: State::Quiet, ..s });
            proof {
                assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue(l) == mid.queue(l) by {}
                assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l) == mid.foreign(l) by {}
            }
            let ghost mid = *self;
            self.enqueue(key, offer);
            proof { mid.foreign_of_empty(mid); }
        } else {
            self.replace(key, Stream { level, ..s });
        }
        proof {
            assert(changed(old(self).streams@, self.streams@, key, Some(Stream { level, ..s })));
            self.others_are_same(*old(self), key, Some(Stream { level, ..s }));
        }
        true
    }

    /// Changes the rate limit of a stream. What it owes for messages that have started stays, counted in bytes: the old
    /// rate has paid until `now`, and the new one pays from now on. No limit (`None`) forgets it.
    /// `false` if there is no stream with this key.
    // SPEC-GUESS section 8 does not say what a new rate means for `next_start`. Keeping the time could hold a stream
    // back for days after a rate that was too low. Forgetting it would allow one more message with each change.
    pub fn set_rate(&mut self, now: u64, key: u16, rate: Option<NonZeroU64>) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            forall|k: int| #[trigger] final(self).known(k) == old(self).known(k),
            r == (old(self).stream(key as int) is Some),
            !r ==> *final(self) == *old(self),
            r ==> exists|mid: Self| mid.wf() && #[trigger] mid.advanced(*old(self), now as int)
                && final(self).rate_changed(mid, key, spec_rate(rate)),
    {
        if self.get(key).is_none() {
            return false;
        }
        self.advance(now);
        assert(self.stream(key as int) is Some);
        self.change_rate(key, rate);
        true
    }

    fn change_rate(&mut self, key: u16, rate: Option<NonZeroU64>)
        requires old(self).wf(), old(self).stream(key as int) is Some,
        ensures final(self).wf(), final(self).rate_changed(*old(self), key, spec_rate(rate)),
    {
        let Some(s) = self.get(key) else { return; };
        let rate = rate_of(rate);
        proof { self.foreign_of_empty(*self); }
        if s.rate == rate {
            proof { self.others_are_same(*old(self), key, Some(s)); }
            return;
        }
        let owed = rerate(s.owed, s.rate, rate, self.clock);
        let new = Stream { rate, owed, starts: Ghost(Seq::empty()), ..s };
        match s.state {
            State::Quiet => {
                self.replace(key, new);
                proof {
                    assert(changed(old(self).streams@, self.streams@, key, Some(new)));
                    self.others_are_same(*old(self), key, Some(new));
                }
            }
            State::Ready(offer) | State::Waiting(offer) => self.settle(key, new, offer),
        }
    }

    /// Says what the stream would send next, `None` for nothing. This replaces the offer before.
    ///
    /// A stream that is ready and stays ready keeps its turn. `false` if there is no stream with this key.
    pub fn offer(&mut self, key: u16, offer: Option<Offer>) -> (r: bool)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).knows_the_same(*old(self), key as int),
            old(self).known(key as int) is Some ==> final(self).known(key as int) == Some(offer),
            old(self).known(key as int) is None ==> final(self).known(key as int) is None,
            r == (old(self).stream(key as int) is Some),
            !r ==> *final(self) == *old(self),
            r ==> {
                let (was, now) = (old(self).stream(key as int)->0, final(self).stream(key as int)->0);
                &&& final(self).stream(key as int) is Some
                &&& now == StreamV { offer, ready: now.ready, ..was }
                &&& now.ready == now.may_send(old(self).spec_clock())
                &&& final(self).spec_largest() == {
                    let (largest, size) = (old(self).spec_largest(), offer->0.spec_size());
                    if offer is Some && size > largest { size } else { largest }
                }
                &&& final(self).same_others(*old(self), key)
                &&& final(self).queues_follow(*old(self), key)
            },
    {
        let Some(s) = self.get(key) else { return false; };
        proof { self.foreign_of_empty(*self); }
        let Some(offer) = offer else {
            self.detach(key);
            proof {
                let x = at(self.streams@, key as int);
                self.others_are_same(*old(self), key, x);
            }
            return true;
        };
        let _ = offer.size();
        self.largest = Ghost(if offer.spec_size() > self.largest@ { offer.spec_size() } else { self.largest@ });
        proof { self.larger_is_fine(*old(self)); }
        let ghost start = *self;
        self.settle(key, s, offer);
        proof { self.largest_does_not_matter(start, *old(self), key); }
        true
    }

    /// Picks the stream that sends the next fragment.
    ///
    /// `free` is how many packets still fit into the congestion window, with the one that is being built. `room` is
    /// how many bytes are left in that packet. After [`Next::NoRoom`] the caller finishes the packet and asks again
    /// with an empty one. A fragment that does not fit into an empty packet blocks everything, so when packets become
    /// smaller the streams must offer smaller fragments. After [`Next::Send`] the offer of the stream is used up.
    ///
    /// When pacing, `max_rate` or the pn limit block all data, the caller still calls `next(now, 0, 0)` at each
    /// [`Scheduler::next_deadline`]. It sends nothing and moves the deadline on.
    pub fn next(&mut self, now: u64, free: usize, room: usize) -> (r: Next)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            match r {
                Next::Send(key) => {
                    &&& free > 0 && old(self).known(key as int) is Some && final(self).known(key as int) == Some(None::<Offer>)
                    &&& final(self).knows_the_same(*old(self), key as int)
                },
                _ => forall|k: int| #[trigger] final(self).known(k) == old(self).known(k),
            },
            exists|mid: Self| mid.wf() && #[trigger] mid.advanced(*old(self), now as int)
                && final(self).picked(mid, free as int, room as int, r),
            final(self).deadline() matches Some(t) ==> t > now,
    {
        self.advance(now);
        let ghost mid = *self;
        let r = self.pick(free, room);
        proof {
            assert forall|k: int| #[trigger] mid.known(k) == old(self).known(k) by { let _ = mid.stream(k); }
            if let Next::Send(key) = r {
                assert forall|k: int| k != key implies #[trigger] self.known(k) == old(self).known(k) by {
                    let _ = (self.stream(k), mid.known(k));
                }
                let _ = mid.known(key as int);
            }
        }
        r
    }

    /// The time at which the next stream may start its message, if one waits for that. The caller then asks
    /// [`Scheduler::next`] again. After a call of `next` it is always later than the time given there (P21).
    ///
    /// `None` does not mean that nothing is ready. After any other call that changes a stream, and when the window
    /// opens, the caller asks `next` again before it sleeps.
    pub fn next_deadline(&self) -> (r: Option<u64>)
        requires self.wf(),
        ensures
            r is Some == self.deadline() is Some, r matches Some(t) ==> self.deadline() == Some(t as int),
            r matches Some(t) ==> {
                &&& exists|k: int| self.waits(k) && (#[trigger] self.stream(k))->0.start_time() == t
                &&& forall|k: int| self.waits(k) ==> (#[trigger] self.stream(k))->0.start_time() >= t
            },
            r is None ==> forall|k: int| self.waits(k) ==> (#[trigger] self.stream(k))->0.start_time() == u64::MAX,
    {
        let n = self.waiting.len();
        let r = if n == 0 || self.waiting[n - 1].0 == NEVER { None } else { Some(self.waiting[n - 1].0) };
        proof {
            assert forall|k: int| self.waits(k) && #[trigger] self.stream(k) is Some implies
                n > 0 && self.stream(k)->0.start_time() >= self.waiting@[n - 1].0 by {
                assert(is_waiting(at(self.streams@, k as u16 as int)));
                let i = choose|i: int| 0 <= i < n && (#[trigger] self.waiting@[i]).1 == k as u16;
                if i < n - 1 { let _ = (self.waiting@[i], self.waiting@[n - 1]); }
            }
            if n > 0 {
                let k = self.waiting@[n - 1].1;
                assert(is_waiting(at(self.streams@, k as int)));
                assert(self.stream(k as int)->0.start_time() == self.waiting@[n - 1].0);
            }
        }
        r
    }

    /// Makes the streams ready that may start a message now.
    fn advance(&mut self, now: u64)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).advanced(*old(self), now as int),
            final(self).deadline() matches Some(t) ==> t > now,
    {
        if now > self.clock {
            self.clock = now;
        }
        proof {
            assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue_wf(l) by { assert(old(self).queue_wf(l)); }
            assert(self.wf());
        }
        while let Some(&(time, key)) = self.waiting.last()
            invariant
                self.wf(), self.clock == if now > old(self).clock { now } else { old(self).clock },
                self.moved_on(*old(self)),
            ensures self.waiting@.len() > 0 ==> self.waiting@.last().0 > self.clock || self.waiting@.last().0 == NEVER,
            decreases self.waiting@.len(),
        {
            if time > self.clock || time == NEVER {
                break;
            }
            let Some(s) = self.get(key) else { break; };
            let State::Waiting(offer) = s.state else { break; };
            let ghost before = *self;
            assert(is_waiting(at(before.streams@, key as int)) && start_of(s) == time);
            self.detach(key);
            proof { self.foreign_of_empty(*self); before.foreign_of_empty(before); }
            self.enqueue(key, offer);
            proof {
                let x = Some(Stream { state: State::Ready(offer), ..s });
                assert(changed(before.streams@, self.streams@, key, x));
                self.others_are_same(before, key, x);
                assert(self.stream(key as int)->0.start_time() == time);
                assert forall|l: int| 0 <= l < 3 implies
                    before.queue(l).is_prefix_of(#[trigger] self.queue(l)) by {}
                assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l) == before.foreign(l) by {
                    assert(before.queue_wf(l));
                }
                self.next_moved_on(before, *old(self), key);
            }
        }
        proof {
            assert forall|k: int| self.waits(k) && #[trigger] self.stream(k) is Some implies
                self.stream(k)->0.start_time() > self.clock || self.stream(k)->0.start_time() == NEVER by {
                assert(is_waiting(at(self.streams@, k as u16 as int)));
                let i = choose|i: int| 0 <= i < self.waiting@.len() && (#[trigger] self.waiting@[i]).1 == k as u16;
                let last = self.waiting@.len() - 1;
                if i < last { let _ = (self.waiting@[i], self.waiting@[last]); }
            }
        }
    }

    fn pick(&mut self, free: usize, room: usize) -> (r: Next)
        requires old(self).wf(),
        ensures
            final(self).wf(),
            final(self).picked(*old(self), free as int, room as int, r),
            r matches Next::Send(key) ==> free > 0 && old(self).stream(key as int) is Some,
            final(self).deadline() == old(self).deadline(),
    {
        let Some(l) = self.choose(free) else {
            let idle = self.queues[0].keys.len() == 0 && self.queues[1].keys.len() == 0
                && self.queues[2].keys.len() == 0;
            proof {
                let _ = (self.queue(0).len(), self.queue(1).len(), self.queue(2).len());
                assert(idle ==> forall|l: int| 0 <= l < 3 ==> (#[trigger] self.queue(l)).len() == 0);
            }
            return if idle { Next::Idle } else { Next::Blocked };
        };
        let Some((key, offer)) = self.front(l) else { return Next::Idle; };
        let Some(s) = self.get(key) else { return Next::Idle; };
        let n = offer.size();
        assert(self.picks(l as int, free as int));
        if n as usize > room {
            return Next::NoRoom;
        }
        let mut after = Stream { state: State::Quiet, ..s };
        if let Offer::Start { message, .. } = offer {
            if s.rate > 0 {
                let message = if message < n as usize { n as usize } else { message };
                after.owed = charge(s.owed, s.rate, self.clock, message);
                after.starts = Ghost(s.starts@.push(Started { at: self.clock as int, bytes: message as int }));
                proof {
                    release_is_right(s.owed as int, s.rate as int, self.clock as int);
                    start_keeps_rate(s.starts@, s.rate as int, s.owed as int, self.clock as int, message as int,
                        after.owed as int);
                }
            }
        }
        self.detach(key);
        let ghost detached = *self;
        self.replace(key, after);
        proof {
            old(self).foreign_of_empty(*old(self));
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.queue(m) == detached.queue(m) by {}
            assert forall|m: int| 0 <= m < 3 && m != l implies #[trigger] self.foreign(m) == old(self).foreign(m) by {
                assert(self.foreign(m) == detached.foreign(m));
                assert(self.queue(m) == detached.queue(m));
            }
            let q = old(self).queue(l as int);
            assert(q.index_of(key) == 0) by { assert(old(self).queue_wf(l as int)); }
            assert(q.remove(0) == q.subrange(1, q.len() as int));
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.queue(m)
                == if m == l { q.subrange(1, q.len() as int) } else { old(self).queue(m) } by {}
        }
        let ghost mid = *self;
        self.count_sent(l, n, Ghost(*old(self)), Ghost(free as int));
        proof {
            assert(changed(old(self).streams@, self.streams@, key, Some(after)));
            assert forall|k: int| k != key implies #[trigger] self.stream(k) == old(self).stream(k) by {
                if 0 <= k <= 0xFFFF {
                    assert(at(self.streams@, k as u16 as int) == at(old(self).streams@, k as u16 as int));
                }
            }
            assert(self.sent(*old(self), l as int));
        }
        Next::Send(key)
    }

    /// The level that sends next.
    fn choose(&self, free: usize) -> (r: Option<usize>)
        requires self.wf(),
        ensures
            r matches Some(l) ==> self.picks(l as int, free as int),
            r is None ==> forall|l: int| !#[trigger] self.picks(l, free as int),
    {
        if free == 0 {
            None
        } else if self.due(1) {
            Some(1)
        } else if self.due(2) {
            Some(2)
        } else if self.queues[0].keys.len() > 0 {
            assert(self.queue(0).len() > 0);
            Some(0)
        } else if free <= RESERVE {
            assert(self.queue(0).len() == 0);
            None
        } else if self.queues[1].keys.len() > 0 {
            assert(self.queue(0).len() == 0 && self.queue(1).len() > 0);
            Some(1)
        } else if self.queues[2].keys.len() > 0 {
            assert(self.queue(0).len() == 0 && self.queue(1).len() == 0 && self.queue(2).len() > 0);
            Some(2)
        } else {
            assert(self.queue(0).len() == 0 && self.queue(1).len() == 0 && self.queue(2).len() == 0);
            None
        }
    }

    fn due(&self, l: usize) -> (r: bool)
        requires self.wf(), 0 < l < 3,
        ensures r == self.is_due(l as int),
    {
        match self.front(l) {
            Some((_, offer)) => self.queues[l].foreign >= SHARE * offer.size() as u32,
            None => false,
        }
    }

    /// The size of the front fragment of a level, `None` if nothing is ready there.
    fn front(&self, l: usize) -> (r: Option<(u16, Offer)>)
        requires self.wf(), l < 3,
        ensures
            r is None <==> self.queue(l as int).len() == 0,
            r matches Some((key, offer)) ==> {
                &&& key == self.queue(l as int)[0]
                &&& at(self.streams@, key as int) is Some
                &&& at(self.streams@, key as int)->0.state == State::Ready(offer)
                &&& at(self.streams@, key as int)->0.level.spec_index() == l
                &&& self.front_size(l as int) == offer.spec_size()
                &&& 1 <= offer.spec_size() <= self.largest@
            },
    {
        proof { assert(self.queue_wf(l as int)); }
        if self.queues[l].keys.len() == 0 {
            return None;
        }
        let key = self.queues[l].keys[0];
        proof { assert(ready_in(at(self.streams@, self.queue(l as int)[0] as int), l as int)); }
        match self.get(key) {
            Some(Stream { state: State::Ready(offer), .. }) => Some((key, offer)),
            _ => None,
        }
    }

    /// Counts `n` bytes that level `l` has just sent. `o` is the state before.
    fn count_sent(&mut self, l: usize, n: u16, Ghost(o): Ghost<Self>, Ghost(free): Ghost<int>)
        requires
            old(self).wf(), o.wf(), o.picks(l as int, free), n == o.front_size(l as int),
            old(self).waited@ == o.waited@, old(self).largest@ == o.largest@,
            forall|m: int| 0 <= m < 3 ==> #[trigger] old(self).queue(m)
                == if m == l { o.queue(m).subrange(1, o.queue(m).len() as int) } else { o.queue(m) },
            forall|m: int| 0 <= m < 3 && m != l ==> #[trigger] old(self).foreign(m) == o.foreign(m),
        ensures
            final(self).wf(),
            final(self).streams == old(self).streams,
            final(self).waiting == old(self).waiting,
            final(self).same_rest(*old(self)),
            forall|m: int| 0 <= m < 3 ==> #[trigger] final(self).queue(m) == old(self).queue(m),
            forall|m: int| 0 <= m < 3 ==> #[trigger] final(self).foreign(m)
                == if m == l || o.queue(m).len() == 0 { 0 } else { o.foreign(m) + n },
            forall|k: int| #[trigger] final(self).waited(k)
                == (Waited { bytes: o.waited(k).bytes + n, ..o.waited(k) }),
    {
        let ghost f = |m: int| o.foreign(m);
        let ghost ready = |m: int| o.queue(m).len() > 0;
        let ghost size = |m: int| o.front_size(m);
        let ghost large = self.largest@;
        proof {
            assert forall|m: int| 0 <= m < 3 implies {
                &&& !#[trigger] ready(m) ==> f(m) == 0
                &&& ready(m) ==> 1 <= size(m) <= large
            } by { o.front_is_fine(m); }
            let _ = (ready(0), ready(1), ready(2), size(0), size(1), size(2));
            assert(o.queue(0).len() == 0 || !(l > 0) || o.is_due(l as int));
            counts_stay_ok(f, ready, size, large, l as int);
        }
        let mut m: usize = 0;
        while m < 3
            invariant
                m <= 3, l < 3, n <= large <= 0xFFFF, o.wf(), large == o.largest@,
                self.streams == old(self).streams, self.waiting == old(self).waiting, self.same_rest(*old(self)),
                self.waited@ == old(self).waited@,
                forall|j: int| 0 <= j < 3 ==> #[trigger] self.queue(j) == old(self).queue(j),
                forall|j: int| 0 <= j < 3 && j != l ==> #[trigger] old(self).queue(j) == o.queue(j),
                forall|j: int| 0 <= j < 3 && j != l ==> #[trigger] old(self).foreign(j) == o.foreign(j),
                forall|j: int| m <= j < 3 ==> #[trigger] self.foreign(j) == old(self).foreign(j),
                forall|j: int| 0 <= j < m ==> #[trigger] self.foreign(j)
                    == count(j, l as int, o.foreign(j), o.queue(j).len() > 0, n as int),
            decreases 3 - m,
        {
            let ghost before = *self;
            assert(self.queue(m as int) == old(self).queue(m as int) && self.foreign(m as int) == old(self).foreign(m as int));
            assert(o.queue_wf(m as int));
            if m == l {
                self.queues[m].foreign = 0;
            } else if self.queues[m].keys.len() > 0 {
                self.queues[m].foreign += n as u32;
            }
            proof {
                assert forall|j: int| 0 <= j < 3 implies #[trigger] self.queue(j) == before.queue(j) by {}
                assert forall|j: int| 0 <= j < 3 && j != m implies #[trigger] self.foreign(j) == before.foreign(j) by {}
            }
            m += 1;
        }
        let ghost counted = *self;
        self.waited = Ghost(|k: int| Waited { bytes: (o.waited@)(k).bytes + n, ..(o.waited@)(k) });
        proof {
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.queue(m) == old(self).queue(m) by {
                assert(self.queue(m) == counted.queue(m));
            }
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.foreign(m)
                == count(m, l as int, o.foreign(m), o.queue(m).len() > 0, n as int) by {
                assert(self.foreign(m) == counted.foreign(m));
            }
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.queue_wf(m) by {
                assert(old(self).queue_wf(m) && o.queue_wf(m));
                assert(self.queue(m) == old(self).queue(m));
                let q = self.queue(m);
                assert forall|i: int| 0 <= i < q.len() implies waited_ok(
                    (self.waited@)(#[trigger] q[i] as int), m, i, self.foreign(m), self.largest@) by {
                    if m == l {
                        assert(q[i] == o.queue(m)[i + 1]);
                        waited_after_own((o.waited@)(q[i] as int), m, i + 1, o.foreign(m), large, n as int);
                    } else {
                        assert(q[i] == o.queue(m)[i]);
                    }
                }
            }
            let _ = (self.foreign(0), self.foreign(1), self.foreign(2));
        }
    }

    fn get(&self, key: u16) -> (r: Option<Stream>)
        ensures r == at(self.streams@, key as int),
    {
        if (key as usize) < self.streams.len() { self.streams[key as usize] } else { None }
    }

    /// Takes the stream out of the queue or list it is in. Its offer is gone.
    fn detach(&mut self, key: u16)
        requires old(self).wf(), at(old(self).streams@, key as int) is Some,
        ensures
            final(self).wf(),
            final(self).same_rest(*old(self)),
            final(self).waited@ == old(self).waited@,
            changed(old(self).streams@, final(self).streams@, key,
                Some(Stream { state: State::Quiet, ..at(old(self).streams@, key as int)->0 })),
            forall|l: int| 0 <= l < 3 ==> #[trigger] final(self).queue(l)
                == if ready_in(at(old(self).streams@, key as int), l) { without(old(self).queue(l), key) }
                    else { old(self).queue(l) },
            forall|l: int| 0 <= l < 3 ==> #[trigger] final(self).foreign(l)
                == if final(self).queue(l).len() == 0 { 0 } else { old(self).foreign(l) },
            !is_waiting(at(old(self).streams@, key as int)) ==> final(self).waiting@ == old(self).waiting@,
            final(self).waiting@.len() <= old(self).waiting@.len(),
            is_waiting(at(old(self).streams@, key as int)) ==>
                final(self).waiting@.len() < old(self).waiting@.len(),
    {
        let Some(mut s) = self.get(key) else { return; };
        let ghost x = Some(Stream { state: State::Quiet, ..s });
        let state = s.state;
        proof {
            let l = s.level.spec_index();
            assert(self.queue_wf(l));
            if state is Ready { assert(self.queue(l).contains(key)); }
        }
        s.state = State::Quiet;
        self.streams[key as usize] = Some(s);
        proof { assert(changed(old(self).streams@, self.streams@, key, x)); }
        match state {
            State::Quiet => {}
            State::Ready(_) => {
                let l = s.level.index();
                let ghost q = self.queue(l as int);
                let mut i: usize = 0;
                let ghost len = self.queues[l as int].keys.len();
                while self.queues[l].keys[i] != key
                    invariant
                        l < 3, q == self.queue(l as int), q.contains(key), i < q.len(), q.len() == len,
                        forall|j: int| 0 <= j < i ==> q[j] != key,
                    decreases q.len() - i,
                {
                    i += 1;
                }
                let _ = self.queues[l].keys.remove(i);
                if self.queues[l].keys.len() == 0 {
                    self.queues[l].foreign = 0;
                }
                proof {
                    assert(q.index_of(key) == i);
                    assert(self.queue(l as int) == q.remove(i as int));
                    queue_removes(old(self).streams@, self.streams@, q, i as int, l as int, x);
                    waiting_stays(old(self).streams@, self.streams@, self.waiting@, key, x);
                    assert forall|j: int| 0 <= j < self.queue(l as int).len() implies waited_ok(
                        (self.waited@)(#[trigger] self.queue(l as int)[j] as int), l as int, j,
                        self.foreign(l as int), self.largest@) by {
                        let from = if j < i { j } else { j + 1 };
                        assert(self.queue(l as int)[j] == q[from]);
                        waited_is_monotone((self.waited@)(q[from] as int), l as int, from, self.foreign(l as int),
                            self.largest@, j, self.largest@);
                    }
                }
            }
            State::Waiting(..) => {
                let ghost w = self.waiting@;
                let mut i = self.waiting.len() - 1;
                while self.waiting[i].1 != key
                    invariant
                        w == self.waiting@, 0 <= i < w.len(), exists|j: int| 0 <= j <= i && (#[trigger] w[j]).1 == key,
                    decreases i,
                {
                    i -= 1;
                }
                let _ = self.waiting.remove(i);
                proof { waiting_removes(old(self).streams@, self.streams@, w, i as int, x); }
            }
        }
        proof {
            let own = |l: int| ready_in(at(old(self).streams@, key as int), l);
            assert forall|l: int| 0 <= l < 3 implies {
                &&& #[trigger] self.queue_wf(l)
                &&& self.queue(l) == if own(l) { without(old(self).queue(l), key) } else { old(self).queue(l) }
                &&& self.foreign(l) == if self.queue(l).len() == 0 { 0 } else { old(self).foreign(l) }
            } by {
                assert(old(self).queue_wf(l));
                if !own(l) {
                    assert(self.queue(l) == old(self).queue(l));
                    queue_stays(old(self).streams@, self.streams@, self.queue(l), key, l, x);
                }
            }
            assert forall|l: int| 0 <= l < 3 implies
                #[trigger] self.queue(l)
                    == if own(l) { without(old(self).queue(l), key) } else { old(self).queue(l) } by {
                assert(self.queue_wf(l));
            }
            assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l)
                == if self.queue(l).len() == 0 { 0 } else { old(self).foreign(l) } by { assert(self.queue_wf(l)); }
            if state is Quiet { waiting_stays(old(self).streams@, self.streams@, self.waiting@, key, x); }
        }
    }

    /// Puts a stream without an offer at the end of the queue of its level.
    fn enqueue(&mut self, key: u16, offer: Offer)
        requires
            old(self).wf(),
            at(old(self).streams@, key as int) matches Some(x) && x.state is Quiet
                && stream_ok(Stream { state: State::Ready(offer), ..x }, old(self).clock as int, old(self).largest@),
        ensures
            final(self).wf(),
            final(self).same_rest(*old(self)),
            final(self).waiting@ == old(self).waiting@,
            changed(old(self).streams@, final(self).streams@, key,
                Some(Stream { state: State::Ready(offer), ..at(old(self).streams@, key as int)->0 })),
            forall|l: int| 0 <= l < 3 ==> #[trigger] final(self).foreign(l) == old(self).foreign(l),
            forall|l: int| 0 <= l < 3 ==> #[trigger] final(self).queue(l)
                == if l == at(old(self).streams@, key as int)->0.level.spec_index() { old(self).queue(l).push(key) }
                    else { old(self).queue(l) },
            forall|k: int| k != key ==> #[trigger] final(self).waited(k) == old(self).waited(k),
            final(self).waited(key as int) == (Waited {
                bytes: 0, ahead: old(self).queue(at(old(self).streams@, key as int)->0.level.spec_index()).len() as int,
            }),
    {
        let Some(mut s) = self.get(key) else { return; };
        s.state = State::Ready(offer);
        let ghost x = Some(s);
        let l = s.level.index();
        self.streams[key as usize] = Some(s);
        self.queues[l].keys.push_back(key);
        let ghost before = self.waited@;
        self.waited = Ghost(|k: int| if k == key {
            Waited { bytes: 0, ahead: old(self).queue(l as int).len() as int }
        } else { before(k) });
        proof {
            assert(changed(old(self).streams@, self.streams@, key, x));
            waiting_stays(old(self).streams@, self.streams@, self.waiting@, key, x);
            assert forall|m: int| 0 <= m < 3 implies {
                &&& #[trigger] self.queue_wf(m)
                &&& self.foreign(m) == old(self).foreign(m)
                &&& self.queue(m) == if m == l { old(self).queue(m).push(key) } else { old(self).queue(m) }
            } by {
                let q = old(self).queue(m);
                assert(old(self).queue_wf(m));
                assert forall|i: int| 0 <= i < q.len() implies #[trigger] q[i] != key by {
                    assert(ready_in(at(old(self).streams@, q[i] as int), m));
                }
                if m == l {
                    queue_adds(old(self).streams@, self.streams@, q, key, m, x);
                    assert(self.queue(m) == q.push(key));
                    assert forall|i: int| 0 <= i < self.queue(m).len() implies waited_ok(
                        (self.waited@)(#[trigger] self.queue(m)[i] as int), m, i, self.foreign(m), self.largest@) by {
                        if i < q.len() { assert(self.queue(m)[i] == q[i]); }
                    }
                } else {
                    assert(self.queue(m) == q);
                    queue_stays(old(self).streams@, self.streams@, q, key, m, x);
                }
            }
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.foreign(m) == old(self).foreign(m) by {
                assert(self.queue_wf(m));
            }
            assert forall|m: int| 0 <= m < 3 implies #[trigger] self.queue(m)
                == if m == l { old(self).queue(m).push(key) } else { old(self).queue(m) } by {
                assert(self.queue_wf(m));
            }
        }
    }

    /// Gives the stream this offer and the rate, time and history of `s`. It gets into the queue of its level or the
    /// list of those that wait, where it keeps its place if it was there before.
    fn settle(&mut self, key: u16, s: Stream, offer: Offer)
        requires
            old(self).wf(), offer.spec_size() <= old(self).largest@,
            rate_ok(s.starts@, s.rate as int, s.owed as int),
            at(old(self).streams@, key as int) matches Some(x) && s.level == x.level,
        ensures
            final(self).wf(),
            final(self).same_rest(*old(self)),
            final(self).same_others(*old(self), key),
            final(self).queues_follow(*old(self), key),
            final(self).stream(key as int) == Some({
                let new = StreamV {
                    rate: s.rate as int, owed: s.owed as int, starts: s.starts@, offer: Some(offer),
                    ..old(self).stream(key as int)->0
                };
                StreamV { ready: new.may_send(old(self).spec_clock()), ..new }
            }),
    {
        let Some(old_s) = self.get(key) else { return; };
        proof { self.foreign_of_empty(*self); }
        let time = match offer {
            Offer::Start { .. } => if s.rate > 0 { release(s.owed, s.rate) } else { 0 },
            Offer::Continue { .. } => 0,
        };
        let ready = time <= self.clock && time < NEVER;
        let new = Stream { state: if ready { State::Ready(offer) } else { State::Waiting(offer) }, ..s };
        let same_time = old_s.owed == s.owed && old_s.rate == s.rate;
        match old_s.state {
            State::Ready(_) if ready => self.replace(key, new),
            State::Waiting(_) if !ready && same_time => self.replace(key, new),
            _ => {
                self.detach(key);
                let ghost mid = *self;
                self.replace(key, Stream { state: State::Quiet, ..s });
                proof {
                    self.foreign_of_empty(*self);
                    assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue(l) == mid.queue(l) by {}
                    assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l) == mid.foreign(l) by {}
                }
                if ready { self.enqueue(key, offer) } else { self.wait(key, time, offer) }
            }
        }
        proof {
            assert(changed(old(self).streams@, self.streams@, key, Some(new)));
            self.others_are_same(*old(self), key, Some(new));
        }
    }

    /// Lets a stream without an offer wait until `time`.
    fn wait(&mut self, key: u16, time: u64, offer: Offer)
        requires
            old(self).wf(),
            at(old(self).streams@, key as int) matches Some(x) && x.state is Quiet && stream_ok(
                Stream { state: State::Waiting(offer), ..x }, old(self).clock as int, old(self).largest@)
                && time == start_of(x),
        ensures
            final(self).wf(),
            final(self).same_rest(*old(self)),
            final(self).waited@ == old(self).waited@,
            final(self).queues == old(self).queues,
            changed(old(self).streams@, final(self).streams@, key,
                Some(Stream { state: State::Waiting(offer), ..at(old(self).streams@, key as int)->0 })),
    {
        let Some(mut s) = self.get(key) else { return; };
        s.state = State::Waiting(offer);
        let ghost x = Some(s);
        self.streams[key as usize] = Some(s);
        // Behind all that wait longer, before those that wait as long, so equal times keep their order.
        let (mut i, mut end) = (0, self.waiting.len());
        while i < end
            invariant
                i <= end <= self.waiting@.len(), self.waiting@ == old(self).waiting@,
                waiting_ok(old(self).streams@, self.waiting@),
                i > 0 ==> self.waiting@[i - 1].0 > time,
                end < self.waiting@.len() ==> self.waiting@[end as int].0 <= time,
            decreases end - i,
        {
            let middle = i + (end - i) / 2;
            if self.waiting[middle].0 > time { i = middle + 1; } else { end = middle; }
        }
        self.waiting.insert(i, (time, key));
        proof {
            assert(changed(old(self).streams@, self.streams@, key, x));
            waiting_adds(old(self).streams@, self.streams@, old(self).waiting@, i as int, time, key, x);
            self.queues_stay(*old(self), key, x);
        }
    }

    /// Changes a stream that stays in the queue or list it is in, or in none.
    fn replace(&mut self, key: u16, s: Stream)
        requires
            old(self).wf(),
            stream_ok(s, old(self).clock as int, old(self).largest@),
            at(old(self).streams@, key as int) matches Some(x) && match x.state {
                State::Quiet => s.state is Quiet,
                State::Ready(_) => s.state is Ready && s.level == x.level,
                State::Waiting(_) => s.state is Waiting && start_of(s) == start_of(x),
            },
        ensures
            final(self).wf(),
            final(self).same_rest(*old(self)),
            final(self).waited@ == old(self).waited@,
            final(self).queues == old(self).queues,
            final(self).waiting@ == old(self).waiting@,
            changed(old(self).streams@, final(self).streams@, key, Some(s)),
    {
        self.streams[key as usize] = Some(s);
        proof {
            assert(changed(old(self).streams@, self.streams@, key, Some(s)));
            waiting_stays(old(self).streams@, self.streams@, self.waiting@, key, Some(s));
            self.queues_stay(*old(self), key, Some(s));
        }
    }
}

} // verus!

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}
