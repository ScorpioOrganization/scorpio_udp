# scorpio_udp

Messages over UDP or a radio modem, for links that lose packets, get slow and break. An application opens streams, each
with its own promise: everything in order, or only the newest message, or whatever arrives. A loss on one stream never
holds up another one. Written in Rust, with a C and C++ interface that is also a ROS 2 package.

**Start with [docs/introduction.md](docs/introduction.md).** It explains the concepts and shows a whole conversation byte
by byte. [docs/README.md](docs/README.md) lists everything else, [docs/spec.md](docs/spec.md) is the protocol.

| Crate | |
|---|---|
| `scorpio_udp_core` | The whole protocol without sockets, clocks or threads, proven with Verus. `Endpoint` is its entry |
| `scorpio_udp` | Runs it on tokio, over UDP, an RFD radio or a network in memory for tests |
| `scorpio_udp_ffi` | The C and C++ interface, and the ROS 2 package |

    cargo run -p scorpio_udp --example hello   # two sides that greet each other
    ./scripts/check.sh                         # format, lints, tests and proofs, needs only Docker

It is the successor of the ScorpioUdp in C++ in `scorpio_utils`. The two do not understand each other, see
[docs/history.md](docs/history.md).

## Licence

Apache 2.0, see `LICENSE`.
