# scorpio_udp

The Rust version of ScorpioUdp: messages over UDP or a radio modem, in streams with different delivery modes.

- `scorpio_udp_core` is the whole protocol without sockets, clocks or threads. `Endpoint` is its entry.
- `scorpio_udp` runs it on tokio, see `docs/driver.md`. The transports are UDP, the RFD radio and a network in memory
  for tests, see `docs/transports.md`.

`docs/spec.md` is the protocol, and `docs/spec-gaps.md` lists what it leaves open and where the code differs from it.
`docs/design.md` has the first decisions, and `docs/parts.md` says how the core is divided.

    ./scripts/check.sh

runs format, lints, tests and proofs in Docker. Proven code is inside `verus! { }`. `ensures` says what holds
for every input. `docs/coverage.md` explains the report about which code is covered by tests and which by proofs.

`scorpio_udp_ffi` is the C and C++ interface, see `docs/bindings.md`. It is also a ROS 2 package, see `docs/packaging.md`.

## Licence

Apache 2.0, see `LICENSE`.
