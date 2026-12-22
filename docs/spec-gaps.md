# Gaps in the spec

What the v2 spec leaves open, and how the code reads it. Many of the places in the code have a comment `SPEC-GAP` or
`SPEC-GUESS` with the section. All of this is easy to change.

| Section | Open question | The code |
|---|---|---|
| 3.2 | More than one ACK in a packet | the first counts, the others are ignored. A correct peer sends one, and a hostile one could make this side work for 16 ms with one packet |
| 5.3 | Both sides announce idle_timeout, but not what for | the smaller value counts on both sides, so they give up at the same time (as in RFC 9000, 10.1) |
| 5.3 | A lost PING is not resent. When does the next one come? | after another fifth of idle_timeout without a packet, so 4 of them before the end |
| 5.2 | An own INIT comes back after its connection was confirmed | dropped, like before |
| 5.2 | Another INIT of the peer while this side waits | answered, but the wait does not start again, so it stays below 1 s |
| 6.1 | REFUSE while the number is not free, because frames of the last stream are not acknowledged | it waits until the number is free. The checked model did the same (R1) |
| 6.1 | A second OPEN of the peer while one waits | error of the peer, the connection ends with ProtocolError |
| 6.1 | Reason in the RESET that answers a RESET | Reset |
| 6.2 | TooLarge also when a message is larger than the own send buffer | only when it is larger than the window of the peer. A message larger than the buffer is taken when nothing else is in it, so topics can have a small buffer and still send a large message |
| 6.2 | How much may wait that was never sent | `StreamConfig::unsent`, no limit by default. With one, a slow link reports Full early, and the application can drop old messages itself |
| 6.4, 9 | FIN with a `final` that is not above a fragment that arrived | RESET(ProtocolError), like a fragment behind `final` |
| 5.2 | Someone who forges the address of the peer sends INIT after INIT with ever larger nonces | an attempt waits for each of them, so `connect` can end with Timeout. A confirmed connection is not harmed. Waiting once per attempt would fix it |
| 5.4 | `connect` while the old connection to the same peer still drains | the handshake answers Connected. `endpoint` holds the call back until the old connection ended, and then calls again. If the peer dials first, its connection completes the call |
| 9 | A packet with an error arrives for a half open record. Who remembers the CLOSE? | nobody. It goes out once, and if it is lost, the next packet of the peer draws GONE |
| 6.4, 10 | The peer closes and still has data above the limit, and the application here does not read for close_timeout | the stream ends with Timeout at the peer, like when this side does not answer |
| 6.1, 9 | A fragment above the limit, but below the window of an earlier `open` of the same number that was given up | ignored. It belongs to that `open`, whose RESET is on the way. RESET(ProtocolError) would blame a correct peer (P18) |
| 6.4, 8, 10 | A stream closes while its `stream_rate` holds back the next message for longer than close_timeout of the peer | the peer ends the stream with Timeout, because it cannot see why nothing comes. close_timeout must be longer than the time that the largest message takes at `stream_rate` |
| 6.1 | `open` is given up while the OPEN with which the peer accepted it is on the way | that OPEN looks like a new request. If the application takes it, the stream ends soon after with PeerReset. Nothing is mixed up |
| 8 | What counts for `stream_rate`: the bytes of the application or all bytes? | the size of all STREAM frames of the message with their headers, because this is about what the link carries |
| 8 | `stream_rate` changes while the stream still owes time for a message that has started | the bytes that it owes stay and are paid at the new rate. Without a limit nothing is owed |
| 8 | A level has nothing to send any more. What happens to its count for the guaranteed share? | it starts again at 0, so a level cannot save up its share |
| 8 | A lower level sends smaller fragments than the others | it gets less than 10%, because whole fragments of the others go before it. With 1200 bytes on HIGH and 100 bytes on LOW, LOW gets about 8%, with 20 bytes about 2%. It never starves (P22) |
| 7 | An incomplete best-effort message is silent, but an older one still gets fragments | messages are given up from the oldest on, so the silent one waits for the older one |
| 6.3, 9 | Held neighbours must fit together. What about a fragment directly after a message that was already delivered? | the same rule: it must be a FIRST one, or the stream ends with RESET(ProtocolError), in all modes |
| 6.3 | A WINDOW limit that is higher than a correct peer can send | it is cut to the number of fragments sent so far plus the window of the peer |

## Changes to the spec

Here the code does something else than the approved text, because a test showed that the text does not work.

| Section | The spec | The code | Why |
|---|---|---|---|
| 8 | The congestion window works like NewReno: one lost packet halves it | It is halved when more than 4 packets and more than a fifth of a round trip are lost. When the round trip time shows that packets wait in a queue, one of 13 is enough. Above the point where that happened it grows by one packet for 16 acknowledged ones | On a radio a lost packet does not mean that the link is full. With 1% loss and a round trip of 40 ms the window stayed at its minimum, and 200 kB/s were left |
| 8 | A packet is lost when one arrived that is 3 numbers later | Only time decides: 9/8 of the round trip time, or of the time that overtaken packets took lately, but not more than 9/2 of the round trip time | With jitter many packets come late. They were sent again for nothing, and each time the window got smaller |

What this does not solve, with the numbers of `tests/throughput.rs` in the core:

- Random loss up to about 10% and jitter are fine. From about 15% on, or when the slowest packets take many times longer
  than the fastest, the window goes to its minimum as before. When the load is close to the speed of the link, this
  starts between 5% and 10%.
- A link that is overloaded for long drops 2 to 4% of all packets, and up to 5% of the urgent ones, because it does not
  know the level. Before it was below 1%. A queue shorter than an eighth of the round trip is not noticed, then it is
  10%. Where the speed of a link is known, `max_rate` avoids this.
- When the way gets longer, this looks like a queue for up to 10 s.
- On a very fast link a lost packet is sent again after 1 ms and not after three more packets.
