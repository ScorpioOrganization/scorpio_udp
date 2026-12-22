//! The rules of the scheduler as mathematics, and the proofs (spec section 8, P22 and P23).
//!
//! `advanced`, `picks` and `sent` are the rules. The three theorems at the end follow from them.

use super::*;

verus! {

#[doc(hidden)]
pub open spec fn spec_rate(rate: Option<NonZeroU64>) -> int {
    match rate { Some(r) => r@ as int, None => 0 }
}

/// A message that started, for the proof of the rate limit.
#[doc(hidden)]
pub ghost struct Started {
    pub at: int,
    pub bytes: int,
}

/// How long a ready stream has waited, for the proof that none starves.
#[doc(hidden)]
pub ghost struct Waited {
    /// Bytes that all streams together sent since it became ready.
    pub bytes: int,
    /// How many streams of its level were ahead when it became ready.
    pub ahead: int,
}

// ---- Rate limit: arithmetic ----

/// The bytes of the messages `from..to`.
#[doc(hidden)]
pub open spec fn total(s: Seq<Started>, from: int, to: int) -> int
    decreases to - from,
{
    if to <= from { 0 } else { total(s, from, to - 1) + s[to - 1].bytes }
}

/// P23. From the start of message `i` to the start of message `j` no more than `rate * (time + 10 ms)` bytes were
/// started, not counting message `j` itself.
#[doc(hidden)]
pub open spec fn within_rate(s: Seq<Started>, rate: int, i: int, j: int) -> bool {
    1_000_000 * total(s, i, j) <= rate * (s[j].at - s[i].at + 10_000)
}

pub(super) open spec fn rate_ok(s: Seq<Started>, rate: int, owed: int) -> bool {
    &&& owed == u128::MAX || forall|i: int| 0 <= i < s.len() ==>
        owed >= rate * (#[trigger] s[i]).at + 1_000_000 * total(s, i, s.len() as int)
    &&& forall|i: int, j: int| 0 <= i <= j < s.len() ==> #[trigger] within_rate(s, rate, i, j)
}

/// What is owed for another rate: the same bytes at time `now`. No limit owes nothing.
#[doc(hidden)]
pub open spec fn spec_rerate(owed: int, rate: int, new_rate: int, now: int) -> int {
    let debt = if owed > now * rate { owed - now * rate } else { 0 };
    let sum = now * new_rate + debt;
    if rate == 0 || new_rate == 0 { 0 } else if sum > u128::MAX { u128::MAX as int } else { sum }
}

/// The first time at which a message may start, 10 ms before `owed / rate`. `NEVER` if no clock gets there.
#[doc(hidden)]
pub open spec fn spec_release(owed: int, rate: int) -> int {
    let start = (owed + rate - 1) / rate;
    if start >= u64::MAX { u64::MAX as int } else if start <= 10_000 { 0 } else { start - 10_000 }
}

/// `next_start = max(next_start, now) + size / rate`, times `rate`. A time after the end of all clocks stays there.
#[doc(hidden)]
pub open spec fn spec_charge(owed: int, rate: int, now: int, message: int) -> int {
    let sum = (if owed >= now * rate { owed } else { now * rate }) + 1_000_000 * message;
    if sum > u128::MAX { u128::MAX as int } else { sum }
}

pub(super) proof fn release_is_right(owed: int, rate: int, now: int)
    requires 0 <= owed <= u128::MAX, 0 < rate <= u64::MAX,
    ensures
        0 <= spec_release(owed, rate) <= NEVER,
        spec_release(owed, rate) < NEVER ==> owed < u128::MAX,
        spec_release(owed, rate) < NEVER && spec_release(owed, rate) <= now ==> owed <= rate * (now + 10_000),
        0 < spec_release(owed, rate) < NEVER && now < spec_release(owed, rate) ==> owed > rate * (now + 10_000),
{
    let q = (owed + rate - 1) / rate;
    assert(q * rate <= owed + rate - 1 < q * rate + rate && 0 <= q) by (nonlinear_arith)
        requires q == (owed + rate - 1) / rate, rate > 0, owed >= 0;
    if q < NEVER {
        assert(q * rate <= 0xFFFF_FFFF_FFFF_FFFE * 0xFFFF_FFFF_FFFF_FFFF) by (nonlinear_arith)
            requires 0 <= q <= 0xFFFF_FFFF_FFFF_FFFE, 0 < rate <= 0xFFFF_FFFF_FFFF_FFFF;
        if q <= now + 10_000 {
            assert(q * rate <= rate * (now + 10_000)) by (nonlinear_arith) requires q <= now + 10_000, rate > 0;
        } else {
            assert(rate * (now + 10_000) <= q * rate - rate) by (nonlinear_arith)
                requires now + 10_000 <= q - 1, rate > 0;
        }
    }
}

pub(super) proof fn total_of_push(s: Seq<Started>, x: Started, from: int, to: int)
    requires 0 <= from, to <= s.len(),
    ensures total(s.push(x), from, to) == total(s, from, to),
    decreases to - from,
{
    if from < to { total_of_push(s, x, from, to - 1); }
}

pub(super) proof fn start_keeps_rate(s: Seq<Started>, rate: int, owed: int, now: int, message: int, new_owed: int)
    requires
        rate_ok(s, rate, owed), 0 <= owed < u128::MAX, owed <= rate * (now + 10_000), message >= 0, rate > 0,
        new_owed == spec_charge(owed, rate, now, message),
    ensures rate_ok(s.push(Started { at: now, bytes: message }), rate, new_owed),
{
    let x = Started { at: now, bytes: message };
    let t = s.push(x);
    let n = s.len() as int;
    assert(now * rate == rate * now) by (nonlinear_arith);
    assert forall|i: int| 0 <= i < t.len() && new_owed != u128::MAX implies
        new_owed >= rate * (#[trigger] t[i]).at + 1_000_000 * total(t, i, t.len() as int) by {
        total_of_push(s, x, i, n);
        if i < n { let _ = s[i]; }
        assert(total(t, i, n + 1) == total(t, i, n) + message);
    }
    assert forall|i: int, j: int| 0 <= i <= j < t.len() implies #[trigger] within_rate(t, rate, i, j) by {
        total_of_push(s, x, i, j);
        if j < n {
            assert(within_rate(s, rate, i, j));
        } else if i < n {
            let a = s[i].at;
            assert(rate * (now - a + 10_000) == rate * (now + 10_000) - rate * a) by (nonlinear_arith);
        } else {
            assert(rate * 10_000 >= 0) by (nonlinear_arith) requires rate > 0;
        }
    }
}

// ---- No starvation: arithmetic ----

/// While a stream of this level is ready, other levels send at most this many times the largest fragment between two
/// turns of the level.
#[doc(hidden)]
pub open spec fn level_wait(level: int) -> int {
    if level == 0 { 3 } else if level == 1 { 10 } else { 11 }
}

/// How long streams wait for one that is ahead of them: the wait of the level and its own fragment.
pub(super) open spec fn turn(level: int, largest: int) -> int { (level_wait(level) + 1) * largest }

/// Limits for the counted bytes of the levels HIGH, NORMAL and LOW.
pub(super) open spec fn counts_ok(high: int, normal: int, low: int, largest: int) -> bool {
    &&& 0 <= high && 0 <= normal && 0 <= low
    &&& normal <= 10 * largest
    &&& low <= 11 * largest
    &&& low > 10 * largest ==> normal == 0
    &&& 8 * high + normal + low <= 21 * largest
}

/// Level `level` sends `n` bytes, which the other levels count if they have something ready.
pub(super) open spec fn count(level: int, sender: int, foreign: int, ready: bool, n: int) -> int {
    if level == sender || !ready { 0 } else { foreign + n }
}

/// The guaranteed share works: the counts stay below their limits, whatever level the rules pick.
pub(super) proof fn counts_stay_ok(
    f: spec_fn(int) -> int, ready: spec_fn(int) -> bool, size: spec_fn(int) -> int, largest: int, sender: int)
    requires
        counts_ok(f(0), f(1), f(2), largest),
        forall|l: int| 0 <= l < 3 && !#[trigger] ready(l) ==> f(l) == 0,
        forall|l: int| 0 <= l < 3 && ready(l) ==> 1 <= #[trigger] size(l) <= largest,
        0 <= sender < 3, ready(sender),
        sender == 0 ==> !(ready(1) && f(1) >= 9 * size(1)),
        sender != 1 && ready(1) && f(1) >= 9 * size(1) ==> false,
        sender != 2 && ready(2) && f(2) >= 9 * size(2) ==> sender == 1 && f(1) >= 9 * size(1),
        sender != 0 && ready(0) ==> f(sender) >= 9 * size(sender),
    ensures ({
        let n = size(sender);
        counts_ok(count(0, sender, f(0), ready(0), n), count(1, sender, f(1), ready(1), n),
            count(2, sender, f(2), ready(2), n), largest)
    }),
{
    let _ = (size(0), size(1), size(2), ready(0), ready(1), ready(2));
}

pub(super) open spec fn waited_ok(w: Waited, level: int, place: int, foreign: int, largest: int) -> bool {
    &&& place <= w.ahead
    &&& w.bytes <= (w.ahead - place) * turn(level, largest) + foreign
}

/// A larger fragment or a better place only makes the bound larger.
pub(super) proof fn waited_is_monotone(w: Waited, level: int, place: int, foreign: int, largest: int, p: int, l: int)
    requires waited_ok(w, level, place, foreign, largest), 0 <= largest <= l, p <= place,
    ensures waited_ok(w, level, p, foreign, l),
{
    let (a, b) = (turn(level, largest), turn(level, l));
    assert(0 <= a <= b) by (nonlinear_arith)
        requires a == (level_wait(level) + 1) * largest, b == (level_wait(level) + 1) * l, 0 <= largest <= l,
            level_wait(level) >= 0;
    assert((w.ahead - place) * a <= (w.ahead - p) * b) by (nonlinear_arith)
        requires 0 <= w.ahead - place <= w.ahead - p, 0 <= a <= b;
}

/// The level sent `n` bytes and its queue moved up by one place.
pub(super) proof fn waited_after_own(w: Waited, level: int, place: int, foreign: int, largest: int, n: int)
    requires
        waited_ok(w, level, place, foreign, largest), foreign <= level_wait(level) * largest, n <= largest,
        0 <= largest,
    ensures waited_ok(Waited { bytes: w.bytes + n, ..w }, level, place - 1, 0, largest),
{
    let t = turn(level, largest);
    assert((w.ahead - (place - 1)) * t == (w.ahead - place) * t + t) by (nonlinear_arith);
    assert(t == level_wait(level) * largest + largest) by (nonlinear_arith)
        requires t == (level_wait(level) + 1) * largest;
}

// ---- State ----

pub(super) open spec fn at(s: Seq<Option<Stream>>, k: int) -> Option<Stream> {
    if 0 <= k < s.len() { s[k] } else { None }
}

pub(super) open spec fn ready_in(s: Option<Stream>, level: int) -> bool {
    s matches Some(x) && x.level.spec_index() == level && x.state is Ready
}

pub(super) open spec fn start_of(x: Stream) -> int { spec_release(x.owed as int, x.rate as int) }

pub(super) open spec fn is_waiting(s: Option<Stream>) -> bool { s matches Some(x) && x.state is Waiting }

/// The queue holds exactly the ready streams of its level.
pub(super) open spec fn queue_ok(s: Seq<Option<Stream>>, q: Seq<u16>, level: int) -> bool {
    &&& forall|i: int| 0 <= i < q.len() ==> ready_in(at(s, #[trigger] q[i] as int), level)
    &&& forall|i: int, j: int| 0 <= i < j < q.len() ==> q[i] != q[j]
    &&& forall|k: u16| ready_in(#[trigger] at(s, k as int), level) ==> q.contains(k)
}

/// The list holds exactly the waiting streams, the latest first.
pub(super) open spec fn waiting_ok(s: Seq<Option<Stream>>, w: Seq<(u64, u16)>) -> bool {
    &&& forall|i: int| 0 <= i < w.len() ==> {
        let x = at(s, (#[trigger] w[i]).1 as int);
        is_waiting(x) && start_of(x->0) == w[i].0
    }
    &&& in_order(w)
    &&& forall|k: u16| is_waiting(#[trigger] at(s, k as int)) ==> exists|i: int| 0 <= i < w.len() && (#[trigger] w[i]).1 == k
}

pub(super) open spec fn stream_ok(x: Stream, clock: int, largest: int) -> bool {
    &&& rate_ok(x.starts@, x.rate as int, x.owed as int)
    &&& match x.state {
        State::Quiet => true,
        State::Ready(o) => o.spec_size() <= largest && (o is Start && x.rate > 0 ==>
            spec_release(x.owed as int, x.rate as int) < NEVER && spec_release(x.owed as int, x.rate as int) <= clock),
        State::Waiting(o) => o.spec_size() <= largest && o is Start && x.rate > 0,
    }
}

/// Stream `key` is now `x`, the others are the same.
pub(super) open spec fn changed(s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, key: u16, x: Option<Stream>) -> bool {
    &&& at(t, key as int) == x
    &&& forall|k: u16| k != key ==> #[trigger] at(t, k as int) == at(s, k as int)
}

/// The queue without this key. The others keep their order.
#[doc(hidden)]
pub open spec fn without(q: Seq<u16>, key: u16) -> Seq<u16> { q.remove(q.index_of(key)) }

pub(super) proof fn queue_removes(s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, q: Seq<u16>, i: int, level: int, x: Option<Stream>)
    requires queue_ok(s, q, level), 0 <= i < q.len(), changed(s, t, q[i], x), !ready_in(x, level),
    ensures queue_ok(t, q.remove(i), level),
{
    let r = q.remove(i);
    assert forall|j: int| 0 <= j < r.len() implies ready_in(at(t, #[trigger] r[j] as int), level) by {
        assert(r[j] == q[if j < i { j } else { j + 1 }]);
    }
    assert forall|k: u16| ready_in(#[trigger] at(t, k as int), level) implies r.contains(k) by {
        assert(q.contains(k));
        let j = choose|j: int| 0 <= j < q.len() && q[j] == k;
        assert(r[if j < i { j } else { j - 1 }] == k);
    }
}

pub(super) proof fn queue_adds(s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, q: Seq<u16>, key: u16, level: int, x: Option<Stream>)
    requires queue_ok(s, q, level), changed(s, t, key, x), !ready_in(at(s, key as int), level), ready_in(x, level),
    ensures queue_ok(t, q.push(key), level),
{
    let r = q.push(key);
    assert forall|k: u16| ready_in(#[trigger] at(t, k as int), level) implies r.contains(k) by {
        if k == key {
            assert(r[q.len() as int] == k);
        } else {
            assert(q.contains(k));
            let j = choose|j: int| 0 <= j < q.len() && q[j] == k;
            assert(r[j] == k);
        }
    }
}

/// A change that leaves a stream in or out of this queue does not matter to it.
pub(super) proof fn queue_stays(s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, q: Seq<u16>, key: u16, level: int, x: Option<Stream>)
    requires queue_ok(s, q, level), changed(s, t, key, x), ready_in(at(s, key as int), level) == ready_in(x, level),
    ensures queue_ok(t, q, level),
{
    assert forall|i: int| 0 <= i < q.len() implies ready_in(at(t, #[trigger] q[i] as int), level) by {
        assert(ready_in(at(s, q[i] as int), level));
    }
    assert forall|k: u16| ready_in(#[trigger] at(t, k as int), level) implies q.contains(k) by {
        assert(ready_in(at(s, k as int), level));
    }
}

pub(super) proof fn waiting_removes(
    s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, w: Seq<(u64, u16)>, i: int, x: Option<Stream>)
    requires waiting_ok(s, w), 0 <= i < w.len(), changed(s, t, w[i].1, x), !is_waiting(x),
    ensures waiting_ok(t, w.remove(i)),
{
    let r = w.remove(i);
    assert forall|j: int| 0 <= j < r.len() implies {
        let y = at(t, (#[trigger] r[j]).1 as int);
        is_waiting(y) && start_of(y->0) == r[j].0
    } by {
        assert(r[j] == w[if j < i { j } else { j + 1 }]);
    }
    assert forall|k: u16| is_waiting(#[trigger] at(t, k as int)) implies
        exists|j: int| 0 <= j < r.len() && (#[trigger] r[j]).1 == k by {
        assert(is_waiting(at(s, k as int)));
        let j = choose|j: int| 0 <= j < w.len() && (#[trigger] w[j]).1 == k;
        assert(r[if j < i { j } else { j - 1 }].1 == k);
    }
}

/// All keys differ, and the times go down.
pub(super) open spec fn in_order(w: Seq<(u64, u16)>) -> bool {
    forall|i: int, j: int| 0 <= i < j < w.len() ==> (#[trigger] w[i]).1 != (#[trigger] w[j]).1 && w[i].0 >= w[j].0
}

proof fn insert_keeps_order(w: Seq<(u64, u16)>, i: int, x: (u64, u16))
    requires
        in_order(w), 0 <= i <= w.len(), forall|j: int| 0 <= j < w.len() ==> (#[trigger] w[j]).1 != x.1,
        i > 0 ==> w[i - 1].0 > x.0, i < w.len() ==> w[i].0 <= x.0,
    ensures in_order(w.insert(i, x)),
{
    let r = w.insert(i, x);
    assert forall|a: int, b: int| 0 <= a < b < r.len() implies
        (#[trigger] r[a]).1 != (#[trigger] r[b]).1 && r[a].0 >= r[b].0 by {
        let (p, q) = (if a < i { a } else { a - 1 }, if b < i { b } else { b - 1 });
        if a == i {
            assert(r[b] == w[q]);
            if q > i { assert(w[i].0 >= w[q].0); }
        } else if b == i {
            assert(r[a] == w[p]);
            if p < i - 1 { assert(w[p].0 >= w[i - 1].0); }
        } else {
            assert(r[a] == w[p] && r[b] == w[q]);
        }
    }
}

pub(super) proof fn waiting_adds(
    s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, w: Seq<(u64, u16)>, i: int, time: u64, key: u16, x: Option<Stream>)
    requires
        waiting_ok(s, w), 0 <= i <= w.len(), changed(s, t, key, x), !is_waiting(at(s, key as int)),
        is_waiting(x), start_of(x->0) == time,
        i > 0 ==> w[i - 1].0 > time, i < w.len() ==> w[i].0 <= time,
    ensures waiting_ok(t, w.insert(i, (time, key))),
{
    let r = w.insert(i, (time, key));
    assert forall|j: int| 0 <= j < r.len() implies {
        let y = at(t, (#[trigger] r[j]).1 as int);
        is_waiting(y) && start_of(y->0) == r[j].0
    } by {
        if j != i { assert(r[j] == w[if j < i { j } else { j - 1 }]); }
    }
    insert_keeps_order(w, i, (time, key));
    assert forall|k: u16| is_waiting(#[trigger] at(t, k as int)) implies
        exists|j: int| 0 <= j < r.len() && (#[trigger] r[j]).1 == k by {
        if k == key {
            assert(r[i].1 == k);
        } else {
            assert(is_waiting(at(s, k as int)));
            let j = choose|j: int| 0 <= j < w.len() && (#[trigger] w[j]).1 == k;
            assert(r[if j < i { j } else { j + 1 }].1 == k);
        }
    }
}

pub(super) proof fn waiting_stays(s: Seq<Option<Stream>>, t: Seq<Option<Stream>>, w: Seq<(u64, u16)>, key: u16, x: Option<Stream>)
    requires
        waiting_ok(s, w), changed(s, t, key, x), is_waiting(at(s, key as int)) == is_waiting(x),
        is_waiting(x) ==> start_of(x->0) == start_of(at(s, key as int)->0),
    ensures waiting_ok(t, w),
{
    assert forall|i: int| 0 <= i < w.len() implies {
        let y = at(t, (#[trigger] w[i]).1 as int);
        is_waiting(y) && start_of(y->0) == w[i].0
    } by {
        assert(is_waiting(at(s, w[i].1 as int)));
    }
    assert forall|k: u16| is_waiting(#[trigger] at(t, k as int)) implies
        exists|i: int| 0 <= i < w.len() && (#[trigger] w[i]).1 == k by {
        assert(is_waiting(at(s, k as int)));
    }
}

/// A stream as the outside sees it.
#[doc(hidden)]
pub ghost struct StreamV {
    pub level: int,
    pub rate: int,
    /// `next_start` of the spec in units of 1 / `rate` microseconds.
    pub owed: int,
    pub offer: Option<Offer>,
    /// It has an offer that no rate limit holds back.
    pub ready: bool,
    pub starts: Seq<Started>,
}

impl StreamV {
    /// The first time at which the stream may start a message.
    pub open spec fn start_time(self) -> int { if self.rate > 0 { spec_release(self.owed, self.rate) } else { 0 } }

    /// What the rate limit counts for the message on offer.
    pub open spec fn started_bytes(self) -> int {
        let (size, message) = (self.offer->0.spec_size(), self.offer->0->Start_message as int);
        if message < size { size } else { message }
    }

    /// It has an offer, and at time `now` no rate limit holds it back.
    pub open spec fn may_send(self, now: int) -> bool {
        &&& self.offer is Some
        &&& self.offer->0 is Start ==> self.start_time() <= now && self.start_time() < u64::MAX
    }

    /// After the first fragment of its offer was sent at time `now`.
    pub open spec fn after_send(self, now: int) -> StreamV {
        let quiet = StreamV { offer: None, ready: false, ..self };
        match self.offer {
            Some(Offer::Start { .. }) if self.rate > 0 => StreamV {
                owed: spec_charge(self.owed, self.rate, now, self.started_bytes()),
                starts: self.starts.push(Started { at: now, bytes: self.started_bytes() }),
                ..quiet
            },
            _ => quiet,
        }
    }
}

impl Scheduler {
    #[doc(hidden)]
    pub open(super) spec fn wf(self) -> bool {
        &&& self.streams@.len() <= 0x1_0000
        &&& 0 <= self.largest@ <= 0xFFFF
        &&& forall|k: u16| (#[trigger] at(self.streams@, k as int)) matches Some(x) ==>
            stream_ok(x, self.clock as int, self.largest@)
        &&& forall|l: int| 0 <= l < 3 ==> #[trigger] self.queue_wf(l)
        &&& waiting_ok(self.streams@, self.waiting@)
        &&& counts_ok(self.foreign(0), self.foreign(1), self.foreign(2), self.largest@)
    }

    pub(super) open spec fn queue_wf(self, l: int) -> bool {
        &&& queue_ok(self.streams@, self.queue(l), l)
        &&& self.queue(l).len() == 0 ==> self.foreign(l) == 0
        &&& forall|i: int| 0 <= i < self.queue(l).len() ==>
            waited_ok((self.waited@)(#[trigger] self.queue(l)[i] as int), l, i, self.foreign(l), self.largest@)
    }

    /// The ready streams of a level, the next one first.
    #[doc(hidden)]
    pub open(super) spec fn queue(self, level: int) -> Seq<u16> { self.queues@[level].keys@ }

    /// Bytes that other levels sent since this one sent or became ready.
    #[doc(hidden)]
    pub open(super) spec fn foreign(self, level: int) -> int { self.queues@[level].foreign as int }

    #[doc(hidden)]
    pub open(super) spec fn waited(self, key: int) -> Waited { (self.waited@)(key) }

    /// The largest fragment that was ever offered.
    #[doc(hidden)]
    pub open(super) spec fn spec_largest(self) -> int { self.largest@ }

    #[doc(hidden)]
    pub open(super) spec fn spec_clock(self) -> int { self.clock as int }

    #[doc(hidden)]
    pub open(super) spec fn stream(self, key: int) -> Option<StreamV> {
        match at(self.streams@, key) {
            None => None,
            Some(x) => Some(StreamV {
                level: x.level.spec_index(),
                rate: x.rate as int,
                owed: x.owed as int,
                offer: match x.state {
                    State::Quiet => None,
                    State::Ready(o) => Some(o),
                    State::Waiting(o) => Some(o),
                },
                ready: x.state is Ready,
                starts: x.starts@,
            }),
        }
    }

    /// Everything but the streams and the two kinds of lists.
    pub(super) open spec fn same_rest(self, o: Self) -> bool {
        self.clock == o.clock && self.largest@ == o.largest@
    }

    /// A change of stream `key` that no queue notices.
    pub(super) proof fn queues_stay(self, o: Self, key: u16, x: Option<Stream>)
        requires
            o.wf(), changed(o.streams@, self.streams@, key, x), self.queues == o.queues, self.waited@ == o.waited@,
            self.largest@ == o.largest@,
            forall|l: int| 0 <= l < 3 ==> ready_in(at(o.streams@, key as int), l) == #[trigger] ready_in(x, l),
        ensures forall|l: int| 0 <= l < 3 ==> #[trigger] self.queue_wf(l),
    {
        assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue_wf(l) by {
            assert(o.queue_wf(l));
            assert(ready_in(at(o.streams@, key as int), l) == ready_in(x, l));
            queue_stays(o.streams@, self.streams@, self.queue(l), key, l, x);
        }
    }

    // ---- What the functions promise, in terms of the outside view ----

    /// All streams but `key` are as before.
    #[doc(hidden)]
    pub open spec fn same_others(self, o: Self, key: u16) -> bool {
        &&& self.spec_clock() == o.spec_clock()
        &&& forall|k: int| k != key ==> #[trigger] self.stream(k) == o.stream(k)
        &&& forall|k: int| k != key ==> #[trigger] self.waited(k) == o.waited(k)
    }

    /// The queues after only stream `key` changed. A stream that stays ready on its level keeps its turn, one that
    /// becomes ready goes to the end, and nobody else loses a place.
    #[doc(hidden)]
    pub open spec fn queues_follow(self, o: Self, key: u16) -> bool {
        &&& forall|l: int| 0 <= l < 3 ==> #[trigger] self.queue(l) == {
            let was = o.is_ready(key as int, l);
            let now = self.is_ready(key as int, l);
            if was && !now { without(o.queue(l), key) }
            else if !was && now { o.queue(l).push(key) }
            else { o.queue(l) }
        }
        &&& forall|l: int| 0 <= l < 3 ==> #[trigger] self.foreign(l)
            == if self.queue(l).len() == 0 { 0 } else { o.foreign(l) }
        &&& forall|l: int| 0 <= l < 3 && !o.is_ready(key as int, l) && #[trigger] self.is_ready(key as int, l) ==>
            self.waited(key as int) == (Waited { bytes: 0, ahead: o.queue(l).len() as int })
        &&& forall|l: int| 0 <= l < 3 && o.is_ready(key as int, l) && #[trigger] self.is_ready(key as int, l) ==>
            self.waited(key as int) == o.waited(key as int)
    }

    /// The stream has another rate and owes the same bytes. It may now have to wait, or no longer.
    #[doc(hidden)]
    pub open spec fn rate_changed(self, o: Self, key: u16, rate: int) -> bool {
        let was = o.stream(key as int)->0;
        let new = StreamV {
            rate, owed: spec_rerate(was.owed, was.rate, rate, o.spec_clock()), starts: Seq::empty(), ..was
        };
        &&& self.stream(key as int) == Some(if was.rate == rate { was } else {
            StreamV { ready: new.may_send(o.spec_clock()), ..new }
        })
        &&& self.same_others(o, key)
        &&& self.queues_follow(o, key)
        &&& self.spec_largest() == o.spec_largest()
    }

    /// The streams that are known and what they have to send, without everything about turns.
    #[doc(hidden)]
    pub open spec fn known(self, key: int) -> Option<Option<Offer>> {
        match self.stream(key) { Some(x) => Some(x.offer), None => None }
    }

    /// Nothing changed in that but for `key`.
    #[doc(hidden)]
    pub open spec fn knows_the_same(self, o: Self, key: int) -> bool {
        forall|k: int| k != key ==> #[trigger] self.known(k) == o.known(k)
    }

    /// The stream has an offer that must wait for its rate limit.
    #[doc(hidden)]
    pub open spec fn waits(self, key: int) -> bool {
        self.stream(key) matches Some(x) && x.offer is Some && !x.ready
    }

    #[doc(hidden)]
    pub open spec fn is_ready(self, key: int, level: int) -> bool {
        self.stream(key) matches Some(x) && x.level == level && x.ready
    }

    pub(super) proof fn others_are_same(self, o: Self, key: u16, x: Option<Stream>)
        requires
            changed(o.streams@, self.streams@, key, x), o.wf(), self.wf(), self.clock == o.clock,
            forall|k: int| k != key ==> #[trigger] self.waited(k) == o.waited(k),
        ensures self.same_others(o, key),
    {
        assert forall|k: int| k != key implies #[trigger] self.stream(k) == o.stream(k) by {
            if 0 <= k <= 0xFFFF { assert(at(self.streams@, k as u16 as int) == at(o.streams@, k as u16 as int)); }
        }
    }

    pub(super) proof fn foreign_of_empty(self, o: Self)
        requires o.wf(),
        ensures forall|l: int| 0 <= l < 3 && o.queue(l).len() == 0 ==> #[trigger] o.foreign(l) == 0,
    {
        assert forall|l: int| 0 <= l < 3 && o.queue(l).len() == 0 implies #[trigger] o.foreign(l) == 0 by {
            assert(o.queue_wf(l));
        }
    }

    /// `a` and `o` differ only in the size of the largest fragment.
    pub(super) proof fn largest_does_not_matter(self, a: Self, o: Self, key: u16)
        requires
            self.same_others(a, key), self.queues_follow(a, key), a.streams == o.streams, a.queues == o.queues,
            a.clock == o.clock, a.waited@ == o.waited@,
        ensures self.same_others(o, key), self.queues_follow(o, key),
    {
        assert forall|k: int| #[trigger] a.stream(k) == o.stream(k) by {}
        assert forall|k: int| #[trigger] a.waited(k) == o.waited(k) by {}
        assert forall|l: int| #[trigger] a.queue(l) == o.queue(l) by {}
        assert forall|l: int| #[trigger] a.foreign(l) == o.foreign(l) by {}
    }

    pub(super) proof fn larger_is_fine(self, o: Self)
        requires
            o.wf(), o.largest@ <= self.largest@ <= 0xFFFF,
            self.streams == o.streams, self.queues == o.queues, self.waiting == o.waiting, self.clock == o.clock,
            self.waited@ == o.waited@,
        ensures self.wf(),
    {
        assert forall|l: int| 0 <= l < 3 implies #[trigger] self.queue_wf(l) by {
            assert(o.queue_wf(l));
            assert forall|i: int| 0 <= i < self.queue(l).len() implies waited_ok(
                (self.waited@)(#[trigger] self.queue(l)[i] as int), l, i, self.foreign(l), self.largest@) by {
                waited_is_monotone((self.waited@)(o.queue(l)[i] as int), l, i, self.foreign(l), o.largest@, i,
                    self.largest@);
            }
        }
    }

    /// Size of the fragment that is next on this level.
    #[doc(hidden)]
    pub open spec fn front_size(self, l: int) -> int {
        self.stream(self.queue(l)[0] as int)->0.offer->0.spec_size()
    }

    /// The guaranteed share: this level has waited long enough and goes before all others.
    #[doc(hidden)]
    pub open spec fn is_due(self, l: int) -> bool {
        0 < l && self.queue(l).len() > 0 && self.foreign(l) >= 9 * self.front_size(l)
    }

    /// The rules of spec section 8: this level sends when `free` packets fit into the congestion window.
    #[doc(hidden)]
    pub open spec fn picks(self, l: int, free: int) -> bool {
        &&& 0 <= l < 3 && self.queue(l).len() > 0 && free > 0
        &&& if self.is_due(1) { l == 1 }
            else if self.is_due(2) { l == 2 }
            else {
                &&& forall|h: int| 0 <= h < l ==> (#[trigger] self.queue(h)).len() == 0
                &&& l > 0 ==> free > 4
            }
    }

    /// Time went on to `now`. Streams whose limit allows a message now are ready, behind those that were before.
    #[doc(hidden)]
    pub open spec fn advanced(self, o: Self, now: int) -> bool {
        &&& self.spec_clock() == if now > o.spec_clock() { now } else { o.spec_clock() }
        &&& forall|k: int| #[trigger] self.stream(k) == match o.stream(k) {
            None => None,
            Some(x) => Some(StreamV {
                ready: x.ready || x.may_send(self.spec_clock()),
                ..x
            }),
        }
        &&& forall|l: int| 0 <= l < 3 ==> o.queue(l).is_prefix_of(#[trigger] self.queue(l))
        &&& forall|l: int| 0 <= l < 3 ==> #[trigger] self.foreign(l) == o.foreign(l)
        &&& forall|k: int| (o.stream(k) matches Some(x) && x.ready) ==> #[trigger] self.waited(k) == o.waited(k)
        &&& self.new_ones_did_not_wait(o)
        &&& self.spec_largest() == o.spec_largest()
    }

    /// Those that came to the end of a queue start with nothing waited.
    #[doc(hidden)]
    pub open spec fn new_ones_did_not_wait(self, o: Self) -> bool {
        forall|l: int, i: int| 0 <= l < 3 && o.queue(l).len() <= i < self.queue(l).len() ==>
            self.waited(#[trigger] self.queue(l)[i] as int) == (Waited { bytes: 0, ahead: i })
    }

    /// The front stream of level `l` sent its fragment.
    #[doc(hidden)]
    pub open spec fn sent(self, o: Self, l: int) -> bool {
        let key = o.queue(l)[0] as int;
        let n = o.front_size(l);
        &&& self.spec_clock() == o.spec_clock()
        &&& self.spec_largest() == o.spec_largest()
        &&& self.stream(key) == Some(o.stream(key)->0.after_send(o.spec_clock()))
        &&& forall|k: int| k != key ==> #[trigger] self.stream(k) == o.stream(k)
        &&& forall|m: int| 0 <= m < 3 ==> #[trigger] self.queue(m)
            == if m == l { o.queue(m).subrange(1, o.queue(m).len() as int) } else { o.queue(m) }
        &&& forall|m: int| 0 <= m < 3 ==> #[trigger] self.foreign(m)
            == if m == l || o.queue(m).len() == 0 { 0 } else { o.foreign(m) + n }
        &&& forall|k: int| k != key ==> #[trigger] self.waited(k)
            == (Waited { bytes: o.waited(k).bytes + n, ..o.waited(k) })
    }

    /// What `pick` answers and does.
    #[doc(hidden)]
    pub open spec fn picked(self, o: Self, free: int, room: int, r: Next) -> bool {
        match r {
            Next::Idle => self == o && forall|l: int| 0 <= l < 3 ==> (#[trigger] o.queue(l)).len() == 0,
            Next::Blocked => {
                &&& self == o
                &&& exists|l: int| 0 <= l < 3 && (#[trigger] o.queue(l)).len() > 0
                &&& forall|l: int| !#[trigger] o.picks(l, free)
            },
            Next::NoRoom => self == o && exists|l: int| #[trigger] o.picks(l, free) && o.front_size(l) > room,
            Next::Send(key) => exists|l: int| {
                &&& #[trigger] o.picks(l, free)
                &&& o.front_size(l) <= room
                &&& key == o.queue(l)[0]
                &&& self.sent(o, l)
            },
        }
    }

    #[doc(hidden)]
    pub open(super) spec fn deadline(self) -> Option<int> {
        if self.waiting@.len() == 0 || self.waiting@.last().0 == NEVER { None } else { Some(self.waiting@.last().0 as int) }
    }

    /// Some streams became ready, nothing else changed.
    pub(super) open spec fn moved_on(self, o: Self) -> bool {
        &&& forall|k: int| #[trigger] self.stream(k) == match o.stream(k) {
            None => None,
            Some(x) => Some(StreamV { ready: self.stream(k)->0.ready, ..x }),
        }
        &&& forall|k: int| (#[trigger] self.stream(k)) is Some && self.stream(k)->0.ready ==> {
            let x = self.stream(k)->0;
            x.offer is Some && (o.stream(k)->0.ready || x.start_time() <= self.clock && x.start_time() < NEVER)
        }
        &&& forall|k: int| o.stream(k) is Some && o.stream(k)->0.ready ==> (#[trigger] self.stream(k))->0.ready
        &&& forall|k: int| o.stream(k) is Some && o.stream(k)->0.ready ==> #[trigger] self.waited(k) == o.waited(k)
        &&& forall|l: int| 0 <= l < 3 ==> o.queue(l).is_prefix_of(#[trigger] self.queue(l))
        &&& forall|l: int| 0 <= l < 3 ==> #[trigger] self.foreign(l) == o.foreign(l)
        &&& self.new_ones_did_not_wait(o)
        &&& self.largest@ == o.largest@
    }

    /// One more stream became ready.
    pub(super) proof fn next_moved_on(self, before: Self, o: Self, key: u16)
        requires
            before.moved_on(o), before.waits(key as int), self.clock == before.clock,
            self.stream(key as int) == Some(StreamV { ready: true, ..before.stream(key as int)->0 }),
            self.stream(key as int)->0.start_time() <= self.clock, self.stream(key as int)->0.start_time() < NEVER,
            self.same_others(before, key),
            forall|l: int| 0 <= l < 3 ==> before.queue(l).is_prefix_of(#[trigger] self.queue(l)),
            self.new_ones_did_not_wait(before), before.wf(), self.largest@ == before.largest@,
            forall|l: int| 0 <= l < 3 ==> #[trigger] self.foreign(l) == before.foreign(l),
        ensures self.moved_on(o),
    {
        assert(before.stream(key as int) is Some && !before.stream(key as int)->0.ready);
        assert forall|l: int| 0 <= l < 3 implies o.queue(l).is_prefix_of(#[trigger] self.queue(l)) by {
            assert(o.queue(l).is_prefix_of(before.queue(l)));
        }
        assert forall|l: int| 0 <= l < 3 implies #[trigger] self.foreign(l) == o.foreign(l) by {
            assert(before.foreign(l) == o.foreign(l));
        }
        assert forall|k: int| o.stream(k) is Some && o.stream(k)->0.ready implies
            (#[trigger] self.stream(k))->0.ready by {
            assert(before.stream(k)->0.ready);
        }
        assert forall|k: int| o.stream(k) is Some && o.stream(k)->0.ready implies
            #[trigger] self.waited(k) == o.waited(k) by {
            assert(before.stream(k)->0.ready);
            assert(before.waited(k) == o.waited(k));
        }
        assert forall|l: int, i: int| 0 <= l < 3 && o.queue(l).len() <= i < self.queue(l).len() implies
            self.waited(#[trigger] self.queue(l)[i] as int) == (Waited { bytes: 0, ahead: i }) by {
            let q = before.queue(l);
            if i < q.len() {
                assert(self.queue(l)[i] == q[i]);
                assert(q.contains(q[i]));
                before.ready_is_queued(q[i], l);
                assert(before.stream(q[i] as int)->0.ready);
            }
        }
        assert forall|k: int| #[trigger] self.stream(k) == match o.stream(k) {
            None => None,
            Some(y) => Some(StreamV { ready: self.stream(k)->0.ready, ..y }),
        } by {
            let _ = before.stream(k);
        }
        assert forall|k: int| (#[trigger] self.stream(k)) is Some && self.stream(k)->0.ready implies {
            let y = self.stream(k)->0;
            &&& y.offer is Some
            &&& o.stream(k)->0.ready || y.start_time() <= self.clock && y.start_time() < NEVER
        } by {
            if k != key { assert(before.stream(k) == self.stream(k)); }
        }
    }

    pub(super) proof fn front_is_fine(self, l: int)
        requires self.wf(), 0 <= l < 3,
        ensures
            self.queue(l).len() == 0 ==> self.foreign(l) == 0,
            self.queue(l).len() > 0 ==> 1 <= self.front_size(l) <= self.largest@,
    {
        assert(self.queue_wf(l));
        if self.queue(l).len() > 0 {
            assert(ready_in(at(self.streams@, self.queue(l)[0] as int), l));
        }
    }

    // ---- The theorems. They hold in every state that can be reached ----

    /// P22 for a level: while it has data ready, the others send at most 3, 10 or 11 times the largest fragment
    /// (HIGH, NORMAL, LOW) before its next turn.
    pub proof fn no_level_starves(self, l: int)
        requires self.wf(), 0 <= l < 3,
        ensures self.foreign(l) <= level_wait(l) * self.spec_largest(), 0 <= self.spec_largest() <= 0xFFFF,
    {
    }

    /// P22 for a stream: since stream number `i` of a queue became ready, all streams together sent at most this many
    /// bytes. The bound depends only on how many were ahead of it in the beginning, so its turn comes.
    pub proof fn no_stream_starves(self, l: int, i: int)
        requires self.wf(), 0 <= l < 3, 0 <= i < self.queue(l).len(),
        ensures ({
            let w = self.waited(self.queue(l)[i] as int);
            &&& i <= w.ahead
            &&& w.bytes <= ((w.ahead - i) * (level_wait(l) + 1) + level_wait(l)) * self.spec_largest()
        }),
    {
        assert(self.queue_wf(l));
        let w = self.waited(self.queue(l)[i] as int);
        let (a, t, f) = (w.ahead - i, level_wait(l), self.largest@);
        assert(waited_ok(w, l, i, self.foreign(l), f));
        assert(a * ((t + 1) * f) + t * f == (a * (t + 1) + t) * f) by (nonlinear_arith);
    }

    /// A ready stream stands in the queue of its level.
    pub proof fn ready_is_queued(self, key: u16, l: int)
        requires self.wf(), 0 <= l < 3,
        ensures self.is_ready(key as int, l) <==> self.queue(l).contains(key),
    {
        assert(self.queue_wf(l));
        assert(ready_in(at(self.streams@, key as int), l) == self.is_ready(key as int, l));
        if self.queue(l).contains(key) {
            let i = choose|i: int| 0 <= i < self.queue(l).len() && self.queue(l)[i] == key;
            assert(ready_in(at(self.streams@, self.queue(l)[i] as int), l));
        }
    }

    /// P23: from the start of message `i` of a stream to the start of its message `j`, the messages that started have
    /// at most `rate * (time + 10 ms)` bytes together, without message `j`. This is about all messages since the rate
    /// was set. A new rate keeps what is owed (`spec_rerate`), only no limit at all forgets it.
    pub proof fn rate_limit_holds(self, key: int, i: int, j: int)
        requires
            self.wf(), self.stream(key) is Some, 0 <= i <= j < self.stream(key)->0.starts.len(),
        ensures within_rate(self.stream(key)->0.starts, self.stream(key)->0.rate, i, j),
    {
        assert(at(self.streams@, key as u16 as int) is Some);
    }
}

} // verus!
