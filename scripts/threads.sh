#!/bin/sh
# Tries many orders of the threads in Docker, see "Orders of threads" in docs/driver.md.
# Usage: scripts/threads.sh [loom|miri]..., both without an argument
# SEEDS is how many orders Miri tries of each test, 8 by default. Extra options for `docker run` can be passed in
# DOCKER_ARGS.
set -eu
cd "$(dirname "$0")/.."
[ "$#" -gt 0 ] || set -- loom miri
for tool in "$@"; do
    case "$tool" in loom | miri) ;; *) echo "unknown tool: $tool" >&2; exit 2 ;; esac
done
image="scorpio-udp-threads:$(cksum docker/threads/Dockerfile | cut -d" " -f1)"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker/threads
# shellcheck disable=SC2016,SC2086
docker run --rm -v "$PWD:/work" -w /work -e "SEEDS=${SEEDS:-8}" ${DOCKER_ARGS:-} "$image" sh -euc '
  for tool in "$@"; do
    if [ "$tool" = loom ]; then
      cargo run --release --locked --manifest-path loom/Cargo.toml --target-dir target/loom
    else
      # With the clock of Miri itself, time passes with the work that is done, and a seed always means the same run.
      MIRIFLAGS="-Zmiri-isolation-error=warn-nobacktrace -Zmiri-many-seeds=0..$SEEDS" \
        cargo "+$NIGHTLY" miri test -q -p scorpio_udp --test threads --target-dir target/miri
    fi
  done
' sh "$@"
