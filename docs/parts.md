# How the parts of the core fit together

This page says who owns what.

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
| `cobs` | the bytes of a frame on a link without packets, such as a serial port | check sums, where a frame starts |
| `reassembly` | receive window of one stream | QoS, FIN, timers |
| `receive` | QoS rules for received messages, reassembly_timeout | packets, epochs |
| `send` | queue of one stream, cutting, what is acknowledged, what must be sent again, QoS rules for replacing | packets, priorities |
| `acks` | received packet numbers, when to send ACK | frames |
| `history` | sent packets, round trip time, loss, probes, congestion window | streams: it returns the records of a packet |
| `stream` | life of one stream number: OPEN, REFUSE, FIN, DONE, RESET, epochs, rules R1 to R4, its timers | data |
| `flow` | when a WINDOW frame must raise the limit of the peer | who sends it |
| `handshake` | one peer address: own attempt, half open records, the confirmed link with its tags, INIT, INIT_OK, REJECT | streams, limits over all peers |
| `connection` | a confirmed connection: idle timer, keepalive, draining, CLOSE, GONE | streams, tags |
| `scheduler` | which stream sends next: levels, guaranteed share, reserve, stream_rate | what is sent |
| `channel` | one stream number with its `stream`, `send`, `receive` and `flow`: frames in, frames and events out | packets, other streams |
| `session` | one confirmed connection: its channels, `acks`, `history`, limits, what goes into a packet, one deadline | addresses, the handshake |
| `endpoint` | all peers: `handshake` and `session` by address and tag, events, one deadline | sockets, clocks |

## Between the parts

**`history` and the others.** Each packet that needs an acknowledgement leaves a record for each frame:
stream number, epoch, and what it was (OPEN, REFUSE, FIN, DONE, RESET, WINDOW, or seq and length of a fragment).
`endpoint` passes "acknowledged" and "lost" for these records to `stream` or `send`.

**`send` and `receive`.** One of each for a live stream:
- `send.ready()` is what the stream offers to the scheduler. `send.next()` gives the fragment, and `send.sent(seq)`
  says that it is in a packet. Nothing else may happen to the stream between the two. `acked(seq)` and `lost(seq)` come from the records of `history`. For a probe, `again(seq)`
  gives a fragment once more. `on_limit` is a WINDOW frame, `confirm_all` a DONE, `last()` is `final` for the FIN.
- `receive.fragment(..)` and `receive.fin(..)` take the frames, `receive.next()` goes to the application, `finished()`
  says that DONE can go out. `flow` makes the WINDOW limit from `untaken()`. Only best-effort streams have a
  `deadline()`.
- An error of `receive` means that the stream ends with ProtocolError.
- `delivery_check` proves for both together that each message comes out as it went in, RELIABLE_ORDERED without a gap.
  A finished receiver has every accepted message in the two modes that lose nothing, and the newest one in
  RELIABLE_LATEST_ONLY.
- It also proves that a correct peer is never blamed (P18): what `send` cuts and sends, in any order and any number of
  times, is never an error for `receive`, as long as it stays below a limit that `flow` gave.

**`stream`.** Every call can return one `Notice`, which `endpoint` acts on at once.
- `wanted()` gives the next control frame, `sent(kind)` says that it is in a packet. The record in `history` is stream
  number, kind and epoch: `acknowledged(kind, epoch, now)` and `lost(kind, epoch)`. A probe calls `lost` as well.
  Late and repeated calls do no harm.
- To close: `close`, then `finish(final)` as soon as `send` knows the number. After the notice `PeerCloses` only
  `finish` is needed.
- Data of the peer: `on_fragment(epoch, seq)` says if it belongs here. Call `received_below(receive.base())` after every
  fragment and after `Receive::on_timer`. After a FIN `peer_end()` has its `final`. In the best-effort modes `base` must
  reach it, or the stream ends with Timeout.
- `may_send_data()` is R2. `data(busy, now)` tells it about own data, because the timers run only while the peer has to
  act. A WINDOW that is wanted or on its way counts as busy.
- When the connection drains: `on_open` with a reason, `close` for every stream that is not `is_quiet()`, also for an
  `open` that still waits, and `refuse` where `peer_waits()`, until every `is_quiet()`.

**`flow`.** One `ReceiveLimit::new(peer_epoch, window)` for each live stream. `update(untaken, arrived)` after every
fragment received and every message taken. The record in `history` is stream number, epoch of the peer and limit:
`acknowledged(peer_epoch, limit)` and `lost(peer_epoch, limit)`. `is_busy()` goes into `Stream::data` and
`Connection::progress`.

**`handshake` and `connection`.** `endpoint` finds the peer by address.
- Who owns a DATA packet: first look for its tag among the connections that ended and are not `is_forgotten()`, and give
  it to their `on_packet`. Only then ask `on_data(tag)`. Without this the peer gets GONE where CLOSE must be repeated.
- A new tag must differ from `uses_tag` and from the tags of those connections.
- All frames of a packet are decoded before `on_data`, because a packet with an error must not confirm a half open
  record. A cut packet is dropped before all this. For any other error `on_bad_data(tag)` removes the record and gives the
  tag for the CLOSE.
- When a link is confirmed, `endpoint` makes a `Connection`. When that ends it calls `disconnected(own_tag)`, which
  leaves a newer link alone.
- `on_packet(has_close, now)` comes before the frames, with `has_close` when one of them is CLOSE. A CLOSE never draws a
  CLOSE.
- `close(busy, now)` and `progress(busy, now)` need the value of now, also when the application queues or takes something.
  With an old value the drain can end before the data left.
- GONE for unknown tags uses `time::Cooldown`.
- `connect` answers Connected while the old connection drains. `endpoint` waits for its end and calls again. A
  connection that the peer dials in between completes the call, and connect_timeout runs from the first call.

**`scheduler`.** Each stream offers the next fragment it would send, and the scheduler picks one of them:
- `add(key, level, rate)` and `remove(key)` with the dense index of the stream, `set_level` and `set_rate(now, ..)` at any
  time.
- `offer(key, Option<Offer>)`, whenever the next fragment of the stream changes. `Start` is the first fragment of a new
  message, `Continue` is everything else, also a resend. Sizes are those of the STREAM frames with their headers.
- `next(now, free, room)` picks a stream, whose offer is then used up. `free` is how many packets still fit into the
  congestion window, with the one being built, and `room` is what is left in that packet.
- Control frames, `max_rate`, pacing and the pn limit are not here. `endpoint` sends control frames first. While one
  of the others blocks, it calls `next(now, 0, 0)`, which sends nothing but keeps `next_deadline` in the future.
- `next_deadline` is only about streams that wait for their `stream_rate`. After any other change, and when the window
  opens, `endpoint` asks `next` before it sleeps.
- A fragment must fit into an empty packet, or `next` answers `NoRoom` forever.

**`channel`, `session` and `endpoint`.** These three follow the rules above. In the text above `endpoint` means all three.
- Whatever happens to a channel, `session` calls `settle` for it afterwards. This one place renews the offer to the
  scheduler, the queue of control frames, the timers, the busy flag and what a closing connection waits for.
- `session` keeps the first deadline of all streams as a lower bound. When it comes, it looks at every stream once. So a
  packet costs the same with one stream and with 350.
- An ACK that is due goes out first, an ACK that can wait goes behind the data if there is room.
- A packet is counted in `history` in the same step in which it is written, so `transmit` must be followed by sending it.
- What is proven here is that no input and no order of calls can cause a panic or break a condition of a part, and that
  nothing that waits is forgotten: when a stream has a timer, a control frame or data that may go out, the scheduler, the
  queue and the deadlines of `session` and `endpoint` know it.
- That the parts work together is tested: `tests/endpoint_random.rs` runs two applications on a bad network and checks
  P4 to P7, P13, P14, P16, P18, P19 and P21.

**Async layer and transports.** They see only datagrams: `receive(now, address, bytes)`, `transmit(now, buffer)` that
fills one or several packets into a buffer, `deadline()`, and events to poll.
