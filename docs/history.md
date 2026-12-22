# History and decisions

What came before, why things are the way they are, and what is still open. For the rules themselves see
[spec.md](spec.md).

## Where it comes from

The first ScorpioUdp is a C++ library in the repository
[scorpio_utils](https://github.com/ScorpioOrganization/scorpio_utils). The C++ version of `scorpio_bridge` used it for
everything between rover and base station. In December 2026 its protocol and code were read closely, and the flaws below
were found. Two of them decided that it was not enough to repair it: acknowledgements became slower with every stream,
and threads that poll cost 12% of a CPU core for one idle connection.

So the protocol was written new, in this order: a spec with every known flaw fixed on paper, small models that searched
the rules for mistakes, an independent review, the proven core, the async part, and the C and C++ interface. The first
draft of the spec had 19 mistakes. Draft 2 was approved on 2026-12-22 and is in the git history of `spec.md`. What the
code had to do differently was merged into the text later.

The C++ library stays as it is. Only F2 was fixed there.

## Decisions

| Decision | Reason |
|---|---|
| Not compatible with v1 | Rover and base station are always updated together, and almost every flaw needed other packets |
| No encryption, no protection against attackers | Not needed for now, and it costs 16 bytes per packet, or 8 on the radio. It can come later as new packet types |
| Frames in packets, one acknowledgement per packet | See the next section |
| A fifth mode, RELIABLE_LATEST_ONLY | About a third of the topics of the bridge are states that late subscribers need. After an outage they need the last value and not all of them |
| Three levels with a guaranteed share, and a rate limit per stream, both only at the sender | On a slow link a command must pass an image, and the image must still arrive. The peer does not have to know |
| Unconfirmed messages are only counted, not handed back | The bridge knows better what is worth sending again |
| An error of the socket is final | The application opens a new endpoint. A receive error of the network has 5 s to pass |
| Dropping a stream delivers what was sent | Throwing data away should be a decision, so there is `reset` |
| A crate of its own, a core without I/O, proven with Verus | See [design.md](design.md) |
| Linux only | The UDP transport relies on Linux calls, and nobody needs more |
| Apache 2.0 | |

## Other ways for the protocol

| Approach | Good | Bad |
|---|---|---|
| Repair v1: one command per packet, a heartbeat with ranges for each stream | Smallest change | Acknowledgements still grow with the number of streams, one system call per small message, no round trip time, so sending again stays guesswork |
| **Frames in packets, acknowledgement per packet** | One acknowledgement covers all streams. Small messages share packets. Every lost packet and the round trip time are known. All control frames get the same reliability | New wire format |
| QUIC | Ready made and widely used | A client must send its first packets in datagrams of at least 1200 bytes ([RFC 9000, section 8.1](https://www.rfc-editor.org/rfc/rfc9000#section-8.1)), the radio carries 114. No message or best-effort modes of our kind. We could not prove it |

## Where tests changed the approved spec

Two rules of the approved draft came from RFC 9002 and did not work on our links:

| | The draft | Now (section 8) | Why |
|---|---|---|---|
| Congestion window | One lost packet halves it | Only a real share of lost packets does | On a radio a lost packet does not mean that the link is full. With 1% loss and a round trip of 40 ms the window stayed at its minimum, and 200 kB/s were left |
| Lost packets | A packet is lost when one arrived that is 3 numbers later | Only time decides | With jitter many packets come late. They were sent again for nothing, and each time the window got smaller. The price: on a very fast link a lost packet is sent again after 1 ms and not after three more packets |

## Flaws of v1

The numbers appear in comments of the code and the tests. The last column names the section of the spec with the answer.

| | Flaw | Answer |
|---|---|---|
| F1 | One byte from anyone on the network kills the process | 3.3, 9 |
| F2 | Best-effort messages of certain sizes break their stream | no count on the wire, 6.2 |
| F3 | Closing a reliable stream drops data still queued | 6.4 |
| F4 | An ERROR packet drops the connection without any check | tags, 3.1 |
| F5 | PONG is answered with PONG | 8 |
| F6 | Heartbeats with more than 61 gaps carry 6 stray zero bytes | exact sizes, 3.3 |
| F7 | Acknowledgements slow down with many streams | per packet, 8 |
| F8 | Stream data has no connection id | tags, 3.1 |
| F9 | Nothing slows a sender down when the receiver falls behind | 6.3 |
| F10 | Two of four QoS modes are missing | 7 |
| F11 | Unknown QoS values from a peer are accepted | 7, 9 |
| F12 | Connecting never gives up | 5.2 |
| F13 | The spec contradicts itself on best-effort ordering | 7 |
| F14 | The library polls even when idle | sleeps until a datagram, a call or a timer |
| F19 | Best-effort messages can get bytes of the next message appended | 6.3 |
| F20 | Two bad best-effort packets kill the process (needs the address of the peer) | 6.3, 9 |
| F21 | A late REJECTED ends a live connection | 5.2 |
| F22 | Closing a stream fails while its send buffer is full | FIN needs no buffer, 6.4 |
| F23 | A reopened stream reuses the epoch of the peer | own epoch per side, 4 |
| F24 | Two peers that connect to each other both fail | 5.2 |
| F25 | A datagram that is too large is cut and delivered | 3.3 |
| F26 | The document and the code disagree about answers | one reference, `spec.md` |
| F27 | A different depth on the two sides breaks a stream | 6.1 |
| F28 | Resending wastes bandwidth on slow links | 8 |
| F29 | Every new stream repeats its request every 50 ms | OPEN frames share packets and use 8 |
| F30 | A best-effort sender may never learn that its stream is gone | R4 |
| F31 | One packet far ahead breaks a reliable stream | the tag is checked first, then 9 |
| F32 | Resending breaks after 2^32 packets on one stream | 4 |
| F34 | A CONNECT from any address gets a thread and memory | 5.2 |
| F35 | One lost packet stalls a reliable stream for a long time | gaps are reported at once, 8 |
| F36 | Large messages overflow the socket receive buffer | pacing, 8, and a larger buffer |

F15 to F18 were about the bridge and F33 about its tests, so they are not here.

What v1 did right was kept: an empty message is a message, what was received completely stays readable after the end of
a stream, and control goes before data.

## Compared with v1

CPU and latency are in [driver.md](driver.md#cpu). For an idle connection with 343 open streams the traffic was
calculated: about 10 kB/s each way with v1, about 30 bytes/s in total now.

| For users of v1 | |
|---|---|
| connect gives up after 5 s | configurable |
| A stream opened from both sides becomes one stream | in v1 one side failed |
| close delivers what is queued | takes at least one round trip |
| The depth is local, reliable streams have a window | a different depth on the two sides breaks nothing |
| A slow reader slows the sender down | `send` reports Full where v1 filled the memory |
| Best-effort queues have a limit | old messages are dropped |
| Largest best-effort message 4.8 MB instead of 33 MB | raise the window if needed |

## Open work

| | |
|---|---|
| Real radio modems | The radio transport has only met simulated ones. The steps are in [transports.md](transports.md#radio) |
| CPU use on the Jetson, and between two computers | Everything was measured on one cloud machine |
| The values marked [Guess] in the spec | Most need a real link to be judged |
| Radio in the C interface | Only UDP so far. No C or C++ program needs it |
| Waiting only once per attempt in the handshake | Would keep forged INIT packets from holding up a connect, see section 12 of the spec |
| Encryption | If the link ever has to resist attackers |
