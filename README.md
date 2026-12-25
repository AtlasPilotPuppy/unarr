<p align="center">
  <img src="docs/logo/unarr.svg" alt="Unarr logo" width="160">
</p>

# Unarr

[![Latest release](https://img.shields.io/github/v/release/unarr-hq/unarr?label=release&color=6f42c1)](https://github.com/unarr-hq/unarr/releases/latest)
[![Sonarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fv0.3.0%2Fupstream%2Fsonarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Sonarr&color=007d9e)](https://github.com/Sonarr/Sonarr/releases)
[![Radarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fv0.3.0%2Fupstream%2Fradarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Radarr&color=9a6c00)](https://github.com/Radarr/Radarr/releases)
[![Prowlarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fv0.3.0%2Fupstream%2Fprowlarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Prowlarr&color=c95500)](https://github.com/Prowlarr/Prowlarr/releases)
[![Lidarr](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fraw.githubusercontent.com%2Funarr-hq%2Funarr%2Fv0.3.0%2Fupstream%2Flidarr.pin&search=%5Eversion%20%3D%20%28.%2B%29%24&replace=%241&flags=m&label=Lidarr&color=00804a)](https://github.com/Lidarr/Lidarr/releases)<br>
[![CI](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/unarr-hq/unarr/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

Unarr is one small binary that replaces Sonarr, Radarr, Prowlarr and
Lidarr: the same APIs and the official web UIs, with your existing
databases imported at first start, so the tools around them keep working
unchanged. Each application it replaces runs inside it as a
*personality*, with its own port, database, settings and API key. The
name reads as *un arr*, Italian for "one arr": one in place of four.

It needs a fraction of the memory, at rest:

| | Originals | Unarr | Less |
|---|--:|--:|--:|
| Sonarr and Radarr | 523 MiB | 42 MiB | 92 % |
| Sonarr, Radarr and Prowlarr | 693 MiB | 52 MiB | 92 % |
| Lidarr | 252 MiB | 29 MiB | 88 % |
| All four | 960 MiB | 57 MiB | 94 % |

In daily use, with all four at work, it uses 85 to 175 MiB.

It answers faster, too. The slowest of a hundred calls to the lists of the
web UI:

| | Originals | Unarr | Less |
|---|--:|--:|--:|
| Sonarr's series | 333 ms | 86 ms | 74 % |
| Radarr's movies | 375 ms | 10 ms | 97 % |
| Radarr's collections | 118 ms | 3.5 ms | 97 % |
| A page of Radarr's history | 55 ms | 23 ms | 58 % |

## Getting started

The image is `ghcr.io/unarr-hq/unarr`, for amd64, arm64 and armv7.

| Tag | Version |
|---|---|
| `latest` | Latest stable release (recommended) |
| `latest-full` | The same, with the tools for custom scripts |
| `x.y.z`, `x.y.z-full` | A specific release, e.g. `0.3.0` |
| `main`, `main-full` | Development build |

Choose a `-full` image if you run custom scripts: it adds `bash`, `curl`,
`jq`, `python3` and `ffmpeg`. It also includes `ffprobe` and `fpcalc`, which
the standard image needs you to add yourself. It is larger: about 240 MB to
download, instead of 26.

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
    image: ghcr.io/unarr-hq/unarr:latest
    user: "1000:1000"            # owner of ./unarr
    environment:
      UNARR_PERSONALITIES: sonarr,radarr,prowlarr,lidarr
    ports:
      - "8989:8989"              # Sonarr
      - "7878:7878"              # Radarr
      - "9696:9696"              # Prowlarr
      - "8686:8686"              # Lidarr
    volumes:
      - ./unarr:/config
      - /data:/data              # your media and downloads
    restart: unless-stopped
```

If you don't want one of them, remove it from `UNARR_PERSONALITIES`, and
its port from `ports`.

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
3. Create `./unarr` (as above) and start Unarr:

   ```yaml
   services:
     unarr:
       image: ghcr.io/unarr-hq/unarr:latest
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
         - ./fpcalc:/usr/local/bin/fpcalc:ro   # not needed with latest-full
         - /data:/data
       networks:
         media:
           aliases: [sonarr, radarr, prowlarr, lidarr]
       restart: unless-stopped
   networks:
     media:
       external: true             # the network your other containers use
   ```

   Lidarr needs chromaprint's `fpcalc` to fingerprint downloads. The `-full`
   image includes it. With the standard one, mount a static build at
   `/usr/local/bin/fpcalc`:
   [chromaprint's own](https://github.com/acoustid/chromaprint/releases/tag/v1.6.0)
   on amd64, [ours](https://github.com/unarr-hq/unarr/releases/tag/fpcalc-1.6.0)
   on arm64 and armv7. Without it, Lidarr imports without fingerprints.

   Each personality takes the folder that holds its database. A folder
   without one stops the start with a message, rather than starting blank.
4. Open the web UIs and log in as before.
5. Once the first start has imported them, the `/import/...` mounts and
   `UNARR_IMPORT_FROM` can be removed from the compose file: Unarr keeps
   its own copy in `./unarr` and reads only that. Left in place, they do
   no harm. Keep the originals' folders on the host: they are the way
   back.

What keeps working unchanged: every client that has an original's API key
and address, such as Prowlarr, Bazarr, Recyclarr, Unpackerr and Cleanuparr.
The aliases keep the host names (`sonarr`, `radarr`, `prowlarr`, `lidarr`)
your other containers already use, on the network they share.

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

- The official web UIs, with every settings page, and the same APIs.
- Indexer search with the originals' qualities, profiles and custom formats.
- Download clients: SABnzbd, NZBGet, qBittorrent, Transmission.
- Automatic import and renaming of completed downloads. Media info needs
  [`ffprobe`](https://johnvansickle.com/ffmpeg/): the `-full` image includes
  it; with the standard one, mount a static build at `/usr/local/bin/ffprobe`.
- Notifications: Discord, email, Telegram, webhook.
- Library updates in Plex, Emby and Jellyfin.
- [Custom scripts](docs/configuration.md#custom-scripts) in all four
  applications, with the same events and variables as the originals.
- Import lists: Simkl, plus IMDb and TMDb for Radarr.
- Prowlarr's indexers, FlareSolverr, proxies, and sync with Sonarr, Radarr
  and Lidarr.
- Fewer requests to your indexers: a search repeated within 15 minutes is
  answered from memory.
- A [backlog search](docs/configuration.md#backlog-search) that looks for
  missing episodes, movies and albums a little at a time.
- Backup and restore, including backups made by the originals.

### What it does not do

- Other download clients, notifications and import lists (Trakt, Plex, RSS).
  If you have one set up, it is kept but does nothing.
- Metadata files for Kodi or Emby.
- The *Import Using Script* setting.
- HTTPS (use a reverse proxy) and OIDC sign-in.
- Languages other than English.
- PostgreSQL.
- Updating itself: pull the new image instead.
- Lidarr's plugins, lyrics and other extra files, and tag writing for
  formats other than FLAC and MP3.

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

Unarr is free and built on the work of the Sonarr, Radarr, Prowlarr and
Lidarr teams. If it is useful to you, please donate to them:

<p>
  <a href="https://sonarr.tv/donate"><img src="docs/support/donate-sonarr.png" alt="Donate to Sonarr" height="40"></a>
  <a href="https://radarr.video/donate"><img src="docs/support/donate-radarr.png" alt="Donate to Radarr" height="40"></a>
  <a href="https://prowlarr.com/donate"><img src="docs/support/donate-prowlarr.png" alt="Donate to Prowlarr" height="40"></a>
  <a href="https://lidarr.audio/donate"><img src="docs/support/donate-lidarr.png" alt="Donate to Lidarr" height="40"></a>
</p>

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
