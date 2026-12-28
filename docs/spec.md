# The ScorpioUdp protocol

This is the reference: what goes over the wire and how both sides behave. It describes what the code in this repository
does. If you are new here, read [introduction.md](introduction.md) first.

The protocol has version 1 in its packets. Its predecessor, the C++ implementation in `scorpio_utils`, is called v1 here
and in the code, and this protocol v2. The two do not understand each other. Why the protocol is the way it is, what was
wrong with v1 and which other ways were considered is in [history.md](history.md).

**[Guess]** marks a value or a rule that was chosen without a measurement that decided it. These are the first candidates
when something has to be tuned. In the code most of them have the comment `SPEC-GUESS`. The comment `SPEC-GAP` marks rules that
the first approved draft of this document did not have.

## 1. The idea

- An application sends *messages* on numbered *streams*. Hundreds of streams share one *connection* between two addresses.
- A message is cut into *fragments*. One UDP datagram is a *packet*, and it carries several *frames*: fragments of any
  streams, and control frames.
- The receiver acknowledges *packets*, not messages or streams. So one acknowledgement covers all streams, and the
  sender knows exactly which packet is lost and how long the round trip takes.
- What was in a lost packet is sent again in a new packet with a new number, but only if it still matters. That depends on
  the QoS mode of the stream.
- Nothing is sent while there is nothing to say, except a PING from time to time.

The recovery from losses is borrowed from QUIC ([RFC 9002](https://www.rfc-editor.org/rfc/rfc9002)). There is no
encryption.

## 2. Assumptions and terms

The proofs may rely on these, and on nothing else about the network:

- **A1.** The network may lose, duplicate, delay and reorder datagrams. It does not deliver damaged or cut ones (UDP checksum, CRC-32 on the radio). Where this does not hold, because a network card or its driver damages datagrams before the checksum is computed, messages can have wrong bytes, a connection can end with ProtocolError (a datagram that only lost its end is mostly treated as lost, see section 9), and a reliable stream can stop for ever, because a fragment whose stream number was damaged is acknowledged and not sent again. A new connection works again.
- **A2.** No datagram arrives more than 30 s after it was sent.
- **A3.** The caller passes a clock that never goes back. The core never reads a clock itself.
- **A4.** Nobody on the path reads our packets to forge new ones. There is no protection against such an attacker. Random tags only stop stray packets and blind guesses.
- **A5.** Within idle_timeout + 30 s a side uses fewer than 2^30 packet numbers and, per stream, fewer than 2^30 fragments. At the longest idle_timeout that is 1.7 million per second.

The modes UNRELIABLE and UNRELIABLE_LATEST_ONLY are called *best-effort*, the other three *reliable*.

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

- **Tag:** a random number, not 0, that a side picks for a connection. Every packet to that side carries it as `dst_tag`. A side never gives two connections it still remembers the same tag.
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

**ACK:** `largest` is the highest pn received. `first` packets up to and including it were received. Each pair then goes down: `missing` numbers not received, then `received` numbers received. `first`, `missing` and `received` are at least 1. A run of received packets longer than 65535 is cut at its low end and the ACK stops there. It also stops before a gap longer than 65535. `delay` is the time since `largest` arrived in units of 0.1 ms, at most 65535. A side puts at most one ACK into a packet. If there are more, the first one counts and the others are ignored.

**Room for data:** D is the smaller max_datagram of the two sides, also for a side that could send more. One fragment holds up to D - 17 bytes. That is 1183 at the default of 1200, and 97 on the radio at 114.

### 3.3 Decoding

Decoding is a pure function from bytes to a packet or an error. A DATA packet is decoded completely before any frame has an effect. Unknown first bytes, frames that run past the end, missing or left over bytes, counts of 0 where 1 is required and a `count` larger than the packet are errors. An error is *cut* when a frame runs past the end or no frame is there at all. What is left of a correct DATA packet that lost its end either decodes or gives such an error (P24). A receiver buffer has room for one byte more than max_datagram, so a datagram that is too large is noticed and dropped instead of being cut.

### 3.4 Links without datagrams

UDP carries each packet as one datagram. A radio modem on a serial port only carries a stream of bytes, and may lose or damage any of them. There each packet becomes a frame of this link:

    COBS(packet + CRC-32 of the packet) + 0x00

- The CRC-32 is the one of Ethernet and zip (polynomial 0x04C11DB7, reflected, start value and final XOR 0xFFFFFFFF). It follows the packet with its most significant byte first.
- COBS (Consistent Overhead Byte Stuffing) turns any bytes into bytes without a zero. The content is cut into blocks at its zeros. Each block starts with its length, this byte included. It stands for its bytes and the zero after them. A block with the length 255 is full: it has 254 bytes and no zero after it. The last block has no zero after it either.
- So the only zero is the one at the end, and after any damage the receiver finds the next frame. A frame that is too long, does not decode or has a wrong CRC is dropped and counted.
- This costs 6 bytes for packets up to 250 bytes, and one more for every 254 bytes after that. An air frame of 120 bytes therefore holds a packet of 114.

Such a link has no addresses. Both sides use a made up one for the peer.

## 4. Sequence numbers

`pn` and `seq` are 64 bit inside the core. Only the low 32 bits go on the wire. The receiver restores the value that is nearest to what it expects:

- `pn` of a DATA packet: nearest to the highest received pn + 1
- `largest` in ACK: nearest to the next pn to send
- `seq` and `final`: nearest to the lowest seq that is not finished yet (the window base)
- `limit`: nearest to the highest limit known so far

"Nearest" is the only 64 bit value v with the same low 32 bits and expected - 2^31 <= v < expected + 2^31. A value below 0 is a protocol error. This is always right because of A2, A5 and two rules for the sender: it never sends a seq of 2^30 or more above its lowest unacknowledged one, and its send buffer is smaller than 2^30 fragments.

A packet is *undecided* when it contains a frame that needs an acknowledgement and is neither acknowledged nor declared lost. To limit memory, a side sends no new packet more than 32768 above its oldest undecided one. [Guess: 32768] Packets without such a frame, and probes (section 8), are always allowed. When even these are 65536 above it, the connection ends with IdleTimeout.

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

Every end has a reason: Closed, ClosedByPeer, Rejected, ConnectTimeout, IdleTimeout, PeerRestarted, Replaced, ProtocolError, SocketError. In the API an attempt that ended with Rejected or ConnectTimeout is a `ConnectFailed` event with or without a reason, and `connect` returns `Refused` or `NoAnswer`. When a connection ends, every stream on it ends with the same reason in the same step. An OPEN of the peer that still waits is forgotten without an event. Only Closed and ProtocolError send a CLOSE. The other ends are silent.

### 5.2 Handshake

1. The dialer picks src_tag and nonce and sends INIT. It repeats it after 100 ms, 200 ms, 400 ms and so on, at most 1 s apart, until connect_timeout.
2. The acceptor keeps a small HALF_OPEN record, sends INIT_OK and answers a repeated INIT (same address and nonce) with the same INIT_OK. Each repeat restarts half_open_timeout. No stream or application object exists yet.
3. The dialer checks dst_tag and nonce, becomes CONNECTED and sends a DATA packet at once, a PING if it has nothing else.
4. The acceptor gets a DATA packet with its tag, becomes CONNECTED and only now offers the connection to the application.

INIT_OK counts only in state CONNECTING and only with the right tag and nonce, so late answers cannot disturb a live connection.

**REJECT does not end the attempt.** The acceptor sends it when it does not accept connections or has no room. The dialer keeps the reason and goes on until connect_timeout. The peer may start to accept, or dial itself, a moment later.

**Limits.** A HALF_OPEN record counts as a connection for max_connections, so an accepted INIT always has its place. An INIT from an address that already has a connection does not count, because it will replace it. When max_half_open is reached an INIT is dropped in silence and the dialer repeats it.

**One connection per peer.** At most one connection per peer address is CONNECTED. When a connection to X becomes CONNECTED, on either way, then

- an older one to X ends with Replaced,
- all HALF_OPEN records of X are forgotten,
- a pending connect(X) completes with this connection and its own attempt ends.

So a restarted peer replaces its old connection as soon as the new one is confirmed, and a single stray or late INIT ends nothing.

**connect(X) when X is already known.** If a connection to X is CONNECTED, connect(X) returns it. If a HALF_OPEN record of X exists, connect(X) sends no INIT and *waits* for it.

**Both dial each other.** A side in CONNECTING to X that gets an INIT from X compares nonces. If the peer's is larger it answers INIT_OK, even if it does not accept connections, stops sending INIT, ignores INIT_OK and *waits*. If its own is larger it ignores the INIT. An INIT with exactly its own nonce is its own packet coming back and is dropped, also after the connection was confirmed.

**Waiting** lasts 1 s at most [Guess]. If no DATA has confirmed a connection by then, the side goes on with its own INIT. Without this a late INIT of an attempt that is long dead would hang connect(). Another INIT of the peer during this time is answered, but the time does not start again.

A valid tag from another address than the known one is dropped. [Guess: no roaming]

### 5.3 Keepalive

- Both sides announce their idle_timeout in `params`. The smaller value counts on both, so they give up at the same time.
- Every valid DATA packet that is not a duplicate resets the idle timer. After idle_timeout without one, or 3 × PTO if that is longer, the connection ends.
- A side that received nothing for idle_timeout / 5 sends a PING, which the peer must acknowledge. A lost PING is not sent again. The next one follows after another fifth, so there are 4 of them before the end.
- Nothing else is sent while there is nothing to say.

A DATA packet with an unknown tag is answered with GONE and that tag, at most one per 50 ms and address. Only 64 addresses are remembered for this. While all of them are in use, others get no GONE. A side that gets GONE with the tag it uses for this peer ends the connection with PeerRestarted. A restart is noticed within one second in the idle case and after one round trip under traffic.

### 5.4 Closing

`close()` accepts no new messages or streams, closes every stream (6.4) and waits for them up to close_timeout. Then it waits until the last DONE and every other control frame is acknowledged, and sends CLOSE. Without that wait a lost DONE would show the peer a broken stream although all data arrived. `abort()` sends CLOSE at once. The side that sent CLOSE remembers its tag for idle_timeout, or 3 × PTO if that is longer, and repeats CLOSE for packets that still arrive, at most one per 50 ms. After that they draw GONE. A side that receives CLOSE ends the connection and answers nothing, also when it has sent CLOSE itself.

`connect` to a peer whose old connection still drains waits until that one has ended, and then dials. If the peer dials first, its connection completes the call. connect_timeout counts from the call.

## 6. Streams

### 6.1 Opening

Both sides open a stream in the same way, and there is no tie-break. When both open the same number at the same time the two OPEN frames meet and form one stream.

Each side keeps for each stream number: its next epoch, the next epoch it expects from the peer, at most one live incarnation, and at most one waiting OPEN of the peer.

| Event | State | Action |
|---|---|---|
| open(qos) | number is free | send OPEN, state OPENING |
| open(qos) | an OPEN of the peer waits, same QoS | same as accept |
| open(qos) | an OPEN of the peer waits, other QoS | send REFUSE(QosMismatch), open() fails |
| open(qos) | live incarnation | open() fails with NumberBusy |
| open(qos) | no live incarnation, but not free yet (R1) | open() waits until it is free. Until then another open() fails with NumberBusy, and close() or reset() ends it without sending anything |
| OPEN, epoch not the expected one | any | ignore, it is a duplicate |
| OPEN | OPENING, same QoS | OPEN |
| OPEN | OPENING, other QoS | send RESET(QosMismatch), end |
| OPEN | connection is DRAINING | send REFUSE(NotAccepting) |
| OPEN | one waits already | error of the peer, CLOSE(ProtocolError). A correct peer never does this |
| OPEN | anything else | it waits, the application is asked once the number is free |
| accept | number is free and the OPEN still waits | send own OPEN, state OPEN |
| accept | the peer has withdrawn the OPEN | accept fails, nothing is sent |
| refuse | an OPEN waits | send REFUSE with the reason of the application, once the number is free (R1) |
| more than max_waiting_streams wait | an OPEN waits | send REFUSE(Busy), once the number is free (R1) |
| REFUSE for my epoch | OPENING | end with the reason |
| RESET | the OPEN of that epoch waits | forget the OPEN, send nothing |
| RESET for the epoch of the peer | OPEN | send own RESET(Reset), end with PeerReset |
| RESET | anything else | ignore, it is a duplicate |
| send() | OPENING | fails with Closed |
| close() or reset() | OPENING | send RESET(Closed), end |
| open_timeout after the OPEN was acknowledged | OPENING | send RESET(Timeout), end |

Rules that keep the two sides consistent. The [models](models/README.md) show a failure when any one of them is left out:

- **R1.** A number is *free* when it has no live incarnation and all OPEN, REFUSE, FIN, DONE and RESET frames this side sent for it are acknowledged. WINDOW does not count. The 125 ms of section 4 must have passed as well.
- **R2.** A side sends STREAM and FIN only after its own OPEN is acknowledged and it has the OPEN of the peer.
- **R3.** A side sends RESET only after its own OPEN is acknowledged. Until then the RESET waits.
- **R4.** Each epoch that was opened ends with exactly one of: FIN + DONE, RESET from its owner, REFUSE from the peer. A side whose incarnation is ended by a RESET therefore answers with its own RESET.

Only the QoS mode has to match. Depth and buffer sizes are local.

A cancelled open can leave the peer with an accepted stream that ends at once with PeerReset. The same can hit an open() that follows a cancelled one quickly. Both sides see the end and can open again. The reason is that the OPEN with which the peer accepted may be on its way when the open() is given up. It then looks like a new request.

### 6.2 Data

A message of n bytes becomes max(1, ceil(n / F)) fragments with consecutive seq, F <= D - 17. The first has FIRST, the last has LAST. An empty message is one fragment with both. Only an empty message may have an empty fragment.

A message is accepted as a whole or not at all. `send()` returns:

| Result | When |
|---|---|
| Ok | the message is queued |
| Full | RELIABLE_UNORDERED and RELIABLE_ORDERED: the send buffer has no room. The async version waits instead |
| TooLarge | more fragments than the window of the peer, it could never leave |
| Closed | the stream does not accept messages yet or any more. The reason comes with the event that it ended |

A message that is larger than the own send buffer is taken when nothing else is in the buffer. So a stream can have a small buffer and still send a large message.

`unsent` is a second, smaller limit for what waits and was never sent, off by default. With it a slow link reports Full early, and the application can drop old messages itself.

### 6.3 Receiving: one buffer for all modes

The receiver has a window of W slots, `base <= seq < base + W`. A slot is empty, held or finished. The five modes differ only in the rules of section 7.

- A fragment below base or for a slot that is not empty is a duplicate and is ignored.
- A message is complete when one held slot has FIRST, a later one has LAST and every slot from one to the other is held. Exactly these slots are joined, never more.
- Best-effort only: a message whose fragments started to be sent is always sent to its end. Dropping it halfway would look like the error in the next rule but one.
- A slot becomes finished when its message was handed over or given up. base moves up over finished slots.
- Two held neighbours must fit together: after LAST comes FIRST, and FIRST comes only after LAST. The same holds for a fragment directly behind a message that was already handed over, and for seq 0: it must have FIRST. Anything else is a protocol error of the peer.

**Flow control, reliable modes.** OPEN carries the window W of its sender. The peer may send seq < W at first. The receiver raises this with WINDOW: `limit = lowest seq the application has not taken + W`. The limit never goes down and a smaller one is ignored. One that is higher than a correct peer can send is cut to the number of fragments sent so far plus the window of the peer. After every message taken and every fragment received the receiver checks if it must send WINDOW. It must when the limit grew by max(1, W / 4) or more, or when it grew at all and the highest received seq is the last one the announced limit allows. The sender always sends up to the limit and never waits for credit for a whole message. A message that still sits in the queue of the application counts as not taken, one that was replaced there counts as taken, so memory per stream is at most W fragments.

### 6.4 Closing

`close()` means: everything that send() accepted, and that no newer message replaced, is still delivered, in both directions, and then the stream ends.

1. The closing side sends FIN with `final`, the total number of fragments of this incarnation. In reliable modes it may overtake data, because the number says what is still missing. In best-effort modes it goes out after the last queued fragment.
2. The peer accepts no new messages from its application, sends its own FIN and delivers what it had queued.
3. A side sends DONE when it has all fragments below the `final` of the peer. Best-effort modes stop waiting for a missing fragment after reassembly_timeout.
4. The stream ends with Closed when a side has sent FIN and DONE and has received FIN and DONE.

If nothing moves for close_timeout the side sends RESET(Timeout) (see *Timers* in section 10). Two cases follow from this: a peer that does not read for close_timeout while data above the limit waits ends the stream with Timeout, and so does a `stream_rate` that holds back the next message for longer than the close_timeout of the peer. So close_timeout must be longer than the time that the largest message takes at `stream_rate`.

`reset()` ends the stream at once and throws away what was not delivered. Messages that were received completely stay readable after any end.

Dropping the stream object works like close() in the background. Messages that still arrive are taken and thrown away by the library, so the window keeps moving and the peer can finish.

DONE is needed because an acknowledged packet only says that the library of the peer got it. Without DONE a peer could reset the stream, throw the data away, and the sender would still report a clean close.

## 7. QoS modes

| Mode | Value | Resend | Order | Delivered | When the sender is too fast |
|---|---|---|---|---|---|
| UNRELIABLE | 0 | no | no | at most once | oldest waiting message is dropped |
| UNRELIABLE_LATEST_ONLY | 1 | no | yes, with gaps | at most once, never an older one after a newer one | waiting message is replaced |
| RELIABLE_UNORDERED | 2 | yes | no | exactly once | send() reports Full |
| RELIABLE_ORDERED | 3 | yes | yes | exactly once | send() reports Full |
| RELIABLE_LATEST_ONLY | 4 | yes | yes, with gaps | at most once, never an older one after a newer one, and the newest one always arrives | waiting message is replaced |

"Exactly once" holds while the connection lives. When a connection or stream breaks, a message that was not confirmed was delivered once or not at all, and the sender cannot tell which. The stream reports how many messages were not confirmed. It does not hand them back.

A message is *confirmed* when a DONE covers it, or when its last seq is below the newest WINDOW limit minus W, which means the application of the peer took it or a newer one replaced it there. An acknowledged packet is not enough, because the peer acknowledges frames of a stream it has already reset. As WINDOW is not sent for every message, the number reported can be too high, never too low. This is about the reliable modes. In the best-effort modes only messages that never started to be sent are counted, so the number says nothing about loss.

A best-effort message can wait while the congestion window is full, for example on a broken link, and then it goes out when the link works again. An application that does not want this can drop what waits in the two best-effort modes (`drop_waiting`). A started message goes on, and no number is left out, so the peer does not notice.

- **UNRELIABLE.** Complete messages are handed over when they complete, in any order. A seq at or above base + W moves base up, and messages that lose a slot this way are given up. A message that got no new fragment for reassembly_timeout is given up and its slots are finished. Messages are given up from the oldest on, so a silent one waits while an older one still gets fragments. The send queue and the receive queue hold `depth` messages each and drop the oldest, but never one that started to be sent. The receive queue also holds at most W fragments, or one message.
- **UNRELIABLE_LATEST_ONLY.** As above, and a complete message is handed over only if its first seq is higher than that of the last one handed over. All older messages are then given up. Both queues have one place, a newer message replaces the one waiting there. Sending started messages to the end also means that a fast publisher of large messages completes some.
- **RELIABLE_UNORDERED.** Complete messages are handed over when they complete. Finished slots above base stay marked, so a resend is never delivered twice.
- **RELIABLE_ORDERED.** A complete message is handed over only when its first seq is base. If the stream breaks, complete messages behind a gap are thrown away.
- **RELIABLE_LATEST_ONLY.** The rules of RELIABLE_ORDERED with two queues of one place, where a newer message replaces the one waiting. The sender has at most one message *under way* and starts the waiting one only when every fragment of the message before is acknowledged. So a started message always arrives, and a fast publisher cannot starve the receiver. After an outage at most one old message comes before the newest one. A new message waits at most one round trip plus max_ack_delay when nothing is lost. A publisher that is faster than this loses the messages in between, which is the purpose of the mode. The mode is meant for the current state of something, not for events or commands.

A seq at or above the limit is a protocol error in the reliable modes, with one exception: a fragment that is above the limit but below the window of an earlier open() of the same number, which this side gave up, is ignored. It belongs to that open(), whose RESET is on the way. A qos value above 4 is a protocol error.

## 8. Acknowledgement and resending

**Acknowledging.** A receiver records a packet only after all its frames were processed. It sends ACK

- at once for a packet with OPEN, REFUSE, FIN, DONE, RESET or PING, and for a packet that is not the next one after the highest received, so a gap is reported at once and never waits for a timer,
- after every second other packet that needs an acknowledgement,
- otherwise max_ack_delay after the first one that waits.

A packet with only ACK or CLOSE never causes an ACK, so two sides cannot answer each other forever. Its number still shows up in the ranges. ACK travels with data when both fit. A full fragment leaves no room, so between full packets an ACK goes alone. This costs 9 bytes per ACK and is accepted, because smaller fragments would cost more and make the splitting rule depend on timing.

**What the receiver remembers.** It keeps the newest 32 ranges of received numbers and a *floor*, the highest number it has forgotten about (at first below 0). A packet is a duplicate when its number is in a range or not above the floor. An ACK holds the newest ranges that fit into the packet, which is 23 pairs at 114 bytes. Numbers are never reused, so every loss leaves a gap forever. To keep the ACK short, the receiver forgets everything below `largest` of an ACK as soon as the packet that carried it is acknowledged. A side that sent 8 packets in a row that need no acknowledgement adds a PING to the next one, so this also works when only the other side has data.

**Duplicate packets** have no effect. If they contain a frame that needs an acknowledgement they count for the ACK timing above, otherwise not even that. The number of a dropped packet is never added to the ranges. Frames are safe to repeat on their own as well.

**Round trip time.** Each packet that needs an acknowledgement and is the `largest` of an ACK gives one sample. The smoothed value and the variation are computed as in RFC 9002, and the `delay` of the ACK is taken off, but at most max_ack_delay of the peer. The shortest sample of the last 5 to 10 s is remembered as well.

**Loss.** A packet is lost when a later one was acknowledged and it was sent longer ago than

    T = 9/8 of max(smoothed, latest sample, late), at least 1 ms

A timer checks this. The number of packets that overtook it does not count, which is different from RFC 9002: with jitter many packets come late, and each would be sent again for nothing. `late` is how long packets took lately that arrived after a later one. Each such packet raises it to its own time, but to the current T at most, so T grows by at most an eighth at a time. It counts for at most 4 round trips, so T is at most 9/2 of the round trip time, or 9/8 of the latest sample if that is more. With each sample `late` comes back towards the round trip time by 1/64 of the difference. [Guess]

With steady traffic a lost message is therefore sent again a bit more than one round trip after it was first sent. For the last message before a pause only the next rule helps.

**Probes.** PTO = smoothed + max(4 × variation, 1 ms) + max_ack_delay of the peer. While a packet that needs an acknowledgement is on its way and the timer for lost packets is not running, a second timer runs for this time from the last such packet that was sent. Then the sender sends up to two packets with its oldest unacknowledged frames, or a PING, and doubles the wait each time, up to 1 s or one PTO, whichever is longer. An ACK for a new packet ends the doubling. Unlike in RFC 9002 an ACK does not start the timer again. Every sample of the round trip time belongs to exactly one packet, because numbers are never reused.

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
| `max_rate`, a token bucket, off by default. The radio needs it. It lets a packet go when at most 10 ms are unpaid [Guess]. A packet costs its size and the framing of the link, 6 bytes on the radio | waits for tokens | waits for tokens | never waits, but uses up tokens |
| congestion window, see below | yes | not limited, but counted | no |
| pn limit of section 4 | yes | no | no |
| pacing: at most 16 packets at once, then 1.25 × window per round trip [Guess] | yes | no | no |

**Congestion window.** It counts packets, starts at 32 and is never smaller, nor larger than 32768. [Guess] It differs from NewReno in RFC 9002, where one lost packet halves it. On a radio a packet is also lost without a full link, and then such a window would stay at its minimum.

- The losses of one round trip are counted together. At its end the window is halved when more than 4 packets were lost and more than one for 4 that arrived. While packets wait in a queue on the way, more than one for 12 that arrived is enough, also when 4 or fewer were lost. [Guess] What was sent before the window was halved does not count again.
- Packets wait in a queue when smoothed > 9/8 of the shortest round trip time + max(4 × variation, 1 ms). When the way gets longer this looks like a queue as well, for up to 10 s.
- Each acknowledged packet makes the window one larger, until it was halved for the first time. From the size it was halved to, it grows by one for every 16 acknowledged packets. [Guess] It grows only while at least half of it is used and the losses of this round trip are not too many.

Probes must pass the window. After an outage the window is full of lost packets, and only a probe can find out that the link is back.

Pacing exists because the receive buffer of a Linux socket, 208 kB by default, overflows when a 1 MB message arrives in one burst. When it overflows all the same, the lost packets make the window smaller. The UDP transport also asks for a larger socket buffer, see [transports.md](transports.md).

Control frames go first, those of a higher level before the others. Then comes data, new or resent, by the priority of its stream.

**Priority.** Each stream has a level: HIGH, NORMAL (the default) or LOW. It is a local setting of the sender that can change at any time. It is not sent to the peer, so the two directions of a stream can differ.

- The highest level that has data ready goes next. Inside a level streams take turns, one fragment each, so a large image cannot hold back a small message of the same level for long.
- **Guaranteed share.** For NORMAL and LOW the sender counts the bytes of data that other levels sent while this level had data ready. When the count reaches 9 times the size of its next fragment, the level is *due* and goes before all others. If both are due, NORMAL goes first. Its own fragment sets the count back to 0. A level that has nothing more to send starts again at 0, so it cannot save up its share. A lower level therefore keeps about 10%. [Guess] With smaller fragments than the others it gets less, because whole fragments of the others go before it: with 1200 bytes on HIGH and 100 bytes on LOW about 8%, with 20 bytes about 2%. It never starves.
- **Reserve.** The last 4 packets of the congestion window are only for HIGH, control frames and a level that is due. [Guess] So an urgent message does not wait for a window that is full of other data. Without the exception for due levels a busy HIGH stream could keep NORMAL and LOW out forever.

Priority only works for packets that are still in the library. When the radio has a queue of its own, `max_rate` must be a little lower than the real speed, or an urgent message waits in that queue.

**Rate limit per stream.** A stream can have a `stream_rate` in bytes per second, off by default and also local. The sender keeps the time `next_start`. A message may start when `next_start` is at most 10 ms ahead. Then `next_start = max(next_start, now) + size / stream_rate`. `size` is that of all STREAM frames of the message with their headers, because this is about what the link carries. A message that has started is sent to its end, and resends are not counted. When `stream_rate` changes, the bytes that the stream still owes stay and are paid at the new rate. Without a limit nothing is owed. While a stream waits for its limit, new messages are treated as in section 7: the two LATEST_ONLY modes keep only the newest, UNRELIABLE drops the oldest beyond `depth`, and RELIABLE_UNORDERED and RELIABLE_ORDERED drop nothing and report Full when the send buffer is full.

## 9. Malformed and unexpected input

Before the tag is known to be right, bad input is dropped in silence and only counted. After that the peer is one of ours and has a bug, so the connection ends loudly instead of hanging. The exception is a cut packet. A faulty network card or driver makes those from correct packets, maybe many each second, and a new connection for each of them would cost much more than a lost packet.

| Input | Reaction |
|---|---|
| Empty, too large, unknown first byte, v1 packet, wrong size, DATA shorter than its 9 byte header | drop, count |
| INIT that is not allowed | REJECT |
| INIT_OK or REJECT that matches no attempt, INIT_OK with params outside the ranges of section 10 | drop, count |
| DATA with an unknown tag | GONE, rate limited |
| DATA with a known tag from another address | drop, count |
| DATA with a known tag that is cut, see section 3.3 | like a lost packet: drop, count, no ACK. It does not count as a sign of life for idle_timeout and does not confirm a HALF_OPEN record |
| DATA with a known tag that does not decode for another reason | CLOSE(ProtocolError). For a HALF_OPEN record it goes out once and nobody remembers it. If it is lost, the next packet of the peer draws GONE |
| A restored pn, seq or limit below 0, or an ACK for a pn that was never sent | CLOSE(ProtocolError) |
| Duplicate pn, or a pn not above the floor | drop, see section 8 |
| Frame for an incarnation that is not live | ignore the frame |
| OPEN with qos above 4 or window 0, a second OPEN while one waits | CLOSE(ProtocolError) |
| STREAM at or above the limit (reliable), bad FIRST or LAST, an empty fragment of a message that is not empty, two different `final`, seq at or above `final`, a `final` that is not above a fragment that arrived | RESET(ProtocolError) for this stream |
| REFUSE, WINDOW, FIN or DONE that cannot occur in this state | ignore the frame |

- No input may panic, abort or block.
- GONE and REJECT never draw an answer. CLOSE draws at most a GONE. INIT draws at most one packet, and INIT_OK is 4 bytes larger than INIT.
- The library writes no log. It counts what it drops, see `Endpoint::dropped`.

## 10. Limits and timers

| Name | Default | Range |
|---|---|---|
| max_datagram | 1200 | 64 to 1472 |
| idle_timeout | 5 s | 200 ms to 10 min |
| keepalive | idle_timeout / 5 |  |
| connect_timeout | 5 s | or none |
| half_open_timeout | 5 s |  |
| open_timeout | 5 s without progress |  |
| close_timeout | 5 s without progress |  |
| max_ack_delay | 25 ms | 0 to 1 s |
| initial round trip | 100 ms [Guess] |  |
| reassembly_timeout | 500 ms without a new fragment |  |
| window W | 4096 fragments | 1 to 65535 |
| send buffer per reliable stream | 4096 fragments [Guess] | 1 to 2^30 - 1 |
| unsent, limit for what was never sent | off | from 0 fragments |
| depth, best-effort modes | 16 messages [Guess] | 1 to 65535 |
| max_connections | 64 [Guess] |  |
| max_half_open | 64 |  |
| live streams per connection | 65536 |  |
| max_waiting_streams | 1024 |  |
| connections waiting for the application | 64, then REJECT(Busy) |  |
| priority of a stream | NORMAL | HIGH, NORMAL, LOW |
| share of a lower level | 10% [Guess] |  |
| window reserve | 4 packets [Guess] |  |
| stream_rate | off | from 1 byte/s |
| max_rate, of a whole connection | off | from 1 byte/s |

**Timers.** open_timeout and close_timeout measure how long the *peer* does nothing. They run only while this side has nothing left that it could send for the stream and nothing on its way, and start again whenever something of the stream is acknowledged or received. A slow link that is still busy with other streams therefore ends nothing. Data that only waits for its turn or for a rate limit counts as something it could send. A dead link is the job of idle_timeout. close_timeout of a connection works the same over all its streams. An application that needs a hard limit calls reset() or abort().

**The slow radio needs its own values.** At 500 bytes/s one full packet takes 228 ms, the OPEN frames of 343 streams take 5.2 s, and two fragments of one message can be many seconds apart when many streams take turns. A starting point: max_datagram 114, max_rate about 5% below the real speed of the link, max_ack_delay 500 ms, initial round trip 1 s, reassembly_timeout 10 s, idle, open and close timeout 30 s. [Guess, needs a test on the radio] The library does not choose these by itself. `scorpio_bridge` sets its own for the radio, see [radio_modems.md](radio_modems.md#settings-of-scorpioudp).

The largest message is W fragments, 4.8 MB with the defaults and 77 MB with the largest window. Memory is limited per stream but not per connection: many slow streams with full windows can still add up.

Reason codes: 0 Closed, 1 NotAccepting, 2 Busy, 3 QosMismatch, 4 Timeout, 5 Replaced, 6 ProtocolError, 7 Reset, 8 Refused by the application. Others are treated as Reset. [Guess: the list]

## 11. Properties

The core is a function `(state, event, now) -> (state, packets, notifications, next deadline)`. It has no sockets, clock, threads or randomness, all of which come in as input. These properties are what the rest relies on. The comments in the code name them.

"Proven" means for every input, with Verus, see [design.md](design.md). "Every state" means that a test runs two real sides through every state they can reach within its bounds, with a network that loses, repeats and reorders everything. "Random" means random runs of the whole core. Most proven properties are part of the random runs as well.

| Id | Property | Shown by |
|---|---|---|
| P1 | Decoding any bytes returns, never panics and never reads outside | proven, `wire` |
| P2 | decode(encode(x)) = x for every valid packet, and no packet that is built exceeds max_datagram or needs more than 16 bits for an ACK field | proven, `wire` |
| P3 | Restoring a 32 bit number is right under A2 and A5, and the sender rules of section 4 keep every seq and final inside | proven, `seq` and `send` |
| P4 | A message handed over equals one message that was sent, byte for byte | proven for both sides together, `delivery_check` |
| P5 | No message is handed over twice, in any mode | proven, `reassembly` and `receive` |
| P6 | RELIABLE_ORDERED: the messages handed over are a prefix of those sent, also after the stream broke | proven, `delivery_check` |
| P7 | Both LATEST_ONLY modes: the order of messages handed over is the order they were sent | proven, `receive` |
| P8 | Fragmenting n bytes gives the right count and FIRST and LAST flags for every n | proven, `fragment` |
| P9 | No reliable fragment leaves the sender before its packet was acknowledged or the incarnation ended | proven, `history` and `send` |
| P10 | An ACK, even a forged one, never confirms a packet that was not sent | proven, `history` |
| P11 | The sender stays below the limit, the receiver never holds more than W fragments, or 2 W in best-effort modes | proven, `flow`, `reassembly` and `receive` |
| P12 | limit, base, largest and the lowest unacknowledged pn never go down | proven, `flow`, `receive`, `acks` and `history` |
| P13 | When one side reports Closed for a stream, every accepted reliable message that no newer one replaced was received, in both directions | the messages: proven, `delivery_check`. The life of the stream: every state |
| P14 | Without further input the two sides agree about each stream once all frames arrived | every state, random |
| P15 | Each input packet causes a limited number of answers. GONE and REJECT cause none, and a packet with only ACK, new or repeated, never causes an ACK | proven, `handshake`, `connection` and `acks` |
| P16 | If deadlines are served, the application keeps reading and from some moment on the network delivers every packet, reliable messages arrive, in RELIABLE_LATEST_ONLY the newest one (no deadlock between windows, close and acknowledgement) | random |
| P17 | Everything before the tag check leaves established connections unchanged, except GONE with the right tag | proven, `handshake` |
| P18 | Two correct sides never cause ProtocolError at each other | fragments: proven, `delivery_check`. The life of the stream: every state. All together: random |
| P19 | When the network works again, both sides end up on the same connection | every state, random |
| P20 | An ACK never covers a packet whose frames were not processed | proven, `acks` |
| P21 | After an event was handled the next deadline is later than now (no busy loop) | proven for the parts with a timer |
| P22 | A level with data ready goes next after a limited number of bytes from other levels, and inside a level every stream gets its turn (no starvation) | proven, `scheduler` |
| P23 | With a rate limit the messages started in t seconds are at most stream_rate × (t + 10 ms) plus one message | proven, `scheduler` |
| P24 | What is left of the frames of a correct DATA packet that lost its end either decodes or gives a cut error, never another one | proven, `wire` |

The rules for the handshake, the life of a stream and the scheduler were first checked as small [models](models/README.md), before any Rust was written.

## 12. Known limits

- **Random loss** up to about 10% and jitter are fine. From about 15% on, or when the slowest packets take many times longer than the fastest, the congestion window goes to its minimum. When the load is close to the speed of the link, this starts between 5% and 10%. The numbers are from `tests/throughput.rs` of the core.
- **A link that is overloaded for long** drops 2 to 4% of all packets, and up to 5% of the urgent ones, because it does not know the level. A queue shorter than an eighth of the round trip is not noticed, then it is 10%. Where the speed of a link is known, `max_rate` avoids this.
- **Attackers.** Somebody who can see or forge packets can take part in or end a connection (A4). Somebody who only forges the address of the peer can send INIT after INIT with ever larger nonces. An attempt waits for each of them, so connect() can end with ConnectTimeout. A confirmed connection is not harmed.
- **A connected peer is trusted with memory:** up to W fragments for each stream, and there may be 65536 streams.
- **The path must carry max_datagram.** Datagrams are not cut into IP fragments, so on a path with a smaller MTU they are lost without a word.
- **No roaming.** When the address of a peer changes, its connection ends with IdleTimeout and it has to dial again.

If encryption is needed one day, new packet types can carry it. The estimate was 16 bytes more per packet, or 8 on the radio.
