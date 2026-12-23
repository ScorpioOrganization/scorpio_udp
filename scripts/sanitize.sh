#!/bin/sh
# Runs the tests of the driver and of the C and C++ interface in Docker with sanitizers, see "Sanitizers" in
# docs/maintaining.md. Fails when one of them finds something.
# Usage: scripts/sanitize.sh [address|thread]..., both without an argument
# Extra options for `docker run` can be passed in DOCKER_ARGS.
set -eu
cd "$(dirname "$0")/.."
[ "$#" -gt 0 ] || set -- address thread
for sanitizer in "$@"; do
    case "$sanitizer" in address | thread) ;; *) echo "unknown sanitizer: $sanitizer" >&2; exit 2 ;; esac
done
image="scorpio-udp-threads:$(cksum docker/threads/Dockerfile | cut -d" " -f1)"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker/threads
for sanitizer in "$@"; do
    # The sanitizers of GCC need a fixed memory layout, and turning off its randomization is not allowed by default.
    # shellcheck disable=SC2086
    docker run --rm --security-opt seccomp=unconfined -v "$PWD:/work" -w /work ${DOCKER_ARGS:-} "$image" \
        setarch -R bash docker/threads/sanitize.sh "$sanitizer"
done
