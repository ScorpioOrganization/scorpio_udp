//! The send scheduler: levels, turns, guaranteed share, reserve, rate limit per stream.

use proptest::prelude::*;
use scorpio_udp_core::scheduler::Level::{High, Low, Normal};
use scorpio_udp_core::scheduler::{Level, Next, Offer, Scheduler};
use std::collections::BTreeMap;
use std::num::NonZeroU64;

/// Enough room in the window and in the packet.
const FREE: usize = 100;
const ROOM: usize = 1200;
const LEVELS: [Level; 3] = [High, Normal, Low];

fn more(bytes: u16) -> Option<Offer> {
    Some(Offer::Continue { bytes })
}

fn start(bytes: u16, message: usize) -> Option<Offer> {
    Some(Offer::Start { bytes, message })
}

fn rate(bytes_per_second: u64) -> Option<NonZeroU64> {
    NonZeroU64::new(bytes_per_second)
}

/// Streams 0, 1, 2, ... with these levels and no rate limit.
fn streams(levels: &[Level]) -> Scheduler {
    let mut s = Scheduler::new();
    for (key, &level) in levels.iter().enumerate() {
        assert!(s.add(key as u16, level, None));
    }
    s
}

/// Offers the same fragments again after each pick, so the streams are always busy.
fn busy(s: &mut Scheduler, sizes: &[u16], count: usize) -> Vec<u16> {
    let mut picked = vec![];
    for (key, &bytes) in sizes.iter().enumerate() {
        s.offer(key as u16, more(bytes));
    }
    for _ in 0..count {
        let Next::Send(key) = s.next(0, FREE, ROOM) else { panic!("nothing to send") };
        s.offer(key, more(sizes[key as usize]));
        picked.push(key);
    }
    picked
}

#[test]
fn nothing_to_send() {
    let mut s = streams(&[High, Normal]);
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), None);
}

#[test]
fn an_offer_is_used_once() {
    let mut s = streams(&[Normal]);
    s.offer(0, more(100));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
}

#[test]
fn highest_level_goes_first() {
    let mut s = streams(&[Low, Normal, High]);
    for key in 0..3 {
        s.offer(key, more(100));
    }
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(2));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(1));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
}

#[test]
fn streams_of_a_level_take_turns() {
    assert_eq!(busy(&mut streams(&[Normal; 3]), &[1000, 10, 500], 7), [0, 1, 2, 0, 1, 2, 0]);
}

#[test]
fn lower_level_goes_after_nine_times_its_fragment() {
    let picked = busy(&mut streams(&[High, Low]), &[100, 100], 20);
    assert_eq!(picked, [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let picked = busy(&mut streams(&[High, Low]), &[300, 100], 8);
    assert_eq!(picked, [0, 0, 0, 1, 0, 0, 0, 1]);
}

#[test]
fn normal_goes_before_low_when_both_are_due() {
    let picked = busy(&mut streams(&[High, Normal, Low]), &[900, 100, 100], 7);
    assert_eq!(picked, [0, 1, 2, 0, 1, 2, 0]);
}

#[test]
fn a_level_counts_only_while_it_has_data() {
    let mut s = streams(&[High, Low]);
    for _ in 0..20 {
        s.offer(0, more(1000));
        assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    }
    s.offer(1, more(100));
    s.offer(0, more(1000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0), "LOW has not waited yet");
    s.offer(1, None);
    s.offer(1, more(100));
    s.offer(0, more(1000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0), "LOW had nothing to send in between");
    s.offer(0, more(1000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(1));
}

#[test]
fn last_four_packets_of_the_window_are_reserved() {
    for level in [Normal, Low] {
        let mut s = streams(&[level, High]);
        s.offer(0, more(100));
        assert_eq!(s.next(0, 4, ROOM), Next::Blocked);
        s.offer(1, more(100));
        assert_eq!(s.next(0, 0, ROOM), Next::Blocked);
        assert_eq!(s.next(0, 1, ROOM), Next::Send(1));
        assert_eq!(s.next(0, 5, ROOM), Next::Send(0));
    }
}

#[test]
fn a_due_level_may_use_the_reserve() {
    let mut s = streams(&[High, Normal]);
    s.offer(1, more(100));
    s.offer(0, more(900));
    assert_eq!(s.next(0, 1, ROOM), Next::Send(0));
    assert_eq!(s.next(0, 0, ROOM), Next::Blocked);
    assert_eq!(s.next(0, 1, ROOM), Next::Send(1));
}

#[test]
fn a_fragment_that_does_not_fit_waits_for_the_next_packet() {
    let mut s = streams(&[High, Normal]);
    s.offer(0, more(500));
    s.offer(1, more(10));
    assert_eq!(s.next(0, FREE, 499), Next::NoRoom);
    assert_eq!(s.next(0, FREE, 499), Next::NoRoom);
    assert_eq!(s.next(0, FREE, 500), Next::Send(0));
    assert_eq!(s.next(0, FREE, 499), Next::Send(1));
}

#[test]
fn a_replaced_offer_keeps_its_turn() {
    let mut s = streams(&[Normal; 3]);
    for key in 0..3 {
        s.offer(key, more(100));
    }
    s.offer(0, start(1000, 5000));
    assert_eq!(s.next(0, FREE, 999), Next::NoRoom);
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
}

#[test]
fn withdrawing_an_offer_loses_no_turn_of_others() {
    let mut s = streams(&[Normal; 4]);
    for key in 0..4 {
        s.offer(key, more(100));
    }
    s.offer(0, None);
    s.offer(2, None);
    s.offer(0, more(100));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(1));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(3));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
}

#[test]
fn level_can_change_while_data_waits() {
    let mut s = streams(&[Normal, Normal, Low]);
    for key in 0..3 {
        s.offer(key, more(100));
    }
    assert!(s.set_level(2, High));
    assert!(s.set_level(0, Low));
    assert!(s.set_level(1, Normal));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(2));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(1));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
}

#[test]
fn removed_stream_sends_nothing() {
    let mut s = streams(&[Normal; 2]);
    s.offer(0, more(100));
    s.offer(1, more(100));
    assert!(s.remove(0));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(1));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    assert!(s.add(0, High, None));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
}

#[test]
fn unknown_and_known_keys() {
    let mut s = streams(&[Normal]);
    assert!(!s.add(0, High, None));
    assert!(!s.offer(1, more(1)));
    assert!(!s.offer(u16::MAX, None));
    assert!(!s.remove(7));
    assert!(!s.set_level(7, High));
    assert!(!s.set_rate(0, 7, None));
    assert!(s.add(u16::MAX, Low, None));
    assert!(s.offer(u16::MAX, more(1)));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(u16::MAX));
}

#[test]
fn a_fragment_of_size_zero_counts_as_one() {
    let picked = busy(&mut streams(&[High, Normal, Low]), &[0, 0, 0], 12);
    assert_eq!(picked, [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0]);
}

#[test]
fn rate_limit_with_ten_milliseconds_of_burst() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1000));
    // 100 bytes at 1000 bytes/s are 100 ms. The next message may start 10 ms before they are over.
    s.offer(0, start(100, 100));
    assert_eq!(s.next(1_000_000, FREE, ROOM), Next::Send(0));
    s.offer(0, start(100, 100));
    assert_eq!(s.next(1_089_999, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(1_090_000));
    assert_eq!(s.next(1_090_000, FREE, ROOM), Next::Send(0));
    s.offer(0, start(100, 100));
    assert_eq!(s.next(1_090_000, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(1_190_000));
}

#[test]
fn small_messages_may_use_the_burst_at_once() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(100_000));
    let mut sent = 0;
    s.offer(0, start(100, 100));
    while s.next(0, FREE, ROOM) == Next::Send(0) {
        sent += 1;
        s.offer(0, start(100, 100));
    }
    assert_eq!(sent, 11, "10 ms are 1000 bytes, plus one message");
}

#[test]
fn a_started_message_and_resends_ignore_the_limit() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1));
    s.offer(0, start(1000, 2000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    for _ in 0..3 {
        s.offer(0, more(1000));
        assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    }
    s.offer(0, start(10, 10));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    s.offer(0, more(1000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0), "a resend while the next message waits");
    s.offer(0, start(10, 10));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(2_000_000_000 - 10_000));
}

#[test]
fn waiting_messages_start_in_the_order_of_their_times() {
    let mut s = Scheduler::new();
    for (key, bytes) in [(0, 300), (1, 100), (2, 200), (3, 100)] {
        s.add(key, Normal, rate(1000));
        s.offer(key, start(bytes, bytes as usize));
        assert_eq!(s.next(0, FREE, ROOM), Next::Send(key));
        s.offer(key, start(bytes, bytes as usize));
    }
    let mut order = vec![];
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    while let Some(now) = s.next_deadline() {
        while let Next::Send(key) = s.next(now, FREE, ROOM) {
            order.push((now, key));
        }
    }
    assert_eq!(order, [(90_000, 1), (90_000, 3), (190_000, 2), (290_000, 0)]);
}

#[test]
fn a_waiting_offer_can_change_or_go() {
    let mut s = Scheduler::new();
    for key in 0..2 {
        s.add(key, Normal, rate(1000));
        s.offer(key, start(100, 100));
        assert_eq!(s.next(0, FREE, ROOM), Next::Send(key));
        s.offer(key, start(100, 100));
    }
    s.offer(0, start(200, 200));
    s.offer(1, None);
    assert_eq!(s.next(90_000, FREE, 199), Next::NoRoom);
    assert_eq!(s.next(90_000, FREE, 200), Next::Send(0));
    assert_eq!(s.next(90_000, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), None);
    s.offer(0, start(1, 1));
    assert!(s.set_level(0, High));
    assert!(s.next_deadline().is_some());
    assert!(s.remove(0));
    assert_eq!(s.next_deadline(), None);
}

#[test]
fn a_new_rate_keeps_the_bytes_that_are_owed() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1));
    s.offer(0, start(1000, 1_000_000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    s.offer(0, start(1000, 1000));
    assert!(s.set_rate(0, 0, rate(1)));
    assert_eq!(s.next_deadline(), Some(1_000_000_000_000 - 10_000), "11 days");
    assert!(s.set_rate(0, 0, rate(1_000_000)));
    assert_eq!(s.next_deadline(), Some(1_000_000 - 10_000), "a better rate pays faster");
    assert!(s.set_rate(500_000, 0, rate(500_000)));
    assert_eq!(s.next_deadline(), Some(1_500_000 - 10_000), "half is paid");
    assert!(s.set_rate(500_000, 0, None));
    assert_eq!(s.next(500_000, FREE, ROOM), Next::Send(0));
    assert_eq!(s.next_deadline(), None);
}

#[test]
fn the_old_rate_pays_until_the_change() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1_000_000));
    s.offer(0, start(1000, 1_000_000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    // Nobody asked for 10 s, and all is paid.
    assert!(s.set_rate(10_000_000, 0, rate(1000)));
    s.offer(0, start(100, 10_000_000));
    assert_eq!(s.next(10_000_000, FREE, ROOM), Next::Send(0));
    s.offer(0, start(100, 100));
    // After 10 s more only 10 kB are paid. The rest takes 9.99 s with the new rate.
    assert!(s.set_rate(20_000_000, 0, rate(1_000_000)));
    assert_eq!(s.next(20_000_000, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(29_990_000 - 10_000));
}

#[test]
fn a_ready_stream_waits_after_its_rate_went_down() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(100_000));
    s.offer(0, start(500, 500));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    s.offer(0, start(500, 500));
    assert!(s.set_rate(0, 0, rate(1000)));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(490_000));
    s.offer(0, more(500));
    assert!(s.set_rate(0, 0, rate(1)));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
}

#[test]
fn changing_the_rate_all_the_time_does_not_lift_the_limit() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1000));
    let mut sent = 0;
    for i in 0..1000 {
        s.set_rate(i * 10_000, 0, rate(1000 + i % 2));
        s.offer(0, start(100, 100));
        while s.next(i * 10_000, FREE, ROOM) == Next::Send(0) {
            sent += 100;
            s.offer(0, start(100, 100));
        }
    }
    assert!((9_900..=10_200).contains(&sent), "{sent} bytes in 10 s");
}

#[test]
fn a_message_counts_at_least_its_first_fragment() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1000));
    for message in [0, 99] {
        s.set_rate(0, 0, None);
        s.set_rate(0, 0, rate(1000));
        s.offer(0, start(100, message));
        assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
        s.offer(0, start(100, message));
        assert_eq!(s.next_deadline(), Some(90_000));
    }
}

#[test]
fn asking_with_a_closed_window_moves_the_deadline() {
    let mut s = Scheduler::new();
    for (key, bytes) in [(0, 100), (1, 200)] {
        s.add(key, Normal, rate(1000));
        s.offer(key, start(bytes, 0));
        s.next(0, FREE, ROOM);
        s.offer(key, start(bytes, 0));
    }
    assert_eq!(s.next_deadline(), Some(90_000));
    assert_eq!(s.next(100_000, 0, 0), Next::Blocked);
    assert_eq!(s.next_deadline(), Some(190_000));
}

#[test]
fn a_blocked_window_does_not_wake_the_caller() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1000));
    s.offer(0, start(100, 100));
    s.next(0, FREE, ROOM);
    s.offer(0, start(100, 100));
    assert_eq!(s.next(90_000, 0, ROOM), Next::Blocked);
    assert_eq!(s.next_deadline(), None);
}

#[test]
fn time_never_overflows() {
    for r in [1, 3, u64::MAX] {
        let mut s = Scheduler::new();
        s.add(0, Normal, rate(r));
        s.offer(0, start(1, usize::MAX));
        assert_eq!(s.next(u64::MAX - 5, FREE, ROOM), Next::Send(0));
        s.offer(0, start(1, usize::MAX));
        assert_eq!(s.next(u64::MAX - 5, FREE, ROOM), Next::Idle, "rate {r}");
        assert_eq!(s.next(u64::MAX, FREE, ROOM), Next::Idle, "rate {r}");
        assert_eq!(s.next_deadline(), None, "never");
        s.offer(0, more(1));
        assert_eq!(s.next(u64::MAX, FREE, ROOM), Next::Send(0));
    }
}

#[test]
fn a_clock_that_jumps_back_does_not_lift_the_limit() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(1000));
    s.offer(0, start(100, 100));
    assert_eq!(s.next(1_000_000, FREE, ROOM), Next::Send(0));
    s.offer(0, start(100, 100));
    assert_eq!(s.next(0, FREE, ROOM), Next::Idle);
    assert_eq!(s.next_deadline(), Some(1_090_000));
    s.set_rate(0, 0, None);
    s.set_rate(0, 0, rate(2000));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    s.offer(0, start(100, 100));
    assert_eq!(s.next_deadline(), Some(1_040_000), "charged at the latest time seen");
}

#[test]
fn a_start_time_between_two_microseconds_is_rounded_up() {
    let mut s = Scheduler::new();
    s.add(0, Normal, rate(3));
    s.offer(0, start(1, 1));
    assert_eq!(s.next(0, FREE, ROOM), Next::Send(0));
    s.offer(0, start(1, 1));
    assert_eq!(s.next(323_333, FREE, ROOM), Next::Idle, "333333.3 - 10000 is not reached yet");
    assert_eq!(s.next_deadline(), Some(323_334));
    assert_eq!(s.next(323_334, FREE, ROOM), Next::Send(0));
}

#[test]
fn high_rates_lose_nothing_to_rounding() {
    // 3 bytes at 7 MB/s are less than half a microsecond.
    let (mut s, mut bytes) = (Scheduler::new(), 0);
    s.add(0, Normal, rate(7_000_000));
    s.offer(0, start(3, 3));
    for now in 0..100_000 {
        while s.next(now, FREE, ROOM) == Next::Send(0) {
            bytes += 3;
            s.offer(0, start(3, 3));
        }
    }
    assert!((769_990..=770_003).contains(&bytes), "{bytes} in 110 ms");
}

/// The rules of spec section 8, written as slow and simple as possible.
#[derive(Default)]
struct Simple {
    streams: BTreeMap<u16, SimpleStream>,
    foreign: [usize; 3],
    turn: u64,
}

struct SimpleStream {
    level: usize,
    rate: Option<u64>,
    /// Millionths of a byte that were started and are not paid at time `paid`.
    debt: u128,
    paid: u64,
    /// When it began to wait. Equal times go in this order.
    asked: u64,
    offer: Option<Offer>,
    /// When it got into the queue of its level.
    turn: Option<u64>,
}

impl SimpleStream {
    /// The rate pays the debt while time goes on.
    fn pay(&mut self, now: u64) {
        self.debt = self.debt.saturating_sub(self.rate.unwrap_or(0) as u128 * (now - self.paid) as u128);
        self.paid = now;
    }

    /// The time at which no more is owed than the rate pays in 10 ms.
    fn may_start(&self) -> u64 {
        match (self.rate, self.offer) {
            (Some(rate), Some(Offer::Start { .. })) => {
                let too_much = self.debt.saturating_sub(rate as u128 * 10_000);
                self.paid + too_much.div_ceil(rate as u128) as u64
            }
            _ => 0,
        }
    }
}

impl Simple {
    fn ready(&mut self, now: u64) {
        // Streams whose time has come queue up in the order of these times.
        let mut new: Vec<_> = self.streams.iter_mut().filter(|(_, s)| s.turn.is_none() && s.offer.is_some()).collect();
        new.sort_by_key(|(_, s)| (s.may_start(), s.asked));
        for (_, s) in new {
            if s.may_start() <= now {
                self.turn += 1;
                s.turn = Some(self.turn);
            }
        }
        for l in 0..3 {
            if self.front(l).is_none() {
                self.foreign[l] = 0;
            }
        }
    }

    fn front(&self, level: usize) -> Option<(u16, usize)> {
        let ready = self.streams.iter().filter(|(_, s)| s.level == level && s.turn.is_some());
        ready.min_by_key(|(_, s)| s.turn).map(|(&k, s)| (k, size(s.offer.unwrap())))
    }

    fn next(&mut self, now: u64, free: usize, room: usize) -> Next {
        self.ready(now);
        let front = [0, 1, 2].map(|l| self.front(l));
        let due = |l: usize| l > 0 && front[l].is_some_and(|(_, n)| self.foreign[l] >= 9 * n);
        let order = [1, 2].into_iter().filter(|&l| due(l)).chain(0..3);
        let mut order = order.filter(|&l| front[l].is_some()).peekable();
        if order.peek().is_none() {
            return Next::Idle;
        }
        let Some(l) = order.find(|&l| free > if l == 0 || due(l) { 0 } else { 4 }) else { return Next::Blocked };
        let (key, n) = front[l].unwrap();
        if n > room {
            return Next::NoRoom;
        }
        for o in 0..3 {
            self.foreign[o] = if o == l || front[o].is_none() { 0 } else { self.foreign[o] + n };
        }
        let s = self.streams.get_mut(&key).unwrap();
        if let (Some(Offer::Start { message, .. }), Some(_)) = (s.offer, s.rate) {
            s.pay(now);
            s.debt += message.max(n) as u128 * 1_000_000;
        }
        (s.offer, s.turn) = (None, None);
        Next::Send(key)
    }
}

fn size(o: Offer) -> usize {
    match o {
        Offer::Continue { bytes } | Offer::Start { bytes, .. } => bytes.max(1) as usize,
    }
}

#[derive(Clone, Debug)]
enum Event {
    Add(u16, usize, Option<u64>),
    Remove(u16),
    Level(u16, usize),
    Rate(u64, u16, Option<u64>),
    Offer(u16, Option<Offer>),
    Next(u64, usize, usize),
}

fn event() -> impl Strategy<Value = Event> {
    let rates = || prop_oneof![1 => Just(None), 2 => (6u32..20, 0u64..50).prop_map(|(p, r)| Some((1 << p) + r))];
    // A few sizes come often, so that several streams wait for the same time.
    let bytes = || prop_oneof![0u16..1200, Just(100), Just(200)];
    let offer = prop_oneof![
        1 => Just(None),
        4 => bytes().prop_map(more),
        4 => (bytes(), 0usize..3).prop_map(|(b, n)| start(b, b as usize + n * 1000)),
    ];
    prop_oneof![
        2 => (0u16..8, 0usize..3, rates()).prop_map(|(k, l, r)| Event::Add(k, l, r)),
        1 => (0u16..8).prop_map(Event::Remove),
        1 => (0u16..8, 0usize..3).prop_map(|(k, l)| Event::Level(k, l)),
        1 => (0u64..50_000, 0u16..8, rates()).prop_map(|(t, k, r)| Event::Rate(t, k, r)),
        12 => (0u16..8, offer).prop_map(|(k, o)| Event::Offer(k, o)),
        20 => (prop_oneof![Just(0u64), 0u64..100_000], prop_oneof![0usize..8, Just(FREE)], prop_oneof![1 => 0..ROOM, 3 => Just(ROOM)])
            .prop_map(|(t, f, r)| Event::Next(t, f, r)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    #[test]
    fn chooses_like_the_simple_version(events in proptest::collection::vec(event(), 1..300)) {
        let (mut s, mut simple, mut now) = (Scheduler::new(), Simple::default(), 0);
        for e in events {
            match e {
                Event::Add(k, level, r) => {
                    let new = !simple.streams.contains_key(&k);
                    prop_assert_eq!(s.add(k, LEVELS[level], r.and_then(NonZeroU64::new)), new);
                    if new {
                        let stream = SimpleStream { level, rate: r, debt: 0, paid: now, asked: 0, offer: None, turn: None };
                        simple.streams.insert(k, stream);
                    }
                }
                Event::Remove(k) => {
                    prop_assert_eq!(s.remove(k), simple.streams.remove(&k).is_some());
                    simple.ready(now);
                }
                Event::Level(k, level) => {
                    let known = simple.streams.get_mut(&k);
                    prop_assert_eq!(s.set_level(k, LEVELS[level]), known.is_some());
                    if let Some(x) = known.filter(|x| x.level != level) {
                        x.level = level;
                        if x.turn.take().is_some() {
                            simple.turn += 1;
                            x.turn = Some(simple.turn);
                        }
                    }
                    simple.ready(now);
                }
                Event::Rate(later, k, r) => {
                    if simple.streams.contains_key(&k) {
                        now += later;
                        simple.ready(now);
                    }
                    let known = simple.streams.get_mut(&k);
                    prop_assert_eq!(s.set_rate(now, k, r.and_then(NonZeroU64::new)), known.is_some());
                    if let Some(x) = known.filter(|x| x.rate != r) {
                        x.pay(now);
                        x.debt = if x.rate.is_some() && r.is_some() { x.debt } else { 0 };
                        x.rate = r;
                        simple.turn += 1;
                        x.asked = simple.turn;
                        if x.may_start() > now {
                            x.turn = None;
                        }
                    }
                    simple.ready(now);
                }
                Event::Offer(k, offer) => {
                    let known = simple.streams.get_mut(&k);
                    prop_assert_eq!(s.offer(k, offer), known.is_some());
                    if let Some(x) = known {
                        let waited = x.offer.is_some() && x.turn.is_none();
                        x.offer = offer;
                        if offer.is_none() || x.may_start() > now {
                            x.turn = None;
                        }
                        if !waited {
                            simple.turn += 1;
                            x.asked = simple.turn;
                        }
                    }
                    simple.ready(now);
                }
                Event::Next(later, free, room) => {
                    now += later;
                    prop_assert_eq!(s.next(now, free, room), simple.next(now, free, room));
                    prop_assert!(s.next_deadline().is_none_or(|t| t > now), "busy loop");
                }
            }
        }
    }
}

/// The link simulation of `scheduler_model.py` with all levels busy: shares of 80, 10 and 10 percent.
#[test]
fn shares_on_a_full_link() {
    const FRAGMENT: u16 = 107;
    for (window, rtt, per_level, fills) in [(32, 1_000, 1, false), (40, 2_000_000, 5, true), (100, 2_000_000, 3, false)]
    {
        let levels: Vec<Level> = LEVELS.iter().flat_map(|&l| vec![l; per_level]).collect();
        let mut s = streams(&levels);
        for key in 0..levels.len() {
            s.offer(key as u16, start(FRAGMENT, FRAGMENT as usize));
        }
        let (mut now, mut flying, mut sent, mut blocked) = (0, Vec::new(), [0; 3], false);
        while sent.iter().sum::<usize>() < 10_000 {
            flying.retain(|&t| t > now);
            let answer = s.next(now, window - flying.len(), FRAGMENT as usize - 1);
            assert!(matches!(answer, Next::NoRoom | Next::Blocked), "{answer:?}");
            match s.next(now, window - flying.len(), FRAGMENT as usize) {
                Next::Send(key) => {
                    sent[key as usize / per_level] += 1;
                    s.offer(key, start(FRAGMENT, FRAGMENT as usize));
                    now += FRAGMENT as u64 * 1_000_000 / 4000;
                    flying.push(now + rtt);
                }
                Next::Blocked => {
                    blocked = true;
                    now = *flying.iter().min().unwrap();
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(sent[1..].iter().all(|n| (950..=1050).contains(n)), "{sent:?}");
        assert_eq!(blocked, fills, "window {window}");
    }
}
