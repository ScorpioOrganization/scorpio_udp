#!/bin/sh
# Tries many orders of the threads with Miri in Docker, see "Orders of threads" in docs/driver.md.
# SEEDS is how many orders it tries of each test, 8 by default. Extra options for `docker run` can be passed in DOCKER_ARGS.
set -eu
cd "$(dirname "$0")/.."
image="scorpio-udp-threads:$(cksum docker/threads/Dockerfile | cut -d" " -f1)"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker/threads
# With the clock of Miri itself, time passes with the work that is done, and a seed always means the same run.
# shellcheck disable=SC2086
docker run --rm -v "$PWD:/work" -w /work -e "SEEDS=${SEEDS:-8}" ${DOCKER_ARGS:-} "$image" sh -euc '
  export MIRIFLAGS="-Zmiri-isolation-error=warn-nobacktrace -Zmiri-many-seeds=0..$SEEDS"
  cargo "+$NIGHTLY" miri test -q -p scorpio_udp --test threads --target-dir target/miri
'
