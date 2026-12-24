#!/bin/sh
# Runs the fuzzers in Docker, see "Fuzzing" in docs/driver.md. Fails when one of them finds something. The input is then in
# fuzz/artifacts/. What reached new code is kept in fuzz/corpus/ and used by the next run.
# Usage: scripts/fuzz.sh SECONDS [hostile_peers|wire|radio_framing]..., all without a name
# Extra options for `docker run` can be passed in DOCKER_ARGS.
set -eu
cd "$(dirname "$0")/.."
seconds="${1:?usage: scripts/fuzz.sh SECONDS [NAME]...}"
shift
[ "$#" -gt 0 ] || set -- hostile_peers wire radio_framing
for name in "$@"; do
    [ -f "fuzz/fuzz_targets/$name.rs" ] || { echo "unknown fuzzer: $name" >&2; exit 2; }
done
image="scorpio-udp-fuzz:$(cksum docker/fuzz/Dockerfile | cut -d" " -f1)"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker/fuzz
for name in "$@"; do
    # shellcheck disable=SC2086
    docker run --rm -v "$PWD:/work" -w /work ${DOCKER_ARGS:-} "$image" \
        cargo fuzz run "$name" -- -max_len=4000 -timeout=20 -max_total_time="$seconds" -print_final_stats=1
done
