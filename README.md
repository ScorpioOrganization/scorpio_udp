# scorpio_udp

The Rust version of ScorpioUdp. So far it holds:

- `scorpio_udp_core`, the protocol logic without sockets or clocks: packet format, sequence numbers, message
  splitting and the receive window.
- `scorpio_udp`, the transports on tokio: UDP, the RFD radio and a network in memory for tests. See
  `docs/transports.md`.

The rest is planned in `docs/design.md`.

    ./scripts/check.sh

runs format, lints, tests and proofs in Docker. Proven code is inside `verus! { }`. `ensures` says what holds
for every input.

`scorpio_udp_ffi` is the start of the C and C++ interface and is a ROS 2 package, see `docs/packaging.md`.

## Licence

Apache 2.0, see `LICENSE`.
