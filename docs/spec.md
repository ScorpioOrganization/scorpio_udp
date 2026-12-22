# ScorpioUdp v2 protocol, draft 2, approved 2026-12-22

This draft replaces the C++ protocol (called v1 here). It is written so that the rules in sections 3 to 9 can become plain Rust functions and be proven.

**The code differs from this text in a few places**, above all in the congestion window and in when a packet counts as lost (section 8). `spec-gaps.md` lists them.

Three kinds of marks are used:

- **[Guess]** is a choice where nothing decided it.
- **[Q1]** to **[Q8]** point to the questions in section 13.
- **Fn** is a finding about v1 in the project tracker, which is not in this repository. Neither are the models and their programs in section 11.

Draft 2 contains the corrections from an independent review. They are listed in section 14.

## 1. Approach

The draft sends several small *frames* in one packet and acknowledges *packets*, not streams. Three ways were considered:

| Approach | Good | Bad |
|---|---|---|
| A. Repair v1: one command per packet, heartbeat with ranges per stream | Smallest change | Acknowledgements still grow with the number of streams (F7), one system call per small message, no round trip time, so resends stay guesswork (F28) |
| **B. Frames in packets, acknowledgement per packet (this draft)** | One acknowledgement covers all streams. Small messages share packets. Every lost packet and the round trip time are known exactly. Every control frame gets the same reliability, so special retry rules disappear | New wire format |
| C. Use QUIC | Ready made and widely used | A client must send its first packets in datagrams of at least 1200 bytes ([RFC 9000, section 8.1](https://www.rfc-editor.org/rfc/rfc9000#section-8.1)), the radio in PR 28 carries 114. Has no message or best-effort stream modes of our kind. We could not prove it |

B borrows its loss recovery from QUIC ([RFC 9002](https://www.rfc-editor.org/rfc/rfc9002)), without encryption.

What B should change for the rover, calculated from the formats and not measured:

| | v1 | v2 |
|---|---|---|
| Idle connection, 343 open reliable streams | about 10 kB/s each way (20 heartbeats of 505 bytes) | about 30 bytes/s in total |
| Time until all 343 streams are acknowledged | about 300 ms | round trip + at most 25 ms |
| Wakeups per second when idle | polling | about 1 |

## 2. Assumptions and terms

The proofs may rely on these, and on nothing else about the network:

- **A1.** The network may lose, duplicate, delay and reorder datagrams. It does not deliver damaged or cut ones (UDP checksum, CRC-32 on the radio).
- **A2.** No datagram arrives more than 30 s after it was sent.
- **A3.** The caller passes a clock that never goes back. The core never reads a clock itself.
- **A4.** Nobody on the path reads our packets to forge new ones. [Q3]
- **A5.** Within idle_timeout + 30 s a side uses fewer than 2^30 packet numbers and, per stream, fewer than 2^30 fragments. At the longest idle_timeout that is 1.7 million per second.

Terms: a *side* is one end of a connection. A *stream* is a two way channel with a number from 0 to 65535. An *incarnation* is one life of a stream, from open to its end. A *message* is what the application sends. It is cut into *fragments*, each with its own sequence number `seq`.

## 3. Wire format

All integers are big endian. Lengths are in bytes.

### 3.1 Packets

The first byte is `version << 4 | type`. The version is 1. Types start at 9 and bits 4 to 5 are not both zero, so a v1 peer sees an unknown command and ignores v2 packets, and v2 drops every v1 packet.

| First byte | Packet | Fields after it | Size |
|---|---|---|---|
| `0x19` | INIT | src_tag 4, nonce 8, params 8 | 21 |
| `0x1A` | INIT_OK | dst_tag 4, src_tag 4, nonce 8, params 8 | 25 |
| `0x1B` | REJECT | dst_tag 4, nonce 8, reason 1 | 14 |
| `0x1C` | DATA | dst_tag 4, pn 4, frames | 9 + frames |
| `0x1D` | GONE | tag 4 | 5 |

- **Tag:** a random number, not 0, that a side picks for a connection. Every packet to that side carries it as `dst_tag`. This is the connection check that v1 lacks on data (F8). A side never gives two connections it still remembers the same tag.
- **nonce:** a random number, not 0, that names one connection attempt.
- **params:** max_datagram 2, max_ack_delay 2 (ms), idle_timeout 4 (ms).
- **pn:** the packet number. The first is 0, each packet takes the next, no number is used twice. A resend goes out in a new packet with a new number.
- INIT and INIT_OK may have more bytes at the end, which the receiver ignores. This leaves room for later parameters. All other packets must have the exact size.
- A tag or nonce of 0 is malformed. An INIT with params outside the ranges of section 10 gets REJECT(ProtocolError).

### 3.2 Frames in a DATA packet

A DATA packet has at least one frame, and frames follow each other without gaps.

| Byte | Frame | Fields after it | Size | Acknowledged | Resent if lost |
|---|---|---|---|---|---|
| `0x01` | PING | none | 1 | yes | no |
| `0x02` | ACK | largest 4, delay 2, first 2, count 1, then count × (missing 2, received 2) | 10 + 4 × count | no | no |
| `0x03` | OPEN | stream 2, epoch 1, qos 1, window 2 | 7 | yes | yes |
| `0x04` | REFUSE | stream 2, epoch 1, reason 1 | 5 | yes | yes |
| `0x05` | WINDOW | stream 2, epoch 1, limit 4 | 8 | yes | newest value |
| `0x06` | FIN | stream 2, epoch 1, final 4 | 8 | yes | yes |
| `0x07` | DONE | stream 2, epoch 1 | 4 | yes | yes |
| `0x08` | RESET | stream 2, epoch 1, reason 1 | 5 | yes | yes |
| `0x09` | CLOSE | reason 1 | 2 | no | see 5.4 |
| `0x10` to `0x17` | STREAM | stream 2, epoch 1, seq 4, [length 2], payload | 8 or 10 + payload | yes | by QoS |

The low bits of STREAM are flags: 1 = FIRST fragment of a message, 2 = LAST fragment, 4 = length is present. Without the length the payload runs to the end of the packet, so this must be the last frame.

**Whose epoch:** OPEN, FIN, RESET and STREAM carry the epoch of their sender. REFUSE, WINDOW and DONE answer the other side and carry the epoch of their receiver.

**ACK:** `largest` is the highest pn received. `first` packets up to and including it were received. Each pair then goes down: `missing` numbers not received, then `received` numbers received. `first`, `missing` and `received` are at least 1. A run of received packets longer than 65535 is cut at its low end and the ACK stops there. It also stops before a gap longer than 65535. `delay` is the time since `largest` arrived in units of 0.1 ms, at most 65535.

**Room for data:** D is the smaller max_datagram of the two sides, also for a side that could send more. One fragment holds up to D - 17 bytes. That is 1183 at the default of 1200, and 97 on the radio at 114 (v1: 106 or 107).

### 3.3 Decoding

Decoding is a pure function from bytes to a packet or an error. A DATA packet is decoded completely before any frame has an effect. Unknown first bytes, frames that run past the end, missing or left over bytes, counts of 0 where 1 is required and a `count` larger than the packet are errors. A receiver buffer has room for one byte more than max_datagram, so a datagram that is too large is noticed and dropped instead of being cut (F25).

## 4. Sequence numbers

`pn` and `seq` are 64 bit inside the core. Only the low 32 bits go on the wire. The receiver restores the value that is nearest to what it expects:

- `pn` of a DATA packet: nearest to the highest received pn + 1
- `largest` in ACK: nearest to the next pn to send
- `seq` and `final`: nearest to the lowest seq that is not finished yet (the window base)
- `limit`: nearest to the highest limit known so far

"Nearest" is the only 64 bit value v with the same low 32 bits and expected - 2^31 <= v < expected + 2^31. A value below 0 is a protocol error. This is always right because of A2, A5 and two rules for the sender: it never sends a seq of 2^30 or more above its lowest unacknowledged one, and its send buffer is smaller than 2^30 fragments.

A packet is *undecided* when it contains a frame that needs an acknowledgement and is neither acknowledged nor declared lost. To limit memory, a side sends no new packet more than 32768 above its oldest undecided one. [Guess: 32768] Packets without such a frame, and probes (section 8), are always allowed.

`seq` starts at 0 in every incarnation and is given out when a message starts to be sent, not when it is queued.

An **epoch** is 8 bits and starts at 0 in every connection for every stream number and side. Each OPEN takes the next one (mod 256). A side waits at least 125 ms between two OPEN of the same number, so 256 epochs take more than 30 s and by A2 an old frame can never match a reused epoch.

## 5. Connection

### 5.1 States

| State | Meaning | Leaves when |
|---|---|---|
| CONNECTING | dialer sent INIT | INIT_OK, or a connection of the same peer is accepted: CONNECTED. close(): CLOSED, nothing is sent. connect_timeout: CLOSED with the reason of the last REJECT, or ConnectTimeout |
| HALF_OPEN | acceptor answered INIT | first valid DATA packet: CONNECTED. half_open_timeout: forgotten |
| CONNECTED | streams can be used | close(), CLOSE, GONE, idle timeout, error |
| DRAINING | close() was called, streams finish | all streams ended and all control frames are acknowledged, or close_timeout: CLOSED |
| CLOSED(reason) | final | never |

Every end has a reason: Closed, ClosedByPeer, Rejected, ConnectTimeout, IdleTimeout, PeerRestarted, Replaced, ProtocolError, SocketError. When a connection ends, every stream on it ends with the same reason in the same step. Only Closed and ProtocolError send a CLOSE. The other ends are silent.

### 5.2 Handshake

1. The dialer picks src_tag and nonce and sends INIT. It repeats it after 100 ms, 200 ms, 400 ms and so on, at most 1 s apart, until connect_timeout (F12).
2. The acceptor keeps a small HALF_OPEN record, sends INIT_OK and answers a repeated INIT (same address and nonce) with the same INIT_OK. Each repeat restarts half_open_timeout. No thread, stream or application object exists yet (F34).
3. The dialer checks dst_tag and nonce, becomes CONNECTED and sends a DATA packet at once, a PING if it has nothing else.
4. The acceptor gets a DATA packet with its tag, becomes CONNECTED and only now offers the connection to the application.

INIT_OK counts only in state CONNECTING and only with the right tag and nonce, so late answers cannot disturb a live connection (F21).

**REJECT does not end the attempt.** The acceptor sends it when it does not accept connections or has no room. The dialer keeps the reason and goes on until connect_timeout. The peer may start to accept, or dial itself, a moment later.

**Limits.** A HALF_OPEN record counts as a connection for max_connections, so an accepted INIT always has its place. An INIT from an address that already has a connection does not count, because it will replace it. When max_half_open is reached an INIT is dropped in silence and the dialer repeats it.

**One connection per peer.** At most one connection per peer address is CONNECTED. When a connection to X becomes CONNECTED, on either way, then

- an older one to X ends with Replaced,
- all HALF_OPEN records of X are forgotten,
- a pending connect(X) completes with this connection and its own attempt ends.

So a restarted peer replaces its old connection as soon as the new one is confirmed, and a single stray or late INIT ends nothing.

**connect(X) when X is already known.** If a connection to X is CONNECTED, connect(X) returns it. If a HALF_OPEN record of X exists, connect(X) sends no INIT and *waits* for it.

**Both dial each other (F24).** A side in CONNECTING to X that gets an INIT from X compares nonces. If the peer's is larger it answers INIT_OK, even if it does not accept connections, stops sending INIT, ignores INIT_OK and *waits*. If its own is larger it ignores the INIT. An INIT with exactly its own nonce is its own packet coming back and is dropped.

**Waiting** lasts 1 s at most [Guess]. If no DATA has confirmed a connection by then, the side goes on with its own INIT. Without this a late INIT of an attempt that is long dead would hang connect().

A valid tag from another address than the known one is dropped. [Guess: no roaming]

### 5.3 Keepalive

- Every valid DATA packet that is not a duplicate resets the idle timer. After idle_timeout without one, or 3 × PTO if that is longer, the connection ends.
- A side that received nothing for idle_timeout / 5 sends a PING, which the peer must acknowledge.
- Nothing else is sent while there is nothing to say.

A DATA packet with an unknown tag is answered with GONE and that tag, at most one per 50 ms and address. A side that gets GONE with the tag it uses for this peer ends the connection with PeerRestarted. A restart is noticed within one second in the idle case and after one round trip under traffic.

### 5.4 Closing

`close()` accepts no new messages or streams, closes every stream (6.4) and waits for them up to close_timeout. Then it waits until the last DONE and every other control frame is acknowledged, and sends CLOSE. Without that wait a lost DONE would show the peer a broken stream although all data arrived. `abort()` sends CLOSE at once. The side that sent CLOSE remembers its tag for idle_timeout, or 3 × PTO if that is longer, and repeats CLOSE for packets that still arrive, at most one per 50 ms. After that they draw GONE. A side that receives CLOSE ends the connection and answers nothing, also when it has sent CLOSE itself.

## 6. Streams

### 6.1 Opening

Both sides open a stream in the same way, and there is no tie-break. When both open the same number at the same time the two OPEN frames meet and form one stream. In v1 one of the two failed.

Each side keeps for each stream number: its next epoch, the next epoch it expects from the peer, at most one live incarnation, and at most one waiting OPEN of the peer.

| Event | State | Action |
|---|---|---|
| open(qos) | number is free | send OPEN, state OPENING |
| open(qos) | an OPEN of the peer waits, same QoS | same as accept |
| open(qos) | an OPEN of the peer waits, other QoS | send REFUSE(QosMismatch), open() fails |
| open(qos) | live incarnation | open() fails with NumberBusy |
| open(qos) | no live incarnation, but not free yet (R1, 125 ms) | open() waits until it is free |
| OPEN, epoch not the expected one | any | ignore, it is a duplicate |
| OPEN | OPENING, same QoS | OPEN |
| OPEN | OPENING, other QoS | send RESET(QosMismatch), end |
| OPEN | connection is DRAINING | send REFUSE(NotAccepting) |
| OPEN | anything else | it waits, the application is asked once the number is free |
| accept | number is free and the OPEN still waits | send own OPEN, state OPEN |
| accept | the peer has withdrawn the OPEN | accept fails, nothing is sent |
| refuse, or more than max_waiting_streams | an OPEN waits | send REFUSE |
| REFUSE for my epoch | OPENING | end with the reason |
| RESET | the OPEN of that epoch waits | forget the OPEN, send nothing |
| RESET for the epoch of the peer | OPEN | send own RESET, end with PeerReset |
| RESET | anything else | ignore, it is a duplicate |
| send() | OPENING | fails with NotOpen |
| close() or reset() | OPENING | send RESET(Closed), end |
| open_timeout after the OPEN was acknowledged | OPENING | send RESET(Timeout), end |

Rules that keep the two sides consistent. The models in section 11 show a failure when any one of them is left out:

- **R1.** A number is *free* when it has no live incarnation and all OPEN, REFUSE, FIN, DONE and RESET frames this side sent for it are acknowledged. WINDOW does not count.
- **R2.** A side sends STREAM and FIN only after its own OPEN is acknowledged and it has the OPEN of the peer.
- **R3.** A side sends RESET only after its own OPEN is acknowledged. Until then the RESET waits.
- **R4.** Each epoch that was opened ends with exactly one of: FIN + DONE, RESET from its owner, REFUSE from the peer. A side whose incarnation is ended by a RESET therefore answers with its own RESET.

Only the QoS mode has to match. Depth and buffer sizes are local (F27).

A cancelled open can leave the peer with an accepted stream that ends at once with PeerReset. The same can hit an open() that follows a cancelled one quickly. Both sides see the end and can open again.

### 6.2 Data

A message of n bytes becomes max(1, ceil(n / F)) fragments with consecutive seq, F <= D - 17. The first has FIRST, the last has LAST. An empty message is one fragment with both. Only an empty message may have an empty fragment.

A message is accepted as a whole or not at all. `send()` returns:

| Result | When |
|---|---|
| Ok | the message is queued |
| Full | RELIABLE_UNORDERED and RELIABLE_ORDERED: the send buffer has no room. The async version waits instead |
| TooLarge | more fragments than the window of the peer or than the own send buffer, it could never leave |
| Closed(reason) | the stream does not accept messages any more |

### 6.3 Receiving: one buffer for all modes

The receiver has a window of W slots, `base <= seq < base + W`. A slot is empty, held or finished. The five modes differ only in the rules of section 7.

- A fragment below base or for a slot that is not empty is a duplicate and is ignored.
- A message is complete when one held slot has FIRST, a later one has LAST and every slot from one to the other is held. Exactly these slots are joined, never more. This rules out the v1 bug that joined two messages (F19).
- Best-effort only: a message whose fragments started to be sent is always sent to its end. Dropping it halfway would look like the error in the next rule but one.
- A slot becomes finished when its message was handed over or given up. base moves up over finished slots.
- Two held neighbours must fit together: after LAST comes FIRST, and FIRST comes only after LAST. Anything else is a protocol error of the peer.

**Flow control (F9), reliable modes.** OPEN carries the window W of its sender. The peer may send seq < W at first. The receiver raises this with WINDOW: `limit = lowest seq the application has not taken + W`. The limit never goes down and a smaller one is ignored. After every message taken and every fragment received the receiver checks if it must send WINDOW. It must when the limit grew by max(1, W / 4) or more, or when it grew at all and the highest received seq is the last one the announced limit allows. The sender always sends up to the limit and never waits for credit for a whole message. A message that still sits in the queue of the application counts as not taken, one that was replaced there counts as taken, so memory per stream is at most W fragments.

### 6.4 Closing

`close()` means: everything that send() accepted, and that no newer message replaced, is still delivered, in both directions, and then the stream ends (F3).

1. The closing side sends FIN with `final`, the total number of fragments of this incarnation. In reliable modes it may overtake data, because the number says what is still missing. In best-effort modes it goes out after the last queued fragment.
2. The peer accepts no new messages from its application, sends its own FIN and delivers what it had queued.
3. A side sends DONE when it has all fragments below the `final` of the peer. Best-effort modes stop waiting for a missing fragment after reassembly_timeout.
4. The stream ends with Closed when a side has sent FIN and DONE and has received FIN and DONE.

If nothing moves for close_timeout the side sends RESET(Timeout) (see *Timers* in section 10). `reset()` ends the stream at once and throws away what was not delivered. Messages that were received completely stay readable after any end.

Dropping the stream object works like close() in the background. [Q5] Messages that still arrive are taken and thrown away by the library, so the window keeps moving and the peer can finish.

DONE is needed because an acknowledged packet only says that the library of the peer got it. Without DONE a peer could reset the stream, throw the data away, and the sender would still report a clean close. The model found this.

## 7. QoS modes

| Mode | Value | Resend | Order | Delivered | When the sender is too fast |
|---|---|---|---|---|---|
| UNRELIABLE | 0 | no | no | at most once | oldest waiting message is dropped |
| UNRELIABLE_LATEST_ONLY | 1 | no | yes, with gaps | at most once, never an older one after a newer one | waiting message is replaced |
| RELIABLE_UNORDERED | 2 | yes | no | exactly once | send() reports Full |
| RELIABLE_ORDERED | 3 | yes | yes | exactly once | send() reports Full |
| RELIABLE_LATEST_ONLY | 4 | yes | yes, with gaps | at most once, never an older one after a newer one, and the newest one always arrives | waiting message is replaced |

"Exactly once" holds while the connection lives. When a connection or stream breaks, a message that was not confirmed was delivered once or not at all, and the sender cannot tell which. The stream reports how many messages were not confirmed. [Q4]

A message is *confirmed* when a DONE covers it, or when its last seq is below the newest WINDOW limit minus W, which means the application of the peer took it or a newer one replaced it there. An acknowledged packet is not enough, because the peer acknowledges frames of a stream it has already reset. As WINDOW is not sent for every message, the number reported can be too high, never too low.

- **UNRELIABLE.** Complete messages are handed over when they complete, in any order. A seq at or above base + W moves base up, and messages that lose a slot this way are given up. A message that got no new fragment for reassembly_timeout is given up and its slots are finished. The send queue and the receive queue hold `depth` messages each and drop the oldest, but never one that started to be sent. The receive queue also holds at most W fragments, or one message. v1 calls this mode ordered in one place and unordered in another (F13). The code does not order it, and v2 keeps that.
- **UNRELIABLE_LATEST_ONLY.** As above, and a complete message is handed over only if its first seq is higher than that of the last one handed over. All older messages are then given up. Both queues have one place, a newer message replaces the one waiting there. Sending started messages to the end also means that a fast publisher of large messages completes some.
- **RELIABLE_UNORDERED.** Complete messages are handed over when they complete. Finished slots above base stay marked, so a resend is never delivered twice.
- **RELIABLE_ORDERED.** A complete message is handed over only when its first seq is base. If the stream breaks, complete messages behind a gap are thrown away.
- **RELIABLE_LATEST_ONLY.** The rules of RELIABLE_ORDERED with two queues of one place, where a newer message replaces the one waiting. The sender has at most one message *under way* and starts the waiting one only when every fragment of the message before is acknowledged. So a started message always arrives, and a fast publisher cannot starve the receiver. After an outage at most one old message comes before the newest one. A new message waits at most one round trip plus max_ack_delay when nothing is lost. A publisher that is faster than this loses the messages in between, which is the purpose of the mode. The mode is meant for the current state of something, not for events or commands.

A seq at or above the limit is a protocol error in the reliable modes. A qos value above 4 is a protocol error (F11).

## 8. Acknowledgement and resending

**Acknowledging.** A receiver records a packet only after all its frames were processed. It sends ACK

- at once for a packet with OPEN, REFUSE, FIN, DONE, RESET or PING, and for a packet that is not the next one after the highest received, so a gap is reported at once and never waits for a timer (F35),
- after every second other packet that needs an acknowledgement,
- otherwise max_ack_delay after the first one that waits.

A packet with only ACK or CLOSE never causes an ACK, so two sides cannot answer each other forever (F5). Its number still shows up in the ranges. ACK travels with data when both fit. A full fragment leaves no room, so between full packets an ACK goes alone. This costs 9 bytes per ACK and is accepted, because smaller fragments would cost more and make the splitting rule depend on timing.

**What the receiver remembers.** It keeps the newest 32 ranges of received numbers and a *floor*, the highest number it has forgotten about (at first below 0). A packet is a duplicate when its number is in a range or not above the floor. An ACK holds the newest ranges that fit into the packet, which is 23 pairs at 114 bytes. Numbers are never reused, so every loss leaves a gap forever. To keep the ACK short, the receiver forgets everything below `largest` of an ACK as soon as the packet that carried it is acknowledged. A side that sent 8 packets in a row that need no acknowledgement adds a PING to the next one, so this also works when only the other side has data.

**Duplicate packets** have no effect. If they contain a frame that needs an acknowledgement they count for the ACK timing above, otherwise not even that. The number of a dropped packet is never added to the ranges. Frames are safe to repeat on their own as well.

**Loss.** As in RFC 9002: a packet is lost when a later one was acknowledged and it is either 3 numbers older or older than 9/8 of the round trip time, at least 1 ms. A timer checks the second case. So with steady traffic a lost message is sent again about one round trip plus 1 ms, or plus three packets, after it was first sent. For the last message before a pause only the next rule helps.

**Probes.** When nothing is acknowledged for PTO = srtt + max(4 × rttvar, 1 ms) + max_ack_delay of the peer, the sender sends up to two packets with its oldest unacknowledged frames, or a PING, and doubles the wait each time, up to 1 s or one PTO, whichever is longer. Every sample of the round trip time belongs to exactly one packet, because numbers are never reused. This replaces the fixed 150 ms of v1, which resends everything on a link that is slower (F28).

**What is resent** when a packet is lost:

| Frame | While the incarnation lives | After it ended |
|---|---|---|
| OPEN, REFUSE, FIN, DONE, RESET | yes, until acknowledged | yes, until acknowledged |
| STREAM of reliable modes | yes | no |
| WINDOW | newest value | no |
| STREAM of best-effort modes, PING, ACK | no | no |

**How fast.** These limits apply:

| Limit | Data and control frames | Probes and keepalive PING | Only ACK or CLOSE |
|---|---|---|---|
| `max_rate`, a token bucket, off by default. The radio needs it | waits for tokens | waits for tokens | never waits, but uses up tokens |
| congestion window like NewReno in RFC 9002, but never below 32 packets, so that random radio loss cannot stop the link [Guess] | yes | not limited, but counted | no |
| pn limit of section 4 | yes | no | no |
| pacing: at most 16 packets at once, then 1.25 × window per round trip [Guess] | yes | no | no |

Probes must pass the window. After an outage the window is full of lost packets, and only a probe can find out that the link is back.

Pacing exists because the receive buffer of a Linux socket, 208 kB by default, overflows when a 1 MB message arrives in one burst (F36). When it overflows all the same, the lost packets make the window smaller. The implementation should also ask for a larger socket buffer.

Control frames go first, those of a higher level before the others. Then comes data, new or resent, by the priority of its stream.

**Priority.** Each stream has a level: HIGH, NORMAL (the default) or LOW. It is a local setting of the sender that can change at any time. It is not sent to the peer, so the two directions of a stream can differ.

- The highest level that has data ready goes next. Inside a level streams take turns, one fragment each, so a large image cannot hold back a small message of the same level for long.
- **Guaranteed share.** For NORMAL and LOW the sender counts the bytes of data that other levels sent while this level had data ready. When the count reaches 9 times the size of its next fragment, the level is *due* and goes before all others. If both are due, NORMAL goes first. Its own fragment sets the count back to 0. A lower level therefore keeps about 10%. [Guess]
- **Reserve.** The last 4 packets of the congestion window are only for HIGH, control frames and a level that is due. [Guess] So an urgent message does not wait for a window that is full of other data. Without the exception for due levels a busy HIGH stream could keep NORMAL and LOW out forever.

Priority only works for packets that are still in the library. When the radio has a queue of its own, `max_rate` must be a little lower than the real speed, or an urgent message waits in that queue.

**Rate limit per stream.** A stream can have a `stream_rate` in bytes per second, off by default and also local. The sender keeps the time `next_start`. A message may start when `next_start` is at most 10 ms ahead. Then `next_start = max(next_start, now) + size / stream_rate`. A message that has started is sent to its end, and resends are not counted. While a stream waits for its limit, new messages are treated as in section 7: the two LATEST_ONLY modes keep only the newest, UNRELIABLE drops the oldest beyond `depth`, and RELIABLE_UNORDERED and RELIABLE_ORDERED drop nothing and report Full when the send buffer is full.

## 9. Malformed and unexpected input

Before the tag is known to be right, bad input is dropped in silence and only counted. After that the peer is one of ours and has a bug, so the connection ends loudly instead of hanging.

| Input | Reaction |
|---|---|
| Empty, too large, unknown first byte, v1 packet, wrong size, DATA shorter than its 9 byte header | drop, count |
| INIT that is not allowed | REJECT |
| INIT_OK or REJECT that matches no attempt, INIT_OK with params outside the ranges of section 10 | drop, count |
| DATA with an unknown tag | GONE, rate limited |
| DATA with a known tag from another address | drop, count |
| DATA with a known tag that does not decode, or that has no frame | CLOSE(ProtocolError) |
| A restored pn, seq or limit below 0, or an ACK for a pn that was never sent | CLOSE(ProtocolError) |
| Duplicate pn, or a pn not above the floor | drop, count, see section 8 |
| Frame for an incarnation that is not live | ignore the frame |
| OPEN with qos above 4 or window 0 | CLOSE(ProtocolError) |
| STREAM at or above the limit (reliable), bad FIRST or LAST, an empty fragment of a message that is not empty, two different `final`, seq at or above `final` | RESET(ProtocolError) for this stream |
| REFUSE, WINDOW, FIN or DONE that cannot occur in this state | ignore the frame |

- No input may panic, abort or block (F1, F20).
- GONE and REJECT never draw an answer. CLOSE draws at most a GONE. INIT draws at most one packet, and INIT_OK is 4 bytes larger than INIT.
- Log lines about bad input are rate limited.

## 10. Limits and timers

| Name | Default | Range | v1 |
|---|---|---|---|
| max_datagram | 1200 [Q2] | 64 to 1472 | 512 |
| idle_timeout | 5 s | 200 ms to 10 min | 5 s |
| keepalive | idle_timeout / 5 | | 50 ms |
| connect_timeout | 5 s | or none | none |
| half_open_timeout | 5 s | | |
| open_timeout | 5 s without progress | | 5 s |
| close_timeout | 5 s without progress | | 5 s |
| max_ack_delay | 25 ms | 0 to 1 s | 50 ms |
| initial round trip | 100 ms [Guess] | | |
| reassembly_timeout | 500 ms without a new fragment | | 500 ms, for the whole message |
| window W | 4096 fragments | 1 to 65535 | depth + 4096 |
| send buffer per reliable stream | 4096 fragments [Guess] | 1 to 2^30 - 1 | |
| depth, best-effort modes | 16 messages [Guess] | 1 to 65535 | unlimited |
| max_connections | 64 [Guess] | | unlimited |
| max_half_open | 64 | | |
| live streams per connection | 65536 | | 65536 |
| max_waiting_streams | 1024 | | 1024 |
| connections waiting for the application | 64, then REJECT(Busy) | | 1024 |
| priority of a stream | NORMAL | HIGH, NORMAL, LOW |  |
| share of a lower level | 10% [Guess] |  |  |
| window reserve | 4 packets [Guess] |  |  |
| stream_rate | off | from 1 byte/s |  |

**Timers.** open_timeout and close_timeout measure how long the *peer* does nothing. They run only while this side has nothing left that it could send for the stream and nothing on its way, and start again whenever something of the stream is acknowledged or received. A slow link that is still busy with other streams therefore ends nothing. Data that only waits for its turn or for a rate limit counts as something it could send. A dead link is the job of idle_timeout. close_timeout of a connection works the same over all its streams. An application that needs a hard limit calls reset() or abort().

**The slow radio needs its own values.** At 500 bytes/s one full packet takes 228 ms, the OPEN frames of 343 streams take 5.2 s, and two fragments of one message can be many seconds apart when many streams take turns. A starting point: max_datagram 114, max_rate about 5% below the real speed of the link, max_ack_delay 500 ms, initial round trip 1 s, reassembly_timeout 10 s, idle, open and close timeout 30 s. [Guess, needs a test on the radio]

The largest message is W fragments, 4.8 MB with the defaults (v1: 33 MB best-effort, about 2 MB reliable in the bridge). Memory is limited per stream but not per connection: many slow streams with full windows can still add up. [Q7]

Reason codes: 0 Closed, 1 NotAccepting, 2 Busy, 3 QosMismatch, 4 Timeout, 5 Replaced, 6 ProtocolError, 7 Reset, 8 Refused by the application. Others are treated as Reset.

## 11. What to prove

The core is a function `(state, event, now) -> (state, packets, notifications, next deadline)`. It has no sockets, clock, threads or randomness, all of which come in as input.

| Id | Property | v1 bug it rules out |
|---|---|---|
| P1 | Decoding any bytes returns, never panics and never reads outside | F1, F20 |
| P2 | decode(encode(x)) = x for every valid packet, and no packet that is built exceeds max_datagram or needs more than 16 bits for an ACK field | F6 |
| P3 | Restoring a 32 bit number is right under A2 and A5, and the sender rules of section 4 keep every seq and final inside | F32 |
| P4 | A message handed over equals one message that was sent, byte for byte | F19 |
| P5 | No message is handed over twice, in any mode | |
| P6 | RELIABLE_ORDERED: the messages handed over are a prefix of those sent, also after the stream broke | |
| P7 | Both LATEST_ONLY modes: the order of messages handed over is the order they were sent | |
| P8 | Fragmenting n bytes gives the right count and FIRST and LAST flags for every n | F2 |
| P9 | No reliable fragment leaves the sender before its packet was acknowledged or the incarnation ended | |
| P10 | An ACK, even a forged one, never confirms a packet that was not sent | |
| P11 | The sender stays below the limit, the receiver never holds more than W fragments, or 2 W in best-effort modes | F9 |
| P12 | limit, base, largest and the lowest unacknowledged pn never go down | |
| P13 | When one side reports Closed for a stream, every accepted reliable message that no newer one replaced was received, in both directions | F3, F22 |
| P14 | Without further input the two sides agree about each stream once all frames arrived | F23, F30 |
| P15 | Each input packet causes a limited number of answers. GONE and REJECT cause none, and a packet with only ACK, new or repeated, never causes an ACK | F5 |
| P16 | If deadlines are served, the application keeps reading and from some moment on the network delivers every packet, reliable messages arrive, in RELIABLE_LATEST_ONLY the newest one (no deadlock between windows, close and acknowledgement) | F7 |
| P17 | Everything before the tag check leaves established connections unchanged, except GONE with the right tag | F4, F21 |
| P18 | Two correct sides never cause ProtocolError at each other | |
| P19 | When the network works again, both sides end up on the same connection | F24 |
| P20 | An ACK never covers a packet whose frames were not processed | |
| P21 | After an event was handled the next deadline is later than now (no busy loop) | |
| P22 | A level with data ready goes next after a limited number of bytes from other levels, and inside a level every stream gets its turn (no starvation) |  |
| P23 | With a rate limit the messages started in t seconds are at most stream_rate × (t + 10 ms) plus one message |  |

P1 to P12, P15, P17 and P20 to P23 are about single functions or one side, so a code prover fits. P13, P14, P16, P18 and P19 are about two sides and a network. They need a model, or a proof on paper backed by simulation.

**Already checked.** Four programs are in the project files, folder `spec`. In the first three the network can lose, repeat and reorder everything at will.

| Program | Run | Result |
|---|---|---|
| `stream_lifecycle_model.py`: 6.1 and 6.4, one stream number, two sides | Every reachable state, one open per side, two QoS values | 38,639 states, no violation |
| | Random runs, five opens per side, two QoS values | 6.4 million steps, no violation |
| | R1, R2, R3, R4 or DONE removed, one at a time | a violation each time |
| `stream_lifecycle_full_search.cpp`: the same rules | Every reachable state, two opens per side, one QoS value | 955,685 states, no violation |
| `handshake_model.py`: 5.2, two sides, each may accept, dial or both | Every reachable state | 696 states, no violation |
| | The same, one side restarts once | 85,780 states, no violation |
| | connect() that ignores a known connection, REJECT that ends the attempt, no end to waiting, one at a time | a violation each time |
| scheduler_model.py: priority and rate limit of section 8 | 460 random runs with slow and fast links | no violation. With all levels busy: HIGH 80%, NORMAL 10%, LOW 10% |
|  | No guaranteed share, or no reserve for due levels, one at a time | a violation each time |

The stream models have one data message per side and direction. Not modelled are windows, acknowledgement ranges, timers, epoch wrap and the closing of a connection. Forgetting the other HALF_OPEN records in 5.2 saves memory, the model also passes without it.

## 12. Changes from v1

### 12.1 Breaking changes

Everything on the wire changes, so rover and base must be upgraded together. [Q1]

| Change | Effect on users |
|---|---|
| New packet format and version | v1 and v2 ignore each other. A v2 dialer gets ConnectTimeout from a v1 peer |
| connect() gives up after 5 s | the bridge can keep its own retry |
| A stream opened from both sides becomes one stream | the bridge no longer has to handle a lost collision |
| close() delivers queued data | takes at least one round trip |
| Depth is local, reliable streams have a window instead | mismatching depth no longer breaks a stream |
| Slow reader slows the sender down | send() reports Full where v1 filled memory |
| Best-effort queues have a limit | old messages are dropped |
| Largest best-effort message 4.8 MB instead of 33 MB | raise W if needed |
| Datagrams up to 1200 bytes | the radio must set 114 |
| PING, STATUS and ERROR commands are gone | not used by the bridge |

### 12.2 Flaws and their fixes

| Finding | Flaw in v1 | Fix |
|---|---|---|
| F1 | One byte kills the process | 3.3, 9 |
| F2 | Wrong fragment count | no count on the wire, 6.2 |
| F3 | Close drops queued data | 6.4 |
| F4 | ERROR without a check ends the connection | tags, 3.1 |
| F5 | PONG answers PONG | 8 |
| F6 | Stray bytes in heartbeats | exact sizes, 3.3 |
| F7 | Acknowledgements slow with many streams | per packet, 8 |
| F8 | Data without connection id | tags, 3.1 |
| F9 | No flow control | 6.3 |
| F10 | Two QoS modes missing | 7 |
| F11 | Unknown QoS accepted | 7, 9 |
| F12 | Connecting never ends | 5.2 |
| F13 | Contradicting text about order | 7 |
| F19 | Two best-effort messages joined into one | 6.3 |
| F20 | Two bad best-effort packets kill the process | 6.3, 9 |
| F21 | Late REJECTED ends a live connection | 5.2 |
| F22 | Close fails while the send buffer is full | FIN needs no buffer, 6.4 |
| F23 | Reopened stream reuses the epoch of the peer | own epoch per side, 4 |
| F24 | Two peers that dial each other both fail | 5.2 |
| F25 | Oversized datagram is cut and delivered | 3.3 |
| F26 | Document and code disagree (see 12.3) | this document |
| F27 | Different depth breaks a stream | 6.1 |
| F28 | Fixed 150 ms resend, resends of data the peer already has | 8 |
| F29 | Every new stream repeats CREATE every 50 ms | OPEN frames share packets and use 8 |
| F30 | A best-effort sender never learns that its stream is gone | R4 |
| F31 | One packet far ahead breaks a stream | the tag is checked first, then 9 |
| F32 | Resending breaks after 2^32 packets | 4 |
| F34 | A CONNECT from any address gets a thread and memory | 5.2 |

### 12.3 Behaviour only the C++ code defined

| Behaviour in v1 | v2 |
|---|---|
| ALREADY_CONNECTED and ALREADY_EXISTS complete a handshake, the document says nothing happens | repeated INIT gets the same INIT_OK |
| All CREATE_STREAM answers must echo the QoS, the document says only two do | answers carry only the epoch |
| CLOSE_STREAM carries the stream number twice and uses up a sequence number | FIN has its own fields |
| Unknown CREATE_STREAM subcommand counts as REJECT | error, 9 |
| An empty message takes a sequence number and is delivered | kept |
| Messages received before a stream ends stay readable | kept |
| No answer while a queue is full, the peer repeats | REJECT(Busy) for connections, REFUSE(Busy) for streams |
| A stream nobody accepted ends with its connection | kept |
| Control packets go before data | kept |
| A socket error is final | kept for now [Q8] |

## 13. Open questions

| | Question | What the draft assumes |
|---|---|---|
| Q1 | Are rover and base always upgraded together? | Decided: yes. No v1 support |
| Q2 | Is 1200 bytes per packet fine on every link except the radio? | Yes. Large messages need less than half the packets |
| Q3 | Must the link resist somebody who can see the packets? | Decided: not for now. Random tags stop stray packets and blind guesses only |
| Q4 | Should unconfirmed reliable messages be handed back when a connection breaks? | Only their number. The bridge keeps its own retry list |
| Q5 | What should dropping a stream object do? | The same as close(): deliver first, in the background |
| Q6 | Do you want a fifth mode, reliable but only the newest message? 122 topics of the bridge are latched, and after an outage they need the last value, not all of them | Decided: yes. RELIABLE_LATEST_ONLY in section 7 |
| Q7 | Should there be a memory limit per connection as well? | No, only per stream |
| Q8 | Should a socket error (USB radio unplugged) be recoverable without a new object? | No, as today |

## 14. What changed in draft 2

The packet and frame layouts are the same as in draft 1. The rules for using them changed.

| Section | Problem in draft 1 | Now |
|---|---|---|
| 8 | A lost last DONE was never resent. The peer hung and the stream number was blocked forever | control frames are resent until acknowledged |
| 8 | After an outage the full window also blocked the probes, so the connection died | probes ignore the window |
| 4, 8 | With traffic in one direction only, the pn limit was reached after a while and blocked everything | only packets that need an acknowledgement count |
| 3.2, 8 | ACK grew with every loss until it did not fit into a radio packet. Its 16 bit fields could overflow | old ranges are forgotten, long runs are cut |
| 5.2 | Two sides that dial at slightly different times could end up on different connections | connect() uses a known connection |
| 6.1, 6.4, 7, 10 | Fixed 5 s and 500 ms could not be met on the radio | timers measure time without progress |
| 5.4 | A clean close of a connection could look broken to the peer | CLOSE waits for the last acknowledgements |
| 5.2 | REJECT ended an attempt too early, a stray INIT could hang connect(), a full server rejected a restarted peer | 5.2 |
| 8, 9 | Repeated ACK packets caused new ACK packets without end | only frames that need an acknowledgement count |
| 8 | An early packet that was overtaken counted as a duplicate | floor |
| 7 | "Not confirmed" could miss a message | defined by DONE and WINDOW |
| 6.3 | A window update could be left out and both sides waited | exact rule |
| 6.3, 7 | Dropping a partly sent message reset a healthy stream | started messages are finished |
| 6.2, 6.4 | No limit for the send buffer, a dropped stream blocked the peer | 6.4, 10 |
| 8 | Bursts could overflow the receive buffer (F36) | pacing |
| 4, 5.1, 6.1, 11 | Missing assumptions and table rows, properties that were wrong as written | added |
| 7 | Open question Q6: 122 latched topics need only the newest value | fifth mode, RELIABLE_LATEST_ONLY |
| 8, 10, 11 | All streams were equal, and only the whole connection could be throttled | three priority levels, and a rate limit per stream |
