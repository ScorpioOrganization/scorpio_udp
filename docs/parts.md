# How the parts of the core fit together

The parts are built separately. This page says who owns what. It is a proposal that can change until the parts meet.

## Rules for all parts

- One module per part in `crates/scorpio_udp_core/src/`, a plain struct with methods. No sockets, clocks, threads,
  randomness, `unsafe` or panics. `no_std` with `alloc`.
- Time is `now: u64` in microseconds from any fixed start. It never goes back. A part that needs a timer has
  `deadline(&self) -> Option<u64>`. Whoever wakes up late or early does no harm.
- Randomness (tags) comes in as an argument.
- Numbers (pn, seq, limits) are 64 bit inside. Only `wire` and `seq` know the 32 bits.
- A type has a closed `wf()` that `new` gives and every method keeps. Public functions need nothing but `wf()`, so
  no input can break a proof. `ensures` says the rule of the spec, with its section or property in a comment.
- One stream is named by its wire number and the epoch inside frames, and by a dense `usize` index inside the core.

## Parts

| Module | Owns | Does not know |
|---|---|---|
| `wire`, `seq`, `fragment` | packet format, numbers, cutting | state |
| `reassembly` | receive window of one stream | QoS, FIN, timers |
| `receive` | QoS rules for received messages, WINDOW limit, reassembly_timeout | packets, epochs |
| `send` | queue of one stream, cutting, what is acknowledged, what must be sent again, QoS rules for replacing | packets, priorities |
| `acks` | received packet numbers, when to send ACK | frames |
| `history` | sent packets, round trip time, loss, probes, congestion window | streams: it returns the records of a packet |
| `stream` | life of one stream number: OPEN, REFUSE, FIN, DONE, RESET, epochs, rules R1 to R4 | data |
| `handshake` | connection states, tags, INIT, INIT_OK, REJECT, CLOSE, GONE | streams |
| `schedule` | which stream sends next: levels, guaranteed share, reserve, stream_rate | what is sent |
| `connection` | puts them together: a packet in, packets and events out, one deadline | sockets, clocks |

## Between the parts

**`history` and the others.** Each packet that needs an acknowledgement leaves a record for each frame:
stream number, epoch, and what it was (OPEN, REFUSE, FIN, DONE, RESET, WINDOW, or seq and length of a fragment).
`connection` passes "acknowledged" and "lost" for these records to `stream` or `send`.

**`stream`.** It keeps a control frame *wanted* until it is acknowledged:
- `wanted(&self) -> Option<Frame>`: the next control frame to send. `sent(frame)`, `acknowledged(kind, epoch)` and
  `lost(kind, epoch)` tell it what became of it.
- It is told `final` of its own side by `send`, and "everything below the final of the peer is here" by `receive`.
- It answers `may_send_data()` (R2) and which incoming epoch is live, and reports Opened, Closed or Reset once.

**`schedule`.** For each index it knows the level and `stream_rate`:
- `set_ready(index, Option<size of the next fragment>)`, whenever that changes.
- `next(now, reserve_only: bool) -> Option<index>` picks a stream, `sent(index, bytes)` counts its fragment.
- `may_start(index, now)` and `started(index, size, now)` for `stream_rate`. The congestion window, `max_rate` and
  pacing are not here. `connection` asks `history` first and passes `reserve_only`.

**Async layer and transports.** They see only datagrams: `receive(now, address, bytes)`, `transmit(now, buffer)` that
fills one or several packets into a buffer, `deadline()`, and events to poll.
