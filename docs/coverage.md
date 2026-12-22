# Coverage

The workflow `Coverage` runs on every push to `master`, and on a pull request that has the label `coverage`. There it
leaves a message with the coverage of the whole code and of the lines that the pull request adds.

| Column | A line counts as covered when |
| --- | --- |
| Lines: tests | a test ran it |
| Lines: proofs | it belongs to a function that Verus proved |
| Lines: both | both are true |
| Lines: any | at least one is true |
| Branches: tests | (branches, not lines) a test took this side of a condition |

Only lines in `src/` for which the compiler makes code count. Tests, examples, contracts and proofs do not.

## What a proof covers

Verus proves whole functions, so either all lines of a function are covered by a proof or none. For a proved function
it is certain, for every input that its `requires` allows, that it does not panic or overflow, that it keeps the
`requires` of everything it calls, and that its `ensures` holds. A proof does not say that the `ensures` describes all
that matters: a function without one is only proved to be free of panics. Nobody checks that callers outside of the
proven code, which is everything but `scorpio_udp_core`, keep the `requires`.

`scripts/coverage.py` takes the proved functions from the output of Verus and their lines from the coverage data of the
compiler. It stops with an error when a proof failed, or when it cannot find a proved function.

## On your computer

```sh
./scripts/coverage.sh            # the whole code
./scripts/coverage.sh master     # and the lines added since master
./scripts/coverview.sh           # pages for a browser
```

Both need only Docker, git and Python. The first one writes to `target/coverage/`:

- `summary.md`: the table of the message
- `details.txt`: the numbers of every crate, the functions of the core without a proof, and all lines that neither a
  test nor a proof covers
- `full/` and `patch/`: the data for Coverview

`coverview.sh` makes `site-full/index.html` and `site-patch/index.html` from it. In CI the same files are the artifacts
`coverage-data`, `coverview-site` and `coverview-site-patch`, which are kept for 14 days.
