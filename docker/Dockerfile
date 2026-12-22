# Tools for building, testing and proving. Nothing is installed on the host.
# trixie, because the solver that Verus ships needs glibc 2.39 or newer.
FROM rust:1.100.1-trixie

RUN rustup component add clippy rustfmt llvm-tools \
    && rustup target add aarch64-unknown-none \
    && rustup toolchain install --profile minimal 1.88.0

# Verus and the crate `vstd` in Cargo.toml must come from the same release.
ARG VERUS=0.2026.12.20.7c69201
ARG VERUS_SHA256=eadaef1792343e7bb8c220d63411d228d898085f5a66bca79e15754cf443b365
RUN curl -fsSL -o /tmp/verus.zip \
        "https://github.com/verus-lang/verus/releases/download/release/${VERUS}/verus-${VERUS}-x86-linux.zip" \
    && echo "${VERUS_SHA256}  /tmp/verus.zip" | sha256sum -c - \
    && python3 -c "import zipfile; zipfile.ZipFile('/tmp/verus.zip').extractall('/opt')" \
    && mv /opt/verus-x86-linux /opt/verus && chmod -R +x /opt/verus && rm /tmp/verus.zip \
    && rustup toolchain install --profile minimal 1.100.1-x86_64-unknown-linux-gnu
ENV PATH="/opt/verus:${PATH}"
WORKDIR /work
