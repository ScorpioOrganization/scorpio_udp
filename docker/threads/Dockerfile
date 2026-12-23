# Miri is only in nightly versions of Rust. A fixed one, so that a check does not change by itself.
FROM rust:1.100.1-trixie

# The standard library for Miri is built here, because it needs packages that are not in vendor/.
ENV NIGHTLY=nightly-2026-12-23 MIRI_SYSROOT=/opt/miri-sysroot
RUN rustup toolchain install --profile minimal -c miri,rust-src "$NIGHTLY" \
    && cargo "+$NIGHTLY" miri setup
