#!/bin/sh
# Measures which code is covered by tests and which by proofs, see docs/coverage.md. The report goes to target/coverage/.
# With a commit as the first argument there is also a report about the lines added since then.
# The options are the same as for scripts/check.sh.
set -eu
cd "$(dirname "$0")/.."
base="${1:-}"
image="${SCORPIO_UDP_IMAGE:-scorpio-udp-tools:$(cksum docker/Dockerfile | cut -d" " -f1)}"
docker image inspect "$image" >/dev/null 2>&1 || docker build -t "$image" docker

# The compiled tests in target/coverage-build/ stay for the next run.
# target/ can belong to root, because scripts/check.sh writes there from Docker.
docker run --rm -v "$PWD:/work" -w /work "$image" sh -euc '
  rm -rf target/coverage target/coverage-build/counters
  mkdir -p target/coverage/data target/coverview
  chown "$1" target/coverage target/coverage/data target/coverview
' sh "$(id -u):$(id -g)"
set -- --repo "${GITHUB_REPOSITORY:-scorpio_udp}" \
    --branch "${GITHUB_HEAD_REF:-${GITHUB_REF_NAME:-$(git rev-parse --abbrev-ref HEAD)}}" --commit "$(git rev-parse HEAD)"
if [ -n "$base" ]; then
    git diff --unified=0 --no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/ "$base" -- 'crates/*.rs' \
        >target/coverage/data/patch.diff
    set -- "$@" --base "$(git rev-parse "$base")" --diff target/coverage/data/patch.diff
fi

# shellcheck disable=SC2086
docker run --rm -v "$PWD:/work" -w /work ${DOCKER_ARGS:-} "$image" sh -euc '
  data=target/coverage/data
  python3 -B scripts/test_coverage.py

  verus --crate-type=lib --edition 2021 --output-json --time-expanded crates/scorpio_udp_core/src/lib.rs \
    >"$data/verus.json" 2>"$data/verus.log" &
  proofs=$!

  # Counting branches is not stable in Rust yet, RUSTC_BOOTSTRAP allows it. This build is only for the report.
  tests() {
    RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C instrument-coverage -Z coverage-options=branch" CARGO_TARGET_DIR=target/coverage-build \
      LLVM_PROFILE_FILE=/work/target/coverage-build/counters/%p-%8m.profraw cargo test --workspace "$@"
  }
  tests --no-run --message-format=json >"$data/build.json"
  wait "$proofs" || { cat "$data/verus.log"; exit 1; }
  tests

  llvm="$(rustc --print target-libdir)/../bin"
  "$llvm/llvm-profdata" merge -sparse target/coverage-build/counters -o "$data/counters.profdata"
  objects="$(python3 -c "
import json, sys
for line in sys.stdin:
    if line.startswith(\"{\") and (program := json.loads(line).get(\"executable\")):
        print(\"-object\", program)
" <"$data/build.json")"
  export_coverage() {
    "$llvm/llvm-cov" export $objects -instr-profile "$data/counters.profdata" "$@" -sources /work/crates
  }
  export_coverage -format=lcov >"$data/lcov.info"
  export_coverage >"$data/functions.json"

  python3 -B scripts/coverage.py --root . --data "$data" --out target/coverage --crate scorpio_udp_core "$@"
  rm "$data/counters.profdata" "$data/build.json" "$data/functions.json"
' sh "$@"
cat target/coverage/summary.md
