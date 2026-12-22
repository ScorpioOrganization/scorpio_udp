# Connection and stream states: implementation plan

Goal: the life of a connection and of a stream as plain state machines, proven one side at a time and searched
completely with two sides. Tracker task 2.6.

Protocol: ScorpioUdp v2 spec draft 2, sections 4 (epochs), 5, 6.1, 6.4, 9 and 10. Borders: `docs/parts.md`.

Constraints: `no_std`, no `unsafe`, no panics, time is `u64` in microseconds, tags and nonces come in as arguments.

## Approaches

| Structure | Good | Bad |
|---|---|---|
| **Flat struct per stream number, the state of each control frame is one of clear, wanted, on its way** | no list that can grow, a resend is a change of one field, everything fits in one invariant | many fields |
| List of frames that wait for an acknowledgement | close to the Python model | needs memory, and proofs over sets |
| Rust types for each state (type state) | the compiler refuses wrong calls | most frames are legal in every state, so each call would need all variants anyway |

## Files

| File | Content |
|---|---|
| `src/time.rs` | saturating sums, the earlier of two deadlines, "at most once per 50 ms" |
| `src/stream.rs` | one stream number: `open`, `accept`, `refuse`, `close`, `finish`, `reset`, `on_*` for each frame, `wanted`, `sent`, `acknowledged`, `lost`, `deadline`, `on_timer` |
| `src/handshake.rs` | one peer address: own attempt, half open records, the confirmed link |
| `src/flow.rs` | when a WINDOW frame must raise the limit of the peer (6.3) |
| `src/connection.rs` | a confirmed connection: idle timer, keepalive, draining, CLOSE and what is left of it afterwards |
| `tests/stream_states.rs`, `tests/handshake_states.rs` | every reachable state of two sides that run the real code, over a network that loses, repeats and reorders |
| `tests/stream_random.rs` | two sides with many epochs, data and timers in real time over a bad network |
| `tests/stream.rs`, `tests/handshake.rs`, `tests/connection.rs`, `tests/flow.rs` | each row of the spec tables |

## Tasks

Each one: write the tests, see them fail, implement, see them pass, then prove.

1. **Time, flow and connection.** Proofs: a deadline that was served is later than now (P21). CLOSE and GONE draw no answer (P15).
2. **Handshake.** Proofs: nothing before the tag check changes a confirmed link, except GONE with its tag (P17). An
   attempt never runs beside a confirmed link. P21, P15. Search: both sides end on the same connection (P19).
3. **Stream.** Proofs: R1 to R4 for every step, one end for each epoch, 125 ms between two OPEN, "closed" only with
   FIN and DONE in both directions (own half of P13), P21. Search: P13, P14, P18 for the life of a stream.
4. **Searches must be able to fail.** Break each rule in turn and see the search report it.
5. **Independent review**, then the tracker.

## Inputs most likely to bite

- The acknowledgement of an OPEN that comes after the REFUSE, RESET or FIN it belongs to
- A repeated or late frame of an earlier epoch, also after 256 epochs
- Both sides open, close or reset at the same moment
- A timer that is served late, twice or too early
- A stray or repeated INIT while a connection works, and an own INIT that comes back
