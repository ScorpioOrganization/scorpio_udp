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
| `scheduler` | which stream sends next: levels, guaranteed share, reserve, stream_rate | what is sent |
| `connection` | puts them together: a packet in, packets and events out, one deadline | sockets, clocks |

## Between the parts

**`history` and the others.** Each packet that needs an acknowledgement leaves a record for each frame:
stream number, epoch, and what it was (OPEN, REFUSE, FIN, DONE, RESET, WINDOW, or seq and length of a fragment).
`connection` passes "acknowledged" and "lost" for these records to `stream` or `send`.

**`send` and `receive`.** One of each for a live stream:
- `send.ready()` is what the stream offers to the scheduler. `send.next()` gives the fragment, and `send.sent(seq)`
  says that it is in a packet. Nothing else may happen to the stream between the two. `acked(seq)` and `lost(seq)` come from the records of `history`. For a probe, `again(seq)`
  gives a fragment once more. `on_limit` is a WINDOW frame, `confirm_all` a DONE, `last()` is `final` for the FIN.
- `receive.fragment(..)` and `receive.fin(..)` take the frames, `receive.next()` goes to the application, `finished()`
  says that DONE can go out. The WINDOW limit is `untaken()` plus the window. Only best-effort streams have a
  `deadline()`.
- An error of `receive` means that the stream ends with ProtocolError.
- `delivery_check` proves for both together that each message comes out as it went in, RELIABLE_ORDERED without a gap.
  A finished receiver has every accepted message in the two modes that lose nothing, and the newest one in
  RELIABLE_LATEST_ONLY.
- Not proven, only tested: `fragment` never blames a correct peer (P18).

**`stream`.** It keeps a control frame *wanted* until it is acknowledged:
- `wanted(&self) -> Option<Frame>`: the next control frame to send. `sent(frame)`, `acknowledged(kind, epoch)` and
  `lost(kind, epoch)` tell it what became of it.
- It is told `final` of its own side by `send`, and "everything below the final of the peer is here" by `receive`.
- It answers `may_send_data()` (R2) and which incoming epoch is live, and reports Opened, Closed or Reset once.

**`scheduler`.** Each stream offers the next fragment it would send, and the scheduler picks one of them:
- `add(key, level, rate)` and `remove(key)` with the dense index of the stream, `set_level` and `set_rate(now, ..)` at any
  time.
- `offer(key, Option<Offer>)`, whenever the next fragment of the stream changes. `Start` is the first fragment of a new
  message, `Continue` is everything else, also a resend. Sizes are those of the STREAM frames with their headers.
- `next(now, free, room)` picks a stream, whose offer is then used up. `free` is how many packets still fit into the
  congestion window, with the one being built, and `room` is what is left in that packet.
- Control frames, `max_rate`, pacing and the pn limit are not here. `connection` sends control frames first. While one
  of the others blocks, it calls `next(now, 0, 0)`, which sends nothing but keeps `next_deadline` in the future.
- `next_deadline` is only about streams that wait for their `stream_rate`. After any other change, and when the window
  opens, `connection` asks `next` before it sleeps.
- A fragment must fit into an empty packet, or `next` answers `NoRoom` forever.

**Async layer and transports.** They see only datagrams: `receive(now, address, bytes)`, `transmit(now, buffer)` that
fills one or several packets into a buffer, `deadline()`, and events to poll.
