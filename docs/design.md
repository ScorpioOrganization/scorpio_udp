# ScorpioUdp Rust core: design

Status: approved on 2026-12-22, with Verus. Protocol source: ScorpioUdp v2 spec, draft 2, approved, with five QoS modes.

## Intent

ScorpioUdp moves to Rust so that its protocol logic can be proven and its CPU use drops. This slice sets up
the crate and proves the parts that need nothing else: packet encoding and decoding, sequence numbers and
splitting a message into fragments. These are properties P1, P2, P8 and the arithmetic part of P3 of the spec.

The rest of P3, that the sender rules keep every number in range, needs the sender and is proven with it.

Not in this slice: connections, streams, reassembly, acknowledgement logic, QoS rules, tokio, bindings.

## Approaches

| Structure | Good | Bad |
|---|---|---|
| One crate with a `core` module | least setup | nothing stops a socket or clock from entering the core later |
| **Workspace: `scorpio_udp_core` now, `scorpio_udp` (tokio) and `scorpio_udp_ffi` (C and C++) later** | the core is `no_std`, so the compiler refuses sockets, clocks and threads in it | three small manifests |
| Async from the start, core extracted later | something runs sooner | the proof tool does not support concurrency, so extraction would be a rewrite |

Users still see one crate, `scorpio_udp`, which re-exports what they need.

## Proof tool

Verus 0.2026.12.20 and Kani 0.68 were tried on the same logic, each in Docker on 4 cores.

| Function | Verus | Kani |
|---|---|---|
| Restore a 32 bit number | proven for all values | proven for all values, 0.2 s |
| Split a message, right count and flags | proven for any fragment size and up to 256 MB | no result in 80 s, even for one fixed fragment size (0.05 s to find the v1 bug F2) |
| Walk over the frames of a packet | proven for any length | proven up to 1473 bytes, 2.3 s, with an experimental feature |
| Reorder buffer, only sent data in order | proven for any window and any number of steps | window of 8 in 78 s, no result in 80 s for 5 or 32. The real default is 4096 |
| Decode equals the wire format (3 frame types) | proven for any bytes and payload | not tried |
| Time for everything above | about 1.5 s for the first four, 1.7 s for decoding | see above |

Deliberate mistakes were found in all three Verus trials. With Kani the SAT solvers were tried. Its SMT solvers failed
at once, probably because they are not installed, so they say nothing.

Choice: Verus. The rules that matter most later (reordering, send history, windows) are about any size and any
number of steps, and that is where Kani gives up. Costs of Verus:

- Proven code is written inside the `verus!` macro, with conditions next to each function. It is still Rust and builds
  with plain `cargo` on stable Rust, including `no_std`.
- The crate depends on `vstd`, the library of Verus. It brings macros at build time that must be vendored for the rover.
- Verus says that features may be broken or missing. The version is therefore pinned exactly.
- A failed proof says which condition fails, but does not give example input like Kani does.

Creusot (Why3) and Aeneas with Lean were compared on paper only.

## Shape of the core

- `wire`: the only module that knows byte positions, type codes and header sizes. A spec change stays in this folder.
  - `Packet::decode` borrows the payload, copies and allocates nothing.
  - `Body::check` checks all frames of a DATA packet, after the caller checked its tag. Then an iterator that cannot
    fail returns them.
  - `DataWriter` and `Control::encode` append to a buffer of the caller. One buffer can be reused for all packets, or
    hold several packets for one system call.
  - `wire/model.rs` holds the format a second time as mathematics, with the proofs. The code is proven to match it.
- `seq`: 64 bit numbers inside, 32 bits on the wire, one function that restores the nearest value.
- `fragment`: from message size and payload size to the fragments. Each fragment is computed on its own, so a resend
  needs no stored list. Nothing is assumed about 1200, because the radio uses 114.

- `reassembly`: the receive window of a stream for all QoS modes (spec 6.3). It keeps order, joins fragments and drops
  duplicates. The modes differ only in when they call `take` and `skip_to`.
  - Neighbouring fragments form a run, and the two ends of a run know each other. So the time of a fragment does not
    depend on the size of its message. A gap costs one empty slot for each missing number, once.
  - Memory follows the disorder and not the size of the window. It is given back when a large window is empty.
  - `front` tells what `base` waits for and since when. Messages are given up only from the front: a silent message
    waits while an older one still arrives. The spec text does not say this.
  - `Invalid` is more strict than the text of the spec: a fragment that is not a first one directly behind a delivered
    message, or at the start of a stream, is also an error of the peer. Otherwise the stream would wait forever.

`parts.md` says how the later parts fit together. They follow `(state, event, now) -> (state, packets, notifications, next deadline)`. The async layer sleeps
until the next deadline or packet, which removes the polling that costs CPU today.

The C interface needs its own structs. Decoded frames borrow the datagram and the writer owns a Rust `Vec`, so
neither can cross the border as it is. Users of the bindings work with streams and messages, not with packets.

## What the proofs do not cover

- That the model in `wire/model.rs` is the format of the spec. Tests with bytes written by hand cover this.
- The compiler, Verus with its solver, and the statements of `vstd` about `Vec` and slices.
- Running out of memory.

## Rules

- No `unsafe`, no panics, no dependencies in the core except `vstd`.
- Every value that the spec marks as a guess carries the comment `SPEC-GUESS` with its section.
- Exact bytes and random packets are also tested, so a plain `cargo test` catches most regressions.
