ARG BINARY_SOURCE=source

# ── Stage 1: build (source path) ─────────────────────────────────────────────
FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS builder

WORKDIR /build

# Cache workspace dependency compilation separately from source changes.
# All member Cargo.toml files are needed so cargo can resolve the workspace.
COPY Cargo.toml Cargo.lock ./
COPY shasset/Cargo.toml shasset/Cargo.toml
COPY viscous/Cargo.toml viscous/Cargo.toml
RUN mkdir -p shasset/src viscous/src \
    && echo '' > viscous/src/lib.rs \
    && echo 'fn main(){}' > viscous/src/main.rs \
    && echo 'fn main(){}' > shasset/src/main.rs \
    && echo '' > shasset/src/lib.rs \
    && cargo build -p shasset --release --locked \
    && rm -rf shasset/src

# Build the real binary.
COPY shasset/src shasset/src
RUN touch shasset/src/main.rs shasset/src/lib.rs \
    && cargo build -p shasset --release --locked

# ── Stage 2: source binary ────────────────────────────────────────────────────
FROM scratch AS source
COPY --from=builder /build/target/release/shasset /shasset

# ── Stage 3: prebuilt binary ──────────────────────────────────────────────────
FROM scratch AS prebuilt
COPY .ci-prebuilt/shasset/shasset /shasset

FROM ${BINARY_SOURCE} AS binary-source

# ── Stage 4: runtime ──────────────────────────────────────────────────────────
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e

ARG BINARY_SOURCE=source

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=binary-source /shasset /usr/local/bin/shasset

WORKDIR /work

ENTRYPOINT ["shasset"]
CMD ["--help"]
