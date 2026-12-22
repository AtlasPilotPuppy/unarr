# syntax=docker/dockerfile:1
# Static musl build with jemalloc as its allocator. Published as
# ghcr.io/unarr-hq/unarr in two images with the same binary: `slim`, the
# default, on distroless, Unarr alone; `full` (--target full, the -full tags),
# on Debian with the tools custom scripts use.
#
# The official web UIs are embedded at compile time from crates/unarr-api/ui/sonarr,
# ui/radarr, ui/prowlarr and ui/lidarr, and Prowlarr's indexer definitions from
# crates/unarr-core/definitions/prowlarr, which `make ui` fills in before the build
# (CI does this); without them the image serves the API and a placeholder page.
#
# amd64 and arm64 build natively, each on a runner of its architecture.
# linux/arm/v7 (32-bit ARM) is cross-compiled on the build platform, with
# zig as the C compiler and linker (scripts/zigbuild-requirements.txt):
# no runner runs AArch32, and the build under QEMU would take an hour.
ARG TARGETARCH

FROM rust:1-alpine AS build-native
# make builds jemalloc, the allocator of the musl build (crates/unarrd/Cargo.toml).
RUN apk add --no-cache musl-dev make
WORKDIR /src
COPY . .
RUN cargo build --release --locked --bin unarrd \
 && mkdir -p /out/config && cp target/release/unarrd /out/

# Debian, not Alpine: cargo-zigbuild has no wheel for musl hosts. The
# binary is the same static musl build all the same.
FROM --platform=$BUILDPLATFORM rust:1-slim AS build-cross-armv7
RUN apt-get update && apt-get install -y --no-install-recommends make python3-venv \
 && rm -rf /var/lib/apt/lists/*
COPY scripts/zigbuild-requirements.txt /tmp/
RUN python3 -m venv /zig && /zig/bin/pip install --no-cache-dir -q -r /tmp/zigbuild-requirements.txt \
 && rustup target add armv7-unknown-linux-musleabihf
ENV PATH=/zig/bin:$PATH
WORKDIR /src
COPY . .
RUN cargo zigbuild --release --locked --bin unarrd --target armv7-unknown-linux-musleabihf \
 && mkdir -p /out/config && cp target/armv7-unknown-linux-musleabihf/release/unarrd /out/

# The stage of the target's architecture; BuildKit builds no other.
FROM build-native AS build-amd64
FROM build-native AS build-arm64
FROM build-cross-armv7 AS build-arm
FROM build-${TARGETARCH} AS build

FROM gcr.io/distroless/static-debian12:nonroot AS slim
# What the image is, for registries and scanners. CI passes the tag (or the
# branch) and the commit; a local build says dev.
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="Unarr" \
      org.opencontainers.image.description="Sonarr, Radarr, Prowlarr and Lidarr, reimplemented in Rust, with their own web UIs and APIs" \
      org.opencontainers.image.source="https://github.com/unarr-hq/unarr" \
      org.opencontainers.image.licenses="GPL-3.0-or-later" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
COPY --from=build /out/unarrd /usr/local/bin/unarrd
# The daemon runs as the nonroot user (65532) and creates /config/<personality>
# at start, so the volume's mount point must belong to it. A host directory
# mounted over it keeps the host's owner: run with --user to match.
COPY --from=build --chown=65532:65532 /out/config /config
EXPOSE 8989 7878 9696 8686
VOLUME ["/config"]
# RUST_LOG is not set here: a set RUST_LOG overrides the Log Level of
# Settings > General, which would then never apply in a container.
ENV UNARR_CONFIG=/config
# No shell and no curl in this image: the daemon asks itself. The first
# start may be importing a database, hence the long start period. Every
# probe starts a process in the container, which is not free on a small
# NAS: two minutes between them.
HEALTHCHECK --interval=2m --timeout=10s --start-period=2m --retries=3 \
    CMD ["/usr/local/bin/unarrd", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/unarrd"]

# Everything but the packages and the init is as in `slim`, so that changing
# the tag is all it takes to change image: keep the two in step.
FROM debian:trixie-slim AS full
# The upgrade brings the security fixes newer than the base image. CI builds
# this stage without a layer cache, or both would be as old as the cache.
# Each tool is run once: one that does not start fails the build.
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends \
        bash ca-certificates curl ffmpeg jq libchromaprint-tools python3 tini tzdata \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -g 65532 nonroot \
 && useradd -u 65532 -g 65532 -m nonroot \
 && for tool in "bash --version" "curl --version" "jq --version" "python3 --version" \
        "ffmpeg -version" "ffprobe -version" "fpcalc -version"; do $tool >/dev/null || exit 1; done
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="Unarr" \
      org.opencontainers.image.description="Sonarr, Radarr, Prowlarr and Lidarr, reimplemented in Rust, with their own web UIs and APIs" \
      org.opencontainers.image.source="https://github.com/unarr-hq/unarr" \
      org.opencontainers.image.licenses="GPL-3.0-or-later" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
# From `slim`, not `build`: CI puts the image it has just published in the
# place of that stage, and the binary is the same bytes, not a second build.
COPY --from=slim /usr/local/bin/unarrd /usr/local/bin/unarrd
COPY --from=slim --chown=65532:65532 /config /config
USER 65532
WORKDIR /home/nonroot
EXPOSE 8989 7878 9696 8686
VOLUME ["/config"]
ENV UNARR_CONFIG=/config \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
HEALTHCHECK --interval=2m --timeout=10s --start-period=2m --retries=3 \
    CMD ["/usr/local/bin/unarrd", "healthcheck"]
# A script can leave children behind, which go to PID 1: unarrd does not reap
# them, tini does.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/unarrd"]

# Last, so that a build without a target gives the default image.
FROM slim
