# The driver and its API

The crate `scorpio_udp` runs the core on tokio. There are two ways to use it:

| | For | Waiting |
|---|---|---|
| `endpoint::start` | one task that serves hundreds of streams, such as the bridge and the C interface | one source of events for everything, all other calls return at once |
| `socket::Socket` | programs with a task for each stream | `async` calls on `Connection` and `Stream` |

## How it works

One task owns the transport. The state of the protocol is behind a mutex that is never held while something waits. A
call of the application changes the state and wakes the task if there may be something to send.

The task repeats:

1. Wait until the link has room, then ask the core for packets. Packets of one size to one address go out in one call.
2. After each send look once for datagrams, so that acknowledgements are seen during a large message.
3. With nothing to send, sleep until a datagram, a call or the deadline of the core.

While the link takes nothing it still receives and runs timers. An error of the transport is final: every connection
ends with `SocketError`. UDP and the converter of the radio wait up to 5 seconds for a receive error
of the network to pass. After `shutdown` nobody new gets in, and the last packets get one second.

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

## Statistics

`Endpoint::statistics` and `Connection::statistics` give the round trip time of a connection and what it sent, received and
lost since it began. Both directions can be seen from one side: `lost` are own packets that the peer did not confirm,
`missing` are gaps in the packet numbers of the peer. Nothing is sent for this.

The numbers only grow, except `missing`. A program that wants the loss or the data rate of the last seconds takes the
difference between two moments. While nothing gets through there is no loss to see, because a packet counts as lost only
when a later one arrived.

`cut` counts packets of the peer that arrived without their end. Anything above 0 points to a faulty network card or driver
on one of the two computers. They are part of `missing` too.

## Stress tests

`tests/stress.rs` runs programs that connect, talk in all five modes, leave and crash at random, on a network with loss,
repeated and late datagrams, and outages. It checks that every message is whole, comes at most once and in the right
order, that a stream which ends well has delivered everything, and that no call hangs after the end of its socket.
`STRESS_SEEDS=9000 cargo test --release -p scorpio_udp --test stress` takes about 80 seconds, and the normal run has 12 of
them. A second test does the same over real UDP sockets with a server that is killed twice.

## Orders of threads

`tests/threads.rs` has small programs in which calls meet each other: many connect at once, a connect is given up while the
answer comes, a shutdown meets everybody that waits, the last values are dropped on several threads. `scripts/threads.sh`
runs them in [Miri](https://github.com/rust-lang/miri), which chooses another order of the threads for each seed and also
finds data races and undefined behaviour in tokio and the other packages. `SEEDS=64 scripts/threads.sh` tries more orders
than the normal 8.

Miri is thousands of times slower than a computer, so these tests have timeouts of an hour. `many_tasks_at_once` in
`tests/socket.rs` fails in it, because the drivers get their turn only about once a minute there and the connections count
as lost. Miri does not know all options of UDP sockets, so all of this runs on `MemoryNetwork`.

The script also runs [Loom](https://github.com/tokio-rs/loom), which goes through the orders one by one: all of them with
two threads, and with three those with up to four interruptions of a thread. It needs its own versions of the locks, so
`loom/` checks only one part: the wait for events of the C interface, `inbox.rs` of `scorpio_udp_ffi`. That one is written
by hand, and a lost wake-up there would let a C program sleep for ever. The rest waits with `Notify` of tokio, which Loom
cannot see into. `scripts/threads.sh loom` runs only this.

## Fuzzing

`fuzz/` has programs for `cargo fuzz` that try random input and keep what reaches new code: `hostile_peers` plays peers
that send anything against an endpoint, `wire` decodes packets, and `radio_framing` reads a damaged stream of bytes. In Docker,
600 seconds each, or only one of them:

    ./scripts/fuzz.sh 600
    ./scripts/fuzz.sh 600 hostile_peers

CI runs each for 50 minutes a week, from the input that earlier runs kept. When one fails, its input is a file of the run.
Put it into `fuzz/artifacts/` and repeat it with `RUSTC_BOOTSTRAP=1 cargo fuzz run NAME FILE`, which needs
`cargo install cargo-fuzz`. The normal tests play a few hundred of the same games with random input.

## CPU

`cargo run --release --example bench -- SCENARIO` has the scenarios of the benchmark for the C++ version. Both versions one
after the other on the same cloud machine with 4 cores, the C++ version with `-O2`, median of 3 runs of 3 seconds. CPU is in
percent of one core for the threads of the library, sender and receiver together. Latency is from `send` to `recv`.

| Scenario | CPU C++ | CPU Rust | Median latency C++ | Median latency Rust |
|---|---|---|---|---|
| idle, 349 streams | 12.0 | below 0.1 | - | - |
| 1,000 small messages a second | 33.0 | 10.8 | 0.55 ms | 0.18 ms |
| 10,000 small messages a second | 80.5 | 49.5 | 0.16 ms | 0.04 ms |
| 5,000 a second over 349 streams | 63.4 | 26.2 | 0.71 ms | 0.05 ms |
| 20 messages of 100 kB a second | 15.9 | 1.1 | 2.19 ms | 0.60 ms |
| 10 messages of 1 MB a second | 31.6 | 2.2 | 37.10 ms | 1.48 ms |
| 1,000 small ones a second, 1% loss | 32.7 | 10.4 | 109.60 ms | 0.18 ms |

As fast as possible, with 100 kB messages: 50 MB/s with C++ and 1.2 GB/s with Rust. With small ones:
136,000 and 341,000 a second.

Not measured yet: the Jetson, and a network between two computers.
