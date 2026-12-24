# Working on ScorpioUdp

## The checks

    ./scripts/check.sh

runs format, lints, tests, a build without `std`, a build with the oldest supported Rust, and the proofs. It needs only
Docker. CI runs the same script, `scripts/ros-check.sh` for Humble and Jazzy on x86_64 and arm64, `scripts/threads.sh` for
the [orders of threads](driver.md#orders-of-threads) and `scripts/sanitize.sh`. While you work, `cargo test` is enough, with
any Rust from 1.88 on. Everything pushed to `master` or into a pull request is checked, on GitHub's own runners.

A PC can emulate arm64, about 20 minutes for each distribution. The first command lasts until the next reboot:

    docker run --privileged --rm tonistiigi/binfmt --install arm64
    DOCKER_DEFAULT_PLATFORM=linux/arm64 ./scripts/ros-check.sh humble

This does not search for leaks, and errors of the memory order may only show on a real ARM processor.

| Test | What it finds |
|---|---|
| `crates/scorpio_udp_core/tests/wire_bytes.rs` | a changed packet format, with bytes written by hand from the spec |
| `introduction.rs` | the same for the conversation in [introduction.md](introduction.md) |
| `handshake_states.rs`, `stream_states.rs` | two sides that disagree, in every state they can reach |
| `endpoint_random.rs`, `stream_random.rs`, `hostile.rs` | mistakes in how the parts work together, and peers that send nonsense. A failure names its seed |
| `damaged.rs` | a crash, a hang or a link that stays dead when datagrams arrive damaged, against A1 of the spec |
| `throughput.rs` | a slow connection on links with loss, jitter or a full queue |
| `crates/scorpio_udp/tests/` | the driver, the API and the transports, `stress.rs` for everything at random |
| `ros/scorpio_udp_ffi_test` | the C and C++ interface, with the address sanitizer |

CI runs the fuzzers once a week. More runs after a deep change: `STRESS_SEEDS` and `scripts/fuzz.sh`, both in [driver.md](driver.md).

## Sanitizers

    ./scripts/sanitize.sh            # both
    ./scripts/sanitize.sh thread     # one of them

runs the tests of the driver, the C interface and C++ in Docker, with the Rust code and its standard library built for the
sanitizer. CI does the same.

| Argument | Finds |
|---|---|
| `address` | wrong use of memory and leaks (ASan), and undefined behaviour in C and C++ (UBSan) |
| `thread` | data races (TSan) |

Rust has no UBSan. [Miri](driver.md#orders-of-threads) looks for undefined behaviour there. The two files `*.supp` in
`docker/threads/` list what is reported and is no mistake, with the reason.

## Where to change what

| | |
|---|---|
| The bytes of a packet or frame | `wire` in the core, nothing else. `wire/model.rs` is the format as mathematics and changes with it |
| A default value or limit | `Config` in `endpoint.rs` and `StreamConfig` in `channel.rs` of the core, and section 10 of the spec |
| A value that is a guess | [Guess] in the spec. Most have the comment `SPEC-GUESS` in the code |
| Which stream goes first | `scheduler` |
| How fast it sends, what counts as lost | `congestion`, `rtt` and `history`. Run `throughput.rs` before and after |
| Another kind of link | a new `Transport`, see [transports.md](transports.md). The core stays as it is |
| The C interface | `crates/scorpio_udp_ffi`, its header is written by hand and tests compare it with Rust |

## A change of the protocol

1. Write it into [spec.md](spec.md) first. If it is about the handshake, the life of a stream or the scheduler, change
   the [model](models/README.md) as well and let it search.
2. Is it compatible? INIT and INIT_OK may get more bytes at their end, which older versions ignore. Everything else that
   changes the bytes or their meaning needs a new version in the first byte of the packets. Then both sides do not
   understand each other and have to be updated together, like rover and base are.
3. Change `wire` with its model and the bytes in `wire_bytes.rs`, then the part that uses it, with its `ensures`.
4. `scorpio_bridge` has a copy of this repository in `rust/vendor`. It gets the change only when its version is raised
   there, as `rust/docs/design.md` in that repository describes.

## Proofs

Code inside `verus! { }` is proven. `requires` is what a caller must guarantee, `ensures` is what holds afterwards for
every input, and `proof` blocks and `assert` only help the prover. None of them is in the program that runs.

- When a proof fails, Verus names the condition. Add an `assert` for a step in between to find out where it gets lost.
- `requires` of public functions is only `wf()`, so that no input can break a proof. Keep it like that.
- Verus and the crate `vstd` in `Cargo.toml` come from the same release. Raise both together, in `docker/Dockerfile` and
  in `Cargo.toml`, then run `scripts/vendor.sh`.
- `// SAFETY` does not occur in the core and the driver, because `unsafe` is forbidden there. Only the C interface needs
  it.

The [guide of Verus](https://verus-lang.github.io/verus/guide/) explains the language.

## Dependencies

`vendor/` holds the crates, so that a rover can build without network. After a change of `Cargo.lock` run
`scripts/vendor.sh` and commit the result, see [packaging.md](packaging.md).

## Versions

There are no releases and no tags. `scorpio_bridge` names a commit of `master` and holds a copy of it. So every commit
on `master` has to be good, and a change reaches the rover only when the bridge takes it over.

## Commits and pull requests

Work goes through a pull request to `master`, which is squashed. All checks have to pass, and every commit has a
`Signed-off-by` line. Documentation that a change makes wrong is changed in the same pull request.
