# For scripts/fuzz.sh.
FROM rust:1.100.1-trixie
RUN cargo install --locked cargo-fuzz@0.13.2
# The sanitizer of the fuzzers is only in nightly versions of Rust. This lets the normal compiler use it.
ENV RUSTC_BOOTSTRAP=1
