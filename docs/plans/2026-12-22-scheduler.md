# Send scheduler: design and implementation plan

Goal: decide which stream sends the next fragment: three levels, a guaranteed share, a reserve of the congestion
window and a rate limit per stream. Protocol: ScorpioUdp v2 spec, end of section 8, properties P21 to P23.

Constraints: no `unsafe`, no panics, no clock, no new dependency. Time is in microseconds. Tools run in Docker.
A packet must not cost a scan over all streams.

## Approaches

| How the scheduler sees a stream | Good | Bad |
|---|---|---|
| It owns the queues | knows everything | second copy of the queue rules of all QoS modes |
| It asks each stream through a trait | nothing is stored twice | asks every stream for every packet, hard to prove |
| **Each stream makes one offer, its next fragment** | a decision costs the same for 3 or 3000 streams | the caller must offer again after each fragment |

## Rules

- A key is a small `u16` that the caller picks. Entries sit in a `Vec`.
- A ready stream stands in the queue of its level. The front one sends and leaves. Its next offer goes to the back.
  An offer that replaces another one keeps the place.
- `Start` of a stream with a rate limit waits in a list sorted by time until it may start. `Continue` never waits.
- The time owed is kept in units of 1 / rate microseconds as `u128`, so nothing is rounded. A new rate keeps the
  bytes that are owed.
- `free` counts the packets that fit into the congestion window, with the one being built.

## Tasks

Each task: write the test, see it fail, implement, see it pass, then add the proof.

1. **Levels**, `scheduler/mod.rs`, with the rules as mathematics in `scheduler/model.rs`: `new`, `add`, `remove`, `set_level`, `offer`, `next(now, free, room)`
   - Tests: highest level first, turns inside a level, one lower level is due after 9 times its fragment, NORMAL
     before LOW when both are due, the reserve of 4, `NoRoom` changes nothing, replaced and withdrawn offers
   - Proof: `next` follows the rules, and P22 as numbers. With F the largest fragment so far, a ready stream with
     `n` streams ahead waits for at most `4n + 3`, `11n + 10` or `12n + 11` times F bytes (HIGH, NORMAL, LOW)
2. **Rate limit**: `set_rate`, `next_deadline`
   - Tests: the 10 ms burst, resends are free, exact long term rate, deadline, a rate so low that time overflows
   - Proof: P23 for any two starts of a stream, P21 for the deadline
3. **Simulation**, `tests/scheduler.rs`: the same choices as a slow and simple version of the rules for random events,
   and the link simulation of the spec with its shares of 80, 10 and 10 percent
4. **Review** by a fresh reviewer

## Inputs most likely to bite

- Size 0 (counts as 1), an unknown key, a key that is added twice: no panic, reported as `false`.
- A clock that jumps back: the largest time seen so far counts.
- A stream that loses its offer while it is at the front: the next one takes its place, no turn is lost.
- The rate changes while a stream waits for days because of the old one: a higher rate pays the same bytes faster.
- The rate changes all the time: no change from one limit to another may allow an extra message.
- The window is full or something else blocks: the deadline must not wake the caller again and again.
