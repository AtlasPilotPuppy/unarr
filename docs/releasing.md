# Releasing Unarr

How a version of Unarr is cut, what CI does with it, and what each image
tag means. Issue #11 holds what is still to settle before the first public
release (the user agent towards the Servarr servers, the repository made
public, the documentation for a user).

## Versions

Unarr's version follows semantic versioning: `0.MINOR.PATCH`,
a minor for what is new or changes the
answers, a patch for fixes. It lives in one place, `[workspace.package]
version` in `Cargo.toml`, which every crate inherits and `system/status`
reports as `packageVersion`. The originals' versions, which `version`
reports, move with their pins (`scripts/*-fixture.sh`, issue #9), not with
Unarr's.

0.x versions are released and meant for daily use. They stay below 1.0
because Unarr's own API (its options, the `UNARR_*` variables) may still
change between minors. 1.0 comes once issue #11 is closed and Lidarr has had
its own four weeks in daily use: in the container since 10 December 2026, so
not before 7 January 2027.

## Cutting a version

1. On `main`, with CI green on the commit to release.
2. In `CHANGELOG.md`, rename `## Unreleased` to `## 0.1.0 — 2026-12-01`
   (the version, a dash, the date) and start a new empty `## Unreleased`
   above it. Check the entry: `make release-notes VERSION=0.1.0`.
3. Set `version = "0.1.0"` in `Cargo.toml` and run `cargo check` so that
   `Cargo.lock` follows. In `README.md`, change the previous version to the
   new one everywhere: the link to the latest release, the example tag, and
   the four badges, which read the originals' versions from that tag.
4. Commit both (`Release 0.1.0`), then tag that commit and push the tag:

       git tag -a v0.1.0 -m "Unarr 0.1.0"
       git push origin main v0.1.0

## What CI does with a tag

The workflow is `.github/workflows/ci.yml`, the same as for `main`:

1. `check`: first the tag itself, whose version must be the one in
   `Cargo.toml` and have an entry in `CHANGELOG.md`, or nothing is built and
   nothing published; then `make check`, `make panic-test` and
   `make armv7-smoke` (the armv7 build under `qemu-arm`). Beside it,
   `deny`: `make deny`.
2. `image`: the image for linux/amd64 and linux/arm64, each built natively,
   and linux/arm/v7, cross-compiled on amd64 with zig (no runner runs
   32-bit ARM), with the OCI labels (source, licence, version, revision).
3. `manifest`: one multi-architecture image under the tags below. For a
   tag it waits for `deny`: a version's tags and `latest` are not
   published over an advisory, a build of `main` is.
4. `full`: the full image (below), for the same three architectures, under
   the same tags with `-full`. Nothing waits for it: if it fails, the run
   is red, the default image and the release are out all the same, and the
   `-full` tags stay on the previous build. *Re-run failed jobs* builds it
   again.
5. `release`, for a tag only: the three static binaries are copied out of the
   default images just published (`unarrd-linux-amd64`, `unarrd-linux-arm64`,
   `unarrd-linux-armv7`, the
   same bytes as in the image), with a `SHA256SUMS` file, and a GitHub
   Release named after the tag is created with them and the
   `CHANGELOG.md` entry as its notes. Each binary is checked to be of
   its architecture before it is published.

## Image tags

| Tag | Follows | For |
|---|---|---|
| `latest` | the newest release | the one to use |
| `main` | every push to `main` | whoever wants every change before it is released |
| `0.1.0` | that release, never moved | pinning one version; the way back after a bad upgrade |
| `0.1` | the newest patch of 0.1 | fixes only |
| `latest-full`, `main-full`, `0.1.0-full`, `0.1-full` | the same, for the full image | whoever wants the tools below in the image |

## The full image

The default image is distroless: Unarr alone, no shell. The full one is the
same binary on Debian, with `bash`, `curl`, `jq`, `python3`, `ffmpeg`,
`ffprobe` and `fpcalc` from Debian's packages. User, volume, ports, labels
and health check are the same, so changing the tag is all it takes to go
from one to the other. It is the `full` stage of the `Dockerfile`
(`make docker-full`). On amd64 it is about 240 MB to download, 640 MB
unpacked, against 26 and 67 for the default one.

- **The binary** is copied out of the default image just published, by
  digest, not built again.
- **Security updates**: CI builds this stage without a layer cache, from the
  current `debian:trixie-slim` and with an `apt-get upgrade`, so each build
  has that day's packages. Between builds nothing changes: a published
  version (`0.1.0-full`) keeps the packages of its release day.
- **`tini` is PID 1**, not `unarrd`: it reaps the processes a script
  leaves behind, which would stay as zombies under `unarrd`.

## Dependencies

`make deny` runs `cargo deny check` with `deny.toml`: every RustSec advisory
fails it, unmaintained and yanked crates included; every licence must be one
of those listed there, all of which can be combined with GPL-3.0; crates come
from crates.io only. An advisory that does not apply goes in `ignore` with its
reason, in the same commit as the reason. CI runs it on every push and pull
request, beside `check`.

`rust-version` in `Cargo.toml` is the oldest Rust that builds Unarr: the
highest of the dependencies' own floors (rusqlite 0.41 needs 1.89). Raising
a dependency can raise it; `cargo metadata` lists each crate's
`rust_version`. CI and the image build with the latest stable.
