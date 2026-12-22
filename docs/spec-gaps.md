# Gaps in the spec

What the v2 spec leaves open, and how the code reads it. Each place in the code has a comment `SPEC-GAP` with the
section. All of this is easy to change.

| Section | Open question | The code |
|---|---|---|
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
