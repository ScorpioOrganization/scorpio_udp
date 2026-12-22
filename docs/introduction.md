# Introduction to ScorpioUdp

This page is for someone who has never seen this project. It needs only a rough idea of UDP. Afterwards
[spec.md](spec.md) is easy to read.

## What it is for

A rover and its base station talk over WiFi or over a radio modem. Such a link loses packets, gets slow and breaks for
seconds. Hundreds of things share it: commands that are worthless after a second, camera images, states of which only
the newest matters, and answers that must arrive.

| | Why not |
|---|---|
| TCP | One lost packet holds up everything behind it, also what has nothing to do with it. Old commands arrive late instead of never |
| Plain UDP | Messages get lost, come twice or in the wrong order, and must fit into one packet |
| QUIC | Its first packets need 1200 bytes, and the radio carries 114. It has no modes such as "only the newest message", and we could not prove an implementation |

ScorpioUdp sends whole **messages** on numbered **streams**, and each stream says how much it needs: everything in
order, or only the newest, or whatever arrives. A loss on one stream never holds up another one.

The user it was written for is [scorpio_bridge](https://github.com/ScorpioOrganization/scorpio_bridge), which connects
the ROS 2 systems of rover and base station. ScorpioUdp itself knows nothing about ROS.

## The concepts

| Word | Meaning |
|---|---|
| **Side, peer** | The two ends. They have equal rights. That one of them dials matters only for the first packets |
| **Endpoint** | One socket with all its connections, to any number of peers |
| **Connection** | What two addresses have together after the handshake. It ends when somebody closes it or when nothing arrives for 5 s |
| **Tag** | A random number for a connection, in every packet. So packets of an earlier connection, or of a stranger, are noticed |
| **Stream** | A two way channel in a connection, with a number from 0 to 65535. What a number means is agreed outside of ScorpioUdp |
| **QoS mode** | What a stream promises, see below |
| **Message** | Bytes that the application sends, up to several MB. It arrives whole or not at all |
| **Fragment** | A part of a message that fits into a packet |
| **`seq`** | The number of a fragment in its stream. The receiver puts messages together with it |
| **Packet** | One datagram, with a packet number `pn`. It holds several frames |
| **Frame** | A fragment, or a control message such as "open stream 7" |
| **ACK** | A frame that lists the packets that arrived |
| **Epoch** | Counts how often a stream number was opened, so that late frames of its last life are ignored |
| **Window** | How many fragments the receiver is ready to hold for a stream. A slow reader so slows down its sender |
| **Congestion window** | How many packets may be on their way at once in the whole connection. It follows what the link can carry |
| **Level** | HIGH, NORMAL or LOW: which stream goes first when not everything fits |

Two pairs are easy to mix up. **`pn` and `seq`:** a packet number is used once and says which packet arrived. A `seq`
belongs to the data and stays the same when the fragment is sent again in another packet. **The two windows:** the one
of a stream protects the memory of the receiver, the congestion window protects the link.

### The five modes

The two UNRELIABLE ones are also called *best-effort*, the other three *reliable*.

| Mode | Promise | For example |
|---|---|---|
| UNRELIABLE | Each message at most once, in any order | sensor data |
| UNRELIABLE_LATEST_ONLY | The same, and never an older message after a newer one | camera images |
| RELIABLE_UNORDERED | Each message exactly once, in any order | independent events |
| RELIABLE_ORDERED | Each message exactly once, in order | service calls, commands |
| RELIABLE_LATEST_ONLY | The newest message always arrives, older ones may be left out | the current state of something |

These promises hold while the connection lives. If it breaks, the sender only learns how many messages were not
confirmed.

## A conversation, byte by byte

The rover connects, opens stream 7 as RELIABLE_ORDERED and sends the message `hello`. The base accepts everything. Each
packet takes 5 ms.

```mermaid
sequenceDiagram
    participant R as Rover
    participant B as Base
    R->>B: INIT
    B->>R: INIT_OK
    R->>B: PING
    R->>B: OPEN stream 7
    B->>R: ACK
    B->>R: OPEN stream 7
    R->>B: ACK
    R->>B: STREAM 7, "hello"
    B->>R: ACK
```

These are all bytes that go over the network. A test compares them with what the code sends
(`crates/scorpio_udp_core/tests/introduction.rs`).

```text
  0 ms  rover  19 aa aa aa aa 11 22 33 44 55 66 77 88 04 b0 00 19 00 00 13 88
  5 ms  base   1a aa aa aa aa bb bb bb bb 11 22 33 44 55 66 77 88 04 b0 00 19 00 00 13 88
 10 ms  rover  1c bb bb bb bb 00 00 00 00 01
 10 ms  rover  1c bb bb bb bb 00 00 00 01 03 00 07 00 03 10 00
 15 ms  base   1c aa aa aa aa 00 00 00 00 02 00 00 00 01 00 00 00 02 00
 15 ms  base   1c aa aa aa aa 00 00 00 01 03 00 07 00 03 10 00
 20 ms  rover  1c bb bb bb bb 00 00 00 02 02 00 00 00 01 00 00 00 02 00
 20 ms  rover  1c bb bb bb bb 00 00 00 03 17 00 07 00 00 00 00 00 00 05 68 65 6c 6c 6f
 50 ms  base   1c aa aa aa aa 00 00 00 02 02 00 00 00 03 00 fa 00 03 00
```

1. **INIT** (`19`). The rover chose the tag `aaaaaaaa` for packets to itself and a random number for this attempt, the
   nonce `1122334455667788`. Then follow its limits: packets up to 1200 bytes (`04b0`), an ACK waits at most 25 ms
   (`0019`), and after 5000 ms of silence the connection ends (`00001388`).
2. **INIT_OK** (`1a`). The base repeats the tag and the nonce, so the rover knows that this is the answer to its packet.
   It adds its own tag `bbbbbbbb` and its limits. It has only made a small note so far. The application hears nothing
   yet, because the INIT could have come from a forged address.
3. **DATA with PING** (`1c`, frame `01`). From now on every packet starts with the tag of its receiver and a packet
   number, here 0. With this packet the base knows that the rover really is there, and tells its application.
4. **DATA with OPEN** (frame `03`), packet 1. Stream `0007`, epoch `00`, mode `03` (RELIABLE_ORDERED), and the rover is
   ready to hold `1000`, that is 4096, fragments.
5. **ACK** (frame `02`). The highest packet that arrived is 1, it waited 0 ms, 2 packets in a row arrived up to it, and
   there are no gaps (`00`). One ACK confirms both packets. It came at once because PING and OPEN ask for that.
6. **OPEN** from the base. Its application accepted the stream. Accepting and opening are the same frame. If both sides
   had opened stream 7 at the same moment, that would have been one stream as well.
7. **ACK** from the rover.
8. **STREAM** (frame `17`). The low bits say that this is the first and the last fragment of its message, and that the
   length is present. Stream `0007`, epoch `00`, `seq` 0, 5 bytes, `hello`. Its length is not necessary here, but
   another frame could follow.
9. **ACK**, up to packet 3. It waited `00fa`, that is 25.0 ms, because more data could have come and one ACK is enough
   for several packets. The rover takes this time off when it computes the round trip time.

### When something gets lost

- **A STREAM packet is lost.** Later packets arrive, and the ACK shows a gap. A bit more than one round trip after it
  was sent, the rover takes it as lost and puts the fragment into a new packet with a new number, but the old `seq`. In
  the two UNRELIABLE modes it does nothing.
- **The last packet is lost.** Nothing comes after it, so no gap shows. After a while without an ACK, the *probe
  timeout*, the rover sends its oldest unconfirmed frames again on its own.
- **An ACK is lost.** The next one says the same and more. Only a side that hears nothing for the probe timeout sends
  again, and the receiver drops what it already has.
- **Everything is lost for some seconds.** Probes go on, at most 1 s apart. If the link is back before 5 s are over, the
  connection continues as if nothing had happened. Otherwise both sides end it, and the application dials again.

### How a stream ends

`close` promises that everything that was accepted still arrives, in both directions. Each side sends **FIN** with the
number of its fragments, and **DONE** when it has all of the other side. An ACK would not be enough: it only says that
the library got a packet, not that the message was handed over. `reset` ends a stream at once and may lose data.

## Trying it

```sh
cargo run -p scorpio_udp --example hello
```

[hello.rs](../crates/scorpio_udp/examples/hello.rs) has 40 lines and shows a connection, a stream and an answer. A
program that serves many streams in one task uses `endpoint::start` instead, see [driver.md](driver.md). C and C++
programs see [bindings.md](bindings.md).

To look at real packets, record them with `tcpdump -X udp port 5000` and read them with the tables in [section 3 of the
spec](spec.md#3-wire-format). The first byte tells the kind of the packet.

## How it is built

```text
your program, scorpio_bridge     C and C++ programs
            |                            |
            |                   scorpio_udp_ffi       C functions, a header for C++, ROS 2 package
            |                            |
       scorpio_udp                                    tokio: sockets, clock, waiting
            |
     scorpio_udp_core                                 the protocol, without any I/O, proven
```

The core is a machine that never waits: "this datagram arrived at this time" goes in, "send these bytes, tell the
application this, wake me at that time" comes out. That is why it can be proven with Verus and tested on a simulated
network with a simulated clock, and why it uses no CPU while nothing happens. [parts.md](parts.md) goes on from here.
