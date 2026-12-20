<p align="center">
  <img src="docs/logo/unarr.svg" alt="Unarr logo" width="160">
</p>

# Unarr

[![CI](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

Unarr is one small binary that replaces Sonarr, Radarr, Prowlarr and
Lidarr: the same APIs, the official web UIs and the same API keys, with
your existing databases imported at first start, so the tools around them
keep working unchanged. Each application it replaces runs inside it as a
*personality*, with its own port, database, settings and API key. The
name reads as *un arr*, Italian for "one arr": one in place of four.

It needs a fraction of the memory. At rest, each set measured on the same
machine ([docs/originals-comparison.md](docs/originals-comparison.md)):

| | Originals | Unarr | Less | Measured on |
|---|--:|--:|--:|---|
| Sonarr and Radarr | 523 MiB | 42 MiB | 92 % | about 40 series and 200 movies, 2026-12-15 |
| Sonarr, Radarr and Prowlarr | 693 MiB | 52 MiB | 92 % | 20 indexers, about 40 series and 200 movies, 2026-12-18 |
| Lidarr | 252 MiB | 29 MiB | 88 % | about 10 artists and 3,200 tracks, 2026-12-12 |
| Sonarr, Radarr, Prowlarr and Lidarr | 960 MiB | 57 MiB | 94 % | 20 indexers, about 40 series, 200 movies and 10 artists, 2026-12-18 |

In daily use, with the four personalities and their searches, imports and
syncs, the process's RSS had a daily median of 85 to 175 MiB from 14 to 20
December 2026, at most 241 MiB that week
([#10](https://github.com/unarr-hq/unarr/issues/10)).

It answers faster, too. The slowest of a hundred calls to the lists of the
web UI, each set measured on the same machine on 2026-12-15
([docs/DESIGN.md, section 9](docs/DESIGN.md#9-non-functional-targets)):

| | Originals | Unarr | Less | Measured on |
|---|--:|--:|--:|---|
| Sonarr's series | 333 ms | 86 ms | 74 % | about 1,000 series |
| Radarr's movies | 375 ms | 10 ms | 97 % | about 2,000 movies |
| Radarr's collections | 118 ms | 3.5 ms | 97 % | about 2,000 movies |
| A page of Radarr's history | 55 ms | 23 ms | 58 % | about 2,000 movies |

The first version, [0.1.0](https://github.com/unarr-hq/unarr/releases/tag/v0.1.0),
was released on 20 December 2026, after the four-week soak
([#10](https://github.com/unarr-hq/unarr/issues/10)): see
[CHANGELOG.md](CHANGELOG.md) and [ROADMAP.md](ROADMAP.md).

## Getting started

The image is `ghcr.io/unarr-hq/unarr`, for amd64, arm64 and armv7
(32-bit ARM: a Raspberry Pi 2, an older ARM NAS).

| Tag | Follows |
|---|---|
| `main` | every push to `main`: use this one until the first release |
| `latest` | the newest release, from 0.1.0 on. Do not use it before 0.1.0: until then it is an old build of `main` that no longer moves |
| `0.1.0` | that release, never moved: the way back after a bad upgrade |
| `0.1` | the newest patch of 0.1 |

Each personality listens on the port of the application it replaces, read
from its `config.xml`: Sonarr 8989, Radarr 7878, Prowlarr 9696, Lidarr 8686
by default. `/config` holds Unarr's own data, one folder per personality.
The container runs as user 65532: when `/config` is a host folder, set
`user:` to its owner.

### A fresh install

Create the data folder first, so that it belongs to you and not to root
(Docker would create it as root, and Unarr could not write there):

```sh
mkdir unarr
```

```yaml
services:
  unarr:
    image: ghcr.io/unarr-hq/unarr:main
    user: "1000:1000"            # owner of ./unarr
    environment:
      UNARR_PERSONALITIES: sonarr
    ports:
      - "8989:8989"
    volumes:
      - ./unarr:/config
      - /data:/data              # your media and downloads
    restart: unless-stopped
```

Only Sonarr runs unless `UNARR_PERSONALITIES` says otherwise
(`sonarr,radarr,prowlarr,lidarr` for all four). A blank start generates a
new API key, as the originals do.

### Moving from Sonarr, Radarr, Prowlarr and Lidarr

Unarr imports each original at its first start: the database
(`sonarr.db`, `radarr.db`, `prowlarr.db`, `lidarr.db`) and `config.xml`, with the port,
URL base, API key, login and authentication settings. It copies the
posters in `MediaCover`, and Prowlarr's `Definitions/` and
`Definitions/Custom/`, into its own folder. It opens the original's
database read-only and changes none of its data.

1. Stop the originals. Back up their config folders.
2. Mount each config folder, and your media and downloads at the same
   paths the originals saw: the imported root folders and download client
   paths are used as they are. The config folders can be mounted
   read-only (`:ro`).
3. Create `./unarr` (as above) and start Unarr, here with all four:

   ```yaml
   services:
     unarr:
       image: ghcr.io/unarr-hq/unarr:main
       user: "1000:1000"
       environment:
         UNARR_PERSONALITIES: sonarr,radarr,prowlarr,lidarr
         UNARR_IMPORT_FROM: /import/sonarr,/import/radarr,/import/prowlarr,/import/lidarr
       ports:
         - "8989:8989"
         - "7878:7878"
         - "9696:9696"
         - "8686:8686"
       volumes:
         - ./unarr:/config
         - ./sonarr:/import/sonarr:ro
         - ./radarr:/import/radarr:ro
         - ./prowlarr:/import/prowlarr:ro
         - ./lidarr:/import/lidarr:ro
         - ./fpcalc:/usr/local/bin/fpcalc:ro   # Lidarr's fingerprints, below
         - /data:/data
       networks:
         media:
           aliases: [sonarr, radarr, prowlarr, lidarr]
       restart: unless-stopped
   networks:
     media:
       external: true             # the network your other containers use
   ```

   Lidarr fingerprints new downloads with chromaprint's `fpcalc`, which
   the image does not carry, as it does not carry `ffprobe`: mount a
   static one at `/usr/local/bin/fpcalc`. On x86_64, chromaprint's own
   release (`upstream/fpcalc.pin`, `x86_64.url`). On ARM64, whose
   chromaprint release needs a C library the image does not have, and on
   armv7, which chromaprint does not build for, the static build
   `make fpcalc-arm64` or `make fpcalc-armv7` makes, or the same binary
   attached to the GitHub release
   [`fpcalc-1.6.0`](https://github.com/unarr-hq/unarr/releases/tag/fpcalc-1.6.0)
   (`fpcalc-1.6.0-linux-arm64`, `fpcalc-1.6.0-linux-armv7`); either way
   its SHA-256 is `arm64.sha256` or `armv7.sha256` in the pin. Without `fpcalc`, Lidarr's
   health page says so and imports go on without fingerprints.

   Each personality takes the folder that holds its database. A folder
   without one stops the start with a message, rather than starting blank.
4. Open the web UIs and log in as before.
5. Once the first start has imported them, the `/import/...` mounts and
   `UNARR_IMPORT_FROM` can be removed from the compose file: Unarr keeps
   its own copy in `./unarr` and reads only that. Left in place, they do
   no harm. Keep the originals' folders on the host: they are the way
   back.

What keeps working unchanged: every client holding an original's API key
and address. Prowlarr, Bazarr and Recyclarr were run against Unarr's
Sonarr and Radarr and needed no change; Prowlarr, Unpackerr and
Cleanuparr were run against Unarr's Lidarr on the maintainer's
installation and passed. The tests replay Prowlarr's sync as recorded
with the real Lidarr, and the requests of Unpackerr, its import hook and
Cleanuparr, written from their sources, as the real Lidarr answered them.
The aliases keep the host names
(`sonarr`, `radarr`, `prowlarr`, `lidarr`) your other containers already use, on the
network they share: a network declared in this file without
`external: true` would be a new one of its own. The indexers Prowlarr
synced into Sonarr, Radarr and Lidarr keep working at the Prowlarr address they
were given.

Clients that reach the originals by address rather than by name:

- **The same host, the ports published**: nothing changes. Unarr publishes
  the same four ports; stop the originals first, or the ports are taken.
- **The originals on different hosts, or each with its own IP** (macvlan,
  VMs): Unarr has one address. Point those clients at it, or give Unarr the
  address the most used one had. Prowlarr holds addresses too: in
  *Settings → Apps*, set each app's server and *Prowlarr Server* to Unarr's,
  and the next sync gives the apps' indexers the new one.
- **A reverse proxy with a name per app**: the clients keep the names; point
  each name at Unarr's port for that app.

**The way back**: stop Unarr and start the original on its own folder,
whose data Unarr has not changed. The original does not know what Unarr
did meanwhile (grabs, imports, new series or movies, changed settings).

[docs/configuration.md](docs/configuration.md) lists every option and
variable, the originals' environment overrides, the log files and the
health check.

## Major features

- Sonarr, Radarr, Prowlarr and Lidarr at the versions pinned in
  [upstream/](upstream), as their clients see them: `/api/v3` and
  `/api/v1`, the SignalR feed, the official web UIs, every settings page.
- Search on Newznab and Torznab indexers, with the originals' decision
  rules (qualities, profiles, custom formats).
- Download clients: SABnzbd, NZBGet, qBittorrent, Transmission.
- Completed downloads imported and renamed, media info through `ffprobe`
  (not in the image: mount a static build at `/usr/local/bin/ffprobe`,
  such as the `ffprobe` of John Van Sickle's
  [static FFmpeg builds](https://johnvansickle.com/ffmpeg/): `amd64`, `arm64`, or `armhf` for armv7).
- Series, movies, artists and albums looked up, added and refreshed from
  the originals' metadata servers (`api.lidarr.audio` for Lidarr).
- Notifications: Discord, webhook, Plex. Import lists: Simkl, and IMDb
  lists for Radarr.
- Prowlarr: the Cardigann indexer definitions with their daily update, the
  native indexers, FlareSolverr and HTTP or SOCKS proxies, the sync into
  Sonarr, Radarr and Lidarr, inside Unarr or outside it.
- Prowlarr answers a search repeated within 15 minutes from what the
  indexers answered the first time, e.g. an interactive search after an
  automatic one: fewer queries against the indexers' limits, but a release
  published meanwhile shows up only once that answer expires
  (`--search-cache-minutes`, 0 turns it off; the originals ask every time).
- A backlog search, on by default at one search a day per application:
  missing and cutoff-unmet episodes, movies or albums searched one at a
  time by default (more with `UNARR_<APP>_BACKLOG_COUNT`), the oldest
  searched first, so the backlog is found without *Search All* and its burst of
  requests (`UNARR_<APP>_BACKLOG_MINUTES`, [docs/configuration.md](docs/configuration.md#backlog-search)).
- Backups and restore, an original's backup included.
- One static binary, one process; an internal error costs one request or
  one command, not the process.

### What it does not do

- Other notifications, import lists, download clients or indexer kinds:
  they keep their settings and do nothing.
- Metadata files (Kodi, Emby and the like); import scripts.
- HTTPS (put a reverse proxy in front); OIDC sign-in; a UI language other
  than English; PostgreSQL; its own updater (change the image tag).
- For Lidarr: extra files (lyrics and the like),
  `DownloadedAlbumsScan`, artists added by a scan, tag writing of formats
  other than FLAC and MP3, and Lidarr's plugins: Lidarr 3 loads .NET
  assemblies from its data folder, which Unarr cannot. `system/plugins`
  lists none, and an install is refused. `docs/phase-6-lidarr.md` has the
  details.

[docs/radarr-left-out.md](docs/radarr-left-out.md) lists what is left out by
decision for Radarr, and [docs/audit/README.md](docs/audit/README.md) the
audits against the originals and what each found.

Clients read the original's version in `system/status` (`version`), and
Unarr's own in `packageVersion`; [CHANGELOG.md](CHANGELOG.md) says which
originals each release answers as. New original releases are followed one
by one ([#9](https://github.com/unarr-hq/unarr/issues/9)).

## Contribute

Report bugs and questions in [GitHub issues](https://github.com/unarr-hq/unarr/issues).

For a difference from the original, attach:

- Unarr's version (*Package Version* in System > Status, or the image
  tag) and the personality;
- what you did, what the original does, what Unarr does;
- the request and the answer when an API client is involved;
- the log at debug or trace level (`/config/<personality>/logs/` in the
  image).

Remove API keys, passwords, host names and paths first. Do not attach a
database or `config.xml`: they hold credentials.

## Support

Unarr is free. If it saves you time, you can
[sponsor it on GitHub](https://github.com/sponsors/bateman),
[support it on Patreon](https://patreon.com/Unarr) or
[buy me a coffee](https://buymeacoffee.com/bateman).

<p>
  <a href="https://github.com/sponsors/bateman"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/support/sponsor-github-dark.png"><img src="docs/support/sponsor-github-light.png" alt="Sponsor on GitHub" height="40"></picture></a>
  <a href="https://patreon.com/Unarr"><img src="docs/support/patreon.png" alt="Support on Patreon" height="40"></a>
  <a href="https://buymeacoffee.com/bateman"><img src="docs/support/buy-me-a-coffee.png" alt="Buy me a coffee" height="40"></a>
</p>

Because Unarr is built on their work, half of every donation goes to the [Sonarr](https://opencollective.com/sonarr),
[Radarr](https://opencollective.com/radarr), [Prowlarr](https://opencollective.com/prowlarr), and [Lidarr](https://opencollective.com/lidarr)
teams, in equal parts, through their Open Collective pages. You can also donate to them directly.

## Development

Unarr is written in Rust. `make ui` fetches the official web UIs and
Prowlarr's indexer definitions at the pinned versions; `make check` runs
formatting, clippy and the tests, as CI does. See
[docs/development.md](docs/development.md) for the other targets.

## License

[GPL-3.0-or-later](LICENSE). Unarr reuses code from the GPL-licensed
Sonarr, Radarr, Prowlarr and Lidarr projects where it makes sense.

Unarr is not affiliated with Sonarr, Radarr, Prowlarr, Lidarr or the
Servarr team. The embedded web UIs are their builds and carry their names
and logos.
