#!/bin/sh
# Runs every check in Docker: format, lints, tests, a build without std, and the proofs.
# The image is built again when docker/Dockerfile changes.
# Extra options for `docker run` can be passed in DOCKER_ARGS, another image in SCORPIO_UDP_IMAGE.
set -eu
cd "$(dirname "$0")/.."
image="${SCORPIO_UDP_IMAGE:-scorpio-udp-tools:$(cksum docker/Dockerfile | cut -d" " -f1)}"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker
# shellcheck disable=SC2086
docker run --rm -v "$PWD:/work" -w /work ${DOCKER_ARGS:-} "$image" sh -euc '
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build -p scorpio_udp_core --target aarch64-unknown-none
  cargo +1.88.0 build -p scorpio_udp_core -p scorpio_udp -p scorpio_udp_ffi --target-dir target/msrv
  verus --crate-type=lib --edition 2021 crates/scorpio_udp_core/src/lib.rs
'
