# The driver and its API

The crate `scorpio_udp` runs the core on tokio. There are two ways to use it:

| | For | Waiting |
|---|---|---|
| `endpoint::start` | one task that serves hundreds of streams, such as the bridge, and later the C interface | one source of events for everything, all other calls return at once |
| `socket::Socket` | programs with a task for each stream | `async` calls on `Connection` and `Stream` |

## How it works

One task owns the transport. The state of the protocol is behind a mutex that is never held while something waits. A
call of the application changes the state and wakes the task if there may be something to send.

The task repeats:

1. Wait until the link has room, then ask the core for packets. Packets of one size to one address go out in one call.
2. After each send look once for datagrams, so that acknowledgements are seen during a large message.
3. With nothing to send, sleep until a datagram, a call or the deadline of the core.

While the link takes nothing it still receives and runs timers. An error of the transport is final: every connection
ends with `SocketError`. After `shutdown` the last packets get one second.

Events go straight from the core to the value that waits for them, so a `Socket` needs no task of its own.

## Choices

- **A task of its own**, instead of a future that the application must poll: acknowledgements and timers must not stop
  while the application is busy.
- **A mutex**, instead of channels: `send` can say at once that there is no room, and a message needs no wake up more.
- **`recv` wakes the task only if the peer must be told something.** This saves a fifth of the CPU of a receiver of
  small messages.
- **Dropping a `Stream` or `Connection` still delivers what was sent**, but nobody waits for it. A program that ends calls
  `Socket::close` first, or the rest is lost.
- **A message is `Arc<Vec<u8>>`** when it is sent, so one can go to several peers without a copy, and `Vec<u8>` when it
  arrives. No dependency on `bytes`, which converts from a `Vec` without a copy.

## CPU

`cargo run --release --example bench -- SCENARIO` has the scenarios of the benchmark for the C++ version. First numbers on
a cloud machine with 4 cores, in percent of one core for the threads of the library, sender and receiver together:

| Scenario | C++ | Rust |
|---|---|---|
| idle, 349 streams | 12.5 | below 0.1 |
| 1,000 small messages a second | 41 | 11 |
| 10,000 small messages a second | 88 | 49 |
| 5,000 a second over 349 streams | 72 | 27 |
| 10 messages of 1 MB a second | 33 | 2.3 |
| 100 kB messages as fast as possible | 49 MB/s | 1,150 MB/s |

The two were measured on different days, so on machines that may differ. A comparison side by side is still to do.
