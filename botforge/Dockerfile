ARG BINARY_SOURCE=source

# ── Stage 1: build (source path) ─────────────────────────────────────────────
FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS builder

WORKDIR /build

# Cache workspace dependency compilation separately from source changes.
# All member Cargo.toml files are needed so cargo can resolve the workspace.
COPY Cargo.toml Cargo.lock ./
COPY shasset/Cargo.toml shasset/Cargo.toml
COPY botforge/Cargo.toml botforge/Cargo.toml
RUN mkdir -p shasset/src botforge/src \
    && echo '' > shasset/src/lib.rs \
    && echo 'fn main(){}' > shasset/src/main.rs \
    && echo 'fn main(){}' > botforge/src/main.rs \
    && cargo build -p botforge --release --locked \
    && rm -rf shasset/src botforge/src

# Build the real binary.
COPY shasset/src shasset/src
COPY botforge/src botforge/src
RUN touch shasset/src/lib.rs shasset/src/main.rs botforge/src/main.rs \
    && cargo build -p botforge --release --locked

# ── Stage 2: source binary ────────────────────────────────────────────────────
FROM scratch AS source
COPY --from=builder /build/target/release/botforge /botforge

# ── Stage 3: prebuilt binary ──────────────────────────────────────────────────
FROM scratch AS prebuilt
COPY .ci-prebuilt/botforge/botforge /botforge

FROM ${BINARY_SOURCE} AS binary-source

# ── Stage 4: runtime (batteries-included) ────────────────────────────────────
# botforge orchestrates external tools by shelling out; bake the full toolchain
# so subcommands work reproducibly inside the container without host deps.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

ARG BINARY_SOURCE=source

# Install orchestration toolchain:
#   qemu-system-x86               — qemu-system-x86_64 (VM runtime)
#   libnss-wrapper                — uid/gid passthrough support in entrypoint
#   ca-certificates               — TLS roots
#   cloud-image-utils / curl / jq — ancillary runtime utilities
#
# openssh-client is intentionally absent: botforge uses a pure-Rust SSH/SFTP
# implementation (russh + russh-sftp) and no longer shells out to ssh/scp/ssh-keygen.
#
# qemu-utils (qemu-img) is intentionally absent: overlay creation and disk
# resize are now handled natively in Rust (crate::compress::qcow2), so the
# runtime image no longer depends on the qemu-utils package.
#
# xorriso and genisoimage are intentionally absent: ISO building (cidata seed
# and payload ISOs) is now handled natively in Rust (crate::iso via hadris-iso),
# so the runtime image no longer depends on these tools.
#
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        awscli \
        ca-certificates \
        cloud-image-utils \
        curl \
        jq \
        libnss-wrapper \
        qemu-system-x86 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=binary-source /botforge /usr/local/bin/botforge
COPY --chmod=0755 botforge/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

# Create the canonical home for container-shipped plugins.
# System-installed plugins (.so files) live here so that botforge config can
# reference them with absolute paths like /usr/share/botforge/plugins/libfoo.so.
RUN mkdir -p /usr/share/botforge/plugins

# Stage the pigz build/compressor plugin.  libpigz.so is built alongside the
# binary (same toolchain / glibc) and staged to .ci-plugins/ by the CI job
# before the docker buildx invocation so ABI and glibc versions match exactly.
COPY .ci-plugins/libpigz.so /usr/share/botforge/plugins/libpigz.so

# Stage the github publish/github plugin.  libgithub.so is built alongside
# libpigz.so (same toolchain / glibc / ABI version) and staged to
# .ci-plugins/ by the CI job before docker buildx.
COPY .ci-plugins/libgithub.so /usr/share/botforge/plugins/libgithub.so

# Stage the docker assert/docker plugin.
COPY .ci-plugins/libdocker.so /usr/share/botforge/plugins/libdocker.so

WORKDIR /work

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["--help"]
