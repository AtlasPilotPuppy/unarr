# Phase 6: Lidarr

Work order for the fourth personality built (issue #13; the third in the
`Personality` type). Read `docs/DESIGN.md`
first (sections 2, 4 to 9 for the goals, the architecture and the targets,
7 and 21.13 for the user agents, 15 to 18 for what the Radarr milestones
decided, 23 to 27 for Prowlarr's, 19 for what is open), then
`docs/audit/README.md` (what goldens cannot see), then
`docs/phase-4-radarr.md`, the template this document follows: Lidarr is a
media personality, as Radarr was, and retraces the same ground. It differs
from Sonarr and Radarr where the music is: a library three levels deep
(artist, album, release with its tracks), metadata from a server of its
own, a parser for music releases and audio qualities, and an import that
identifies a folder of files against an album release by tags, distance
and fingerprint, a part Unarr has no twin of.

## Goal

`unarrd --personalities sonarr,radarr,prowlarr,lidarr` also replaces Lidarr:
port 8686, `/api/v1`, `lidarr.db` and `config.xml` imported, the official
Lidarr web UI embedded, the same API key. Music is searched, grabbed,
identified, imported, renamed, notified, and tagged when decision 5 takes
B, as the original does, and Prowlarr
(Unarr's or the original) keeps syncing its indexers into it.

## The map

Taken on 7 December 2026 from `main` at `e7d7593` and from Lidarr's source at
`v3.1.6.5079`, the tip of `master`, the stable branch (13 September 2026;
`v3.2.0.5144` and `v3.2.1.5196` are `develop` builds, not on `master`). The
maintainer's NAS runs that release (linuxserver image `3.1.6.5079-ls51`,
database at migration 81): it is the pin. The facts about the installation
below are read from the maintainer's backup of 6 December, which stays out
of the tree and out of the sessions until the anonymiser knows Lidarr's
credentials.

### Lidarr in numbers

| Area | In Lidarr 3.1.6 | Unarr has |
|------|-----------------|-----------|
| API | 235 operations on 161 paths (`src/Lidarr.Api.V1/openapi.json`), against 280 routes for Sonarr and 259 for Radarr (audits 3 and 8) | the shared ones (below) |
| Database | 42 tables, 81 migration files (000 to 081, 048 missing) | the shared tables |
| Code | `NzbDrone.Core` 95 thousand lines of C#, `Lidarr.Api.V1` 10.9; tests 49 | the series family (some 40 thousand lines of Rust with its routes), the movie family (`movies/` 30.3 thousand, `routes/radarr/` 6.8) |
| Model (`Music/`) | artists and artist metadata, albums, album releases, media, tracks; 5.7 thousand lines, of which the services 3.2 (add, refresh of artist, album, release and track, monitoring of new albums, move) | none: `tv/` and `movies/` are the twins |
| Metadata (`MetadataSource/`) | one proxy, 1.1 thousand lines: `api.lidarr.audio/api/v0.4/` (`artist/{mbid}`, `album/{mbid}`, `search`, `search/fingerprint`, `recent/artist`, `recent/album`), or the URL of the `MetadataSource` setting when it is set | the `MetadataProvider` trait, Skyhook and `api.radarr.video` |
| Parser | `Parser.cs` 870 lines (album and artist from release titles, discography, VA), `QualityParser.cs` 690 (codec, bit rate, bit depth), 39 audio qualities | `parser/` (title, quality, language) for video; nothing for music |
| Decision engine | 2.3 thousand lines of specifications on `RemoteAlbum` | the engine and the shared specifications, on episodes and movies |
| Identification (`MediaFiles/TrackImport/Identification`) | 1.9 thousand lines: track grouping, candidate releases from the library or the metadata server, a weighted distance (track length, title, artist, index, recording id; album, artist, year, country, label, media count and format, disambiguation, missing and unmatched tracks), the Hungarian assignment of files to tracks (`Munkres.cs`) | none |
| Fingerprints (`Parser/FingerprintingService.cs`) | 510 lines: `fpcalc` (the install folder, else the `PATH` on Linux; the tarball does not ship it), then `api.acoustid.org/v2/lookup` with Lidarr's AcoustID client key, the recording ids fed to the candidates and the distance | none |
| Tags (`MediaFiles/AudioTag*.cs`) | 1.1 thousand lines on TagLibSharp (a Lidarr fork): read title, artists, album, disc, track, year, MusicBrainz ids, and the audio properties (codec, bit rate, sample rate, bits, channels), which give the quality and the media info; write and scrub, `retag` preview | none |
| Import (`TrackImport/` without identification, `DownloadedTracksImportService`, `DiskScanService`, moves, renames, deletion) | 4 thousand lines: specifications, aggregation, manual import, root folder watching | the series and movie pipelines (`mediafiles/`, `movies/import/`) |
| Naming (`Organizer/`) | 1.3 thousand lines: artist, album, track tokens, multi-disc folders | `naming.rs`, `movies/naming.rs` |
| Download clients | 16 kinds, `musicCategory` (default `lidarr`) | SABnzbd, NZBGet, qBittorrent, Transmission |
| Indexers | Newznab and Torznab (categories 3000, 3010, 3030, 3040), Gazelle, Redacted, Headphones, FileList, IPTorrents, Nyaa, Torrentleech, Torrent RSS | the Newznab and Torznab consumer (`indexers/`) |
| Notifications | 25 kinds; events grab, release import (upgrades included), rename, artist add and delete, album delete, download failure, import failure, track retag, health issue and restored, application update | Discord, webhook, Plex transports |
| Import lists | Lidarr lists and another Lidarr, Last.fm (tag, user), MusicBrainz series, Spotify (saved albums, playlists, followed artists), Headphones, custom | the import list machinery, Simkl |
| Extras | lyrics files, other files, the Kodi, WDTV and Roksbox metadata writers | the extras of the two families |
| Plugins (`Plugins/`, `system/plugins`) | new in Lidarr 3: .NET assemblies installed from GitHub into the data folder | none, and none possible |

### The API, by what Unarr already serves

- **Shared, reusable with Lidarr's shapes checked by goldens**:
  `system/*`, `health`, `command`, `tag` and `tag/detail`, `customfilter`,
  `config/host`, `config/ui`, `config/downloadclient`, `config/indexer`,
  `config/mediamanagement`, `config/naming` (tokens differ), `log`,
  `log/file`, `update`, `localization`, `filesystem`, `diskspace`,
  `remotepathmapping`, `qualitydefinition`, `qualityprofile`,
  `delayprofile`, `releaseprofile`, `customformat`, `autotagging`,
  `language`, `indexerflag`, `downloadclient`, `indexer`, `notification`,
  `importlist` and `metadata` with their `schema`, `test`, `testall`,
  `action` and `bulk`, `blocklist`, `queue` (with album keys), `history`
  (with artist and album keys), `/ping`, `/login`, `/logout`, `/api`,
  `/content`, the SignalR hub, the calendar feed.
- **Lidarr's own**: `artist` (and `lookup`, `editor`), `album` (and
  `lookup`, `monitor`), `albumstudio`, `track`, `trackfile` (and `editor`,
  `bulk`), `wanted/missing` and `wanted/cutoff`, `calendar`,
  `metadataprofile` (and `schema`), `config/metadataprovider`,
  `rootfolder` (Lidarr-shaped: name, default quality and metadata profiles,
  monitoring and tags, migrations 039 and 056),
  `manualimport`, `rename`, `retag`, `release` and `release/push`,
  `search` (artists and albums together), `parse`, `mediacover/artist` and
  `mediacover/album`, `importlistexclusion`, `system/plugins`. Some 60
  operations of the 235.

### The tables

`Config`, `Users`, `Tags`, `ScheduledTasks`, `Commands`, `CustomFilters`,
`UpdateHistory`, `RootFolders`, `RemotePathMappings`, `QualityDefinitions`,
`QualityProfiles`, `CustomFormats`, `DelayProfiles`, `ReleaseProfiles`,
`AutoTagging`, `NamingConfig`, `Indexers`, `IndexerStatus`,
`DownloadClients`, `DownloadClientStatus`, `Notifications`,
`NotificationStatus`, `ImportLists`, `ImportListStatus`,
`ImportListExclusions`, `Metadata`, `Blocklist`, `PendingReleases`,
`History`, `DownloadHistory` have counterparts in Unarr's schema and
importers, with music keys where Sonarr has series and episodes. New:
`Artists`, `ArtistMetadata` (shared by artists and the album credits),
`Albums`, `AlbumReleases` (each with its media as JSON), `Tracks`,
`TrackFiles` (with the tags read at import), `MetadataProfiles`,
`MetadataFiles`, `LyricFiles`, `ExtraFiles` of tracks.

### What has no counterpart

- **Identification at import.** A download or a folder of a scan is split
  into groups of files (`TrackGroupingService`: by folder, album tag,
  disc), each group is matched against candidate releases (those of the
  library whose title, MusicBrainz id or artist fits; when none,
  `GetRemoteCandidates` asks the metadata server by album id, by
  AcoustID recording ids, or by album and artist tags), the files are
  assigned to tracks by the Hungarian algorithm on a per-track distance,
  and the release with the smallest weighted distance wins under a
  threshold. It decides what Sonarr's and Radarr's title parsing decides,
  but from inside the files. The original ships seven identification
  cases as JSON (`NzbDrone.Core.Test/Files/Identification`: files with and
  without tags, MusicBrainz ids, typos, unknown media, same titles), and
  AcoustID answers (`Files/Fingerprinting`): test vectors as they are.
- **Fingerprints.** `AllowFingerprinting` (`Never`, `NewFiles`,
  `AllFiles`; default `NewFiles`) decides whether `fpcalc` runs at import
  and the lookup is made. Two dependencies the other personalities do not
  have: an external binary, and a third-party web service that is not a
  Servarr one, reached with a client key that names Lidarr.
- **Tags.** Read at every import and scan: they carry the identity of the
  file, and the audio properties that give its quality and media info.
  Lidarr reads media info from the tags' audio properties, not from
  ffprobe: the music side does not need ffprobe. Written only when
  `WriteAudioTags` asks (`No`, `NewFiles`, `AllFiles`, `Sync`), with
  `ScrubAudioTags`; the `retag` endpoint previews the differences.
- **The metadata server.** Every add, refresh and lookup goes to
  `api.lidarr.audio/api/v0.4/`, which fronts MusicBrainz. Lidarr itself
  never asks MusicBrainz. Its answer to the server's outages is the
  `MetadataSource` setting (`config/metadataprovider`): any URL serving the
  same API, which community mirrors do. A library imported from
  `lidarr.db` holds all its metadata and works without the server; adding
  and refreshing do not.
- **Music parsing and qualities.** Release titles name an artist and an
  album, not a series and an episode or a movie and a year: discographies,
  various artists, the year in brackets, the format and bit rate (`FLAC`,
  `24bit`, `320`, `V0`) in the title. Audio qualities are 39 (MP3 at 8 to
  320 and VBR, AAC, Ogg Vorbis, WMA, Opus, ALAC, FLAC, FLAC 24bit, APE,
  WavPack, WAV) in groups that differ from video ones.
- **Plugins** (Lidarr 3): .NET assemblies. Unarr cannot load them.

### What the shared layer already gives

From the earlier phases, as they are: authentication and users, allowed
hosts, trusted networks, forwarded headers, the HTTP layer outside the
bodies (section 22), the SignalR hub, `config.xml`, backups and the
restore, log files and their cleansing, health, the command queue,
executor and scheduler, tags, custom filters, the provider CRUD on a schema
catalogue with status and back-off, the Newznab and Torznab consumer
(`t=music` already exists on the served side of 5b; the consumer needs the
music search and its parameters), the four download clients (NZBGet and
qBittorrent are the maintainer's), the Discord, webhook and Plex
transports, `profile.rs`, `customformat.rs`, the decision engine's shared
specifications and prioritisation, the pending releases and the delay
profile, the tracked downloads, the transfer and recycle bin of
`mediafiles/`, the release cache, the contract harness,
`record-golden.py`, the anonymiser's machinery, `mock-servarr.py` and
`unarr-mock` (which already play a Lidarr for Prowlarr's
`LidarrV1Proxy`), the pin and bump tooling, the metadata-servers check.

### Which modules need a music twin

The pattern of phase 4: a `music/` family beside `tv/` and `movies/`, and
`routes/lidarr/` beside `routes/radarr/`.

| Unarr module (series, movies) | Music twin | Lidarr C# |
|-------------------------------|------------|-----------|
| `model.rs`, `store/{series,episodes}.rs`, `movies/{model,store}.rs` | artists, artist metadata, albums, releases, media, tracks, track files; the statistics | 1.6 thousand (model, repositories), `ArtistStats` 0.3 |
| `tv/`, `movies/{library,refresh,metadata}.rs`, `metadata/skyhook.rs` | `api.lidarr.audio` client, add and refresh of artists, albums, releases and tracks, metadata profiles, monitoring of new albums | 3.2 thousand (`Music/Services`), 1.1 (`MetadataSource`), 0.2 (`Profiles/Metadata`) |
| `parser/title.rs`, `movies/parser/` | release title parser for artists and albums | 0.9 |
| `parser/quality.rs`, `quality.rs`, `movies/quality.rs` | audio qualities and their parser | 0.7 parser, 0.8 qualities |
| `decision/{mapping,lookup,specs}.rs`, `movies/decision/` | `RemoteAlbum`, mapping by artist and album, the music specifications | 2.3 |
| `search.rs`, `indexers/request.rs`, `movies/search.rs` | album and artist searches, `t=music`, the music categories | 0.5 |
| `downloads/`, `movies/downloads/` | tracked downloads mapped to albums, queue, failed, pending | 1.3 |
| `mediafiles/`, `movies/import/` | the import pipeline on tracks, with identification in place of the title parsing | 4.5 (`TrackImport`), 1.7 (services) |
| none | identification, fingerprints, tags | 1.9, 0.5, 1.1 |
| `naming.rs`, `movies/naming.rs` | track and album naming, multi-disc | 1.3 |
| `notifications/`, `movies/notifications/` | the music messages and payloads of Discord, webhook and Plex (artist sections) | the three, some 1.5 |
| `commands/`, `movies/commands.rs` | the music commands and their executor arms | |
| `mediafiles/extras.rs`, `movies/import/extras.rs` | lyrics and other files (the metadata writers off on the NAS) | 0.3 lyrics, 0.6 others |
| `importlists/` | none for now (decision 7) | 3.9 |
| `unarr_import::{sonarr,radarr}` | `unarr_import::lidarr` | |

### The maintainer's installation

From the backup: 96 artists (14 monitored), 1,520 albums (1,385
monitored), 14,700 album releases, 251,915 tracks, 4,726 track files (141
GB), 685 history rows (28 March to 26 November 2026), 10 blocklist entries;
3 quality profiles, 2 metadata profiles, no custom formats, 1 root folder, 1
delay profile, no release profiles, no tags. Database 284 MB.

- **Fingerprinting and tags at the defaults** (no `Config` row):
  fingerprinting for new files, so `fpcalc` and AcoustID are in use at
  every import from a download; tags not written, not scrubbed.
- **No import lists.**
- **Download clients**: NZBGet, qBittorrent, and Mularr, a second
  qBittorrent.
- **Notifications**: Discord (on grab and import), Plex Media Server (on
  import).
- **Indexers**: 16, synced from Prowlarr: Newznab ×9, Torznab ×7.
- **Metadata writers**: Kodi, WDTV, Roksbox, present and off.
- **What talks to Lidarr** (confirmed by the maintainer on 7 December,
  then read from the homelab repository): Prowlarr (full sync), Unpackerr
  and its import hook script, the script `check-downloads`, and
  `assess-logs`, which reads the log file. `check-seeders` and
  `check-coverage` make no request to Lidarr, and Recyclarr does not talk
  to it (it supports Sonarr and Radarr only). Cleanuparr talks to it
  (confirmed by the maintainer on 8 December; its requests recorded
  against the original in 6d). Decision 10 has the requests.

Not yet read from the backup, for 6a: the `MetadataSource` setting (empty
means the official server), the naming and media management settings, and
whether the data folder holds plugins (a backup does not carry the
`plugins` folder).

The scale matters: 251,915 tracks is the largest table any personality has
met, so neither the importer nor the API holds the tracks in memory whole.

## Corrections to issue #13

- **MusicBrainz is never asked directly by Lidarr.** The server is
  `api.lidarr.audio/api/v0.4`, or the URL of the `MetadataSource` setting:
  that setting is the original's own answer to outages (decision 4).
- **Fingerprinting is two dependencies, not one**: `fpcalc` and the AcoustID
  web service, with a client key (decision 2).
- **Music needs no ffprobe.** Media info and quality come from the tags'
  audio properties.
- **Lidarr 3 has plugins**, not in the issue's list (decision 9).
- **Recyclarr** does not talk to Lidarr: it supports Sonarr and Radarr
  only.
- **Sizing**: the phase comes out near Radarr's, a little above it, and
  below Prowlarr's (whose natives decision 1 brought in). Not the largest.
  The two subsystems with no twin, identification and tags, are some 3.5
  thousand lines of C#; the rest retraces the Radarr ground.
- **Milestones**: the four guessed hold, with tag writing moved to the last
  one and the identification vectors in the third.

## Where the earlier phases left things

From `main` at `e7d7593` (7 December 2026): 202 thousand lines of Rust (core
144, API 44, mocks 8, importer 3, daemon 3), Sonarr, Radarr and Prowlarr
complete; Sonarr and Radarr run on the maintainer's NAS; Prowlarr's homelab
run is prepared, not run.

**Already parameterised by personality**: ports, API prefix, names, files,
data directory, backups, pins (`unarr-core/src/pin.rs`), importer and
defaults (`unarrd` `open_database`), migration sets (`db.rs`), router and
feed, schemas, strings, embedded UI, `PUT` resources, HTTP clients and user
agents, runtime, scheduler and log dispatcher per personality.
`Personality::Lidarr` exists (port 8686, `/api/v1`, `lidarr.db`,
`unarr-lidarr.db`); the doc comment still says "Lidarr v2".

**What `--personalities lidarr` does today**: it starts, opens
`unarr-lidarr.db` with Sonarr's migrations, warns that the import is not
implemented, gets no defaults, and serves Sonarr's router, schemas and feed
under Lidarr's name and port, with no UI. A Sonarr clone with another
label, as `radarr` was before 4a; nothing of it is kept. Some forty
`match` arms send `Lidarr` to Sonarr's tables (`db.rs`, `schemas.rs`,
`routes/mod.rs`, `ui.rs`, `http.rs`, `state.rs`, `backup.rs`, `catalog.rs`,
`downloadclients/mod.rs`, `mediainfo.rs`, `indexers/caps.rs`, `pin.rs`,
`unarrd`): each gets its own arm.

**Hard-wired, to be made a choice for Lidarr**: the tooling
(`scripts/<app>-fixture.sh`, `arr-anonymize.py --app`, `record-golden.py`,
`route-audit.py`, `http-audit.py`, `compare-originals.py`,
`upstream-triage.py`, `pin-bump.py`, `metadata-check.py`,
`metadata-fixtures.py`, `scale-fixture.py` (`--app` knows `sonarr` and
`radarr` only), `confine-to-mock.py` (Prowlarr only today)), the Makefile,
CI's UI cache, the image's health check; the mocks' indexers (`t=music`
with artist and album), download clients (`musicCategory`), and an
AcoustID host: the lookup is a gzip-compressed `POST` form
(`FingerprintingService.GenerateRequest`), which neither `mock-servarr.py`
nor `unarr-mock` can route by path and query today, so both gain a handler
that decompresses the body and answers by fingerprint.

**Hosts the original reaches** besides the indexers and clients:
`api.lidarr.audio`, `api.acoustid.org`, `lidarr.servarr.com/v1/` (update
check, notifications, time; not yet under `tests/fixtures/metadata/`, as
`radarr.servarr.com` is), the image hosts the metadata answers name, and
Sentry. Every recording, compare and audit run confines the original to
the mock (`confine-to-mock.py`), so that a copy of the fixture with its 16
indexers and 3 clients reaches no real host.

## How the fourth personality is added

Decided in phase 4 and kept: parallel modules, shared generics, extraction
only on second use, the earlier goldens as the safety net (no Sonarr,
Radarr or Prowlarr golden re-recorded by this phase), migrations, router,
schemas, UI and strings per personality. Added for Lidarr:

- **A `music/` family** in `unarr-core` (model, store, metadata, parser,
  qualities, decision, search, downloads, import, identification, tags,
  naming, notifications, commands) and `routes/lidarr/` in `unarr-api`, as
  `movies/` and `routes/radarr/` were.
- **Identification and tags are new modules with no twin**, ported class
  for class (`TrackGroupingService`, `CandidateService`,
  `DistanceCalculator`, `Distance`, `Munkres`, `IdentificationService`,
  `AudioTag`, `FingerprintingService`), the original's JSON cases as their
  tests from the first commit.
- **Three levels, not one.** Album releases and tracks are rows by the
  hundred thousand: stores page and stream, the resources are built per
  request, nothing of the track table is cached whole (section 9's targets
  hold with four personalities).
- **The shared pipelines move only when shared**: what the music import
  needs of `mediafiles/` (transfer, recycle bin, permissions, deletion) is
  moved to a neutral place in its own commit, the earlier replays green
  before and after.
- **Metadata behind the trait**: `api.lidarr.audio` as the third
  implementation of `MetadataProvider`, under section 7's user agent rule
  as it stands (the original's, on hold).

## Scope, in four milestones

Each milestone lands on `main` on its own, with its status table appended
here. If one grows, it is cut as 4c was.

### 6a. Lidarr, read-only

1. **The personality** (first, in its own commit): Lidarr's own arm in
   each `match`; `docs/DESIGN.md` section 4's diagram and table; the doc
   comment's version.
2. **Oracle and fixture.** `upstream/lidarr.pin` (3.1.6.5079, migration
   81, the tarball's SHA-256); `scripts/lidarr-fixture.sh` beside the other
   three: the tarball pinned, started without Docker, tasks frozen, the
   metadata server and AcoustID out of reach; `make ui-lidarr`, `make
   golden-lidarr`, `make lidarr`; `make ui` fetches four UIs. The
   anonymiser for `lidarr.db` (decision 11) and the fixture. The backup is
   284 MB, above GitHub's 100 MB limit and far above the earlier fixtures
   (7 to 9 MB): the tree gets a trimmed copy (a few artists with all their
   albums, releases, tracks and files, the settings and providers whole);
   the whole anonymised backup lives only under `.cache`, for the scale
   runs. `scale-fixture.py --app lidarr` grows the trimmed copy for `make
   scale-fixture` and `make compare-originals LIBRARY=scaled`. Read from
   the backup for the later milestones: which formats the 4,726 track files
   have (decision 3), the `MetadataSource` setting (decision 4).
   `lidarr.servarr.com` recorded under `tests/fixtures/metadata/`, the cover
   image hosts given stand-ins as `image.tmdb.org` had, and
   `confine-to-mock.py --app lidarr`.
3. **Per-personality plumbing**: migrations, router, schemas, strings, UI
   embed, `PUT` resources, HTTP clients, importer and defaults, the test
   harness, CI, the image.
4. **Importer** (`unarr_import::lidarr`): `lidarr.db` at migration 81
   (state the accepted range), every table of the map, `config.xml`;
   streamed, with the time and peak memory of the fixture's import
   measured. Every table it skips is logged.
5. **Read endpoints** under `/api/v1`: `artist`, `album`, `albumstudio`,
   `track`, `trackfile`, `wanted/*`, `calendar` and the feed, `history`,
   `queue` (empty without a client), `blocklist`, `metadataprofile`,
   `importlistexclusion`,
   `qualityprofile`, `qualitydefinition`, every `config/*`, the providers
   with their schemas, `tag`, `customfilter`, `rootfolder`,
   `system/*` (`system/plugins` empty), `health`, `log`, `update`,
   `localization`, `mediacover` from the data folder's `MediaCover`.
   Authentication, allowed hosts, SignalR and the embedded Lidarr UI as for
   the others.

Exit: the Lidarr UI browses artists, albums, tracks, calendar, activity,
wanted, every settings page and the system pages on 8686, with the three
other personalities in the same process; the read goldens replay; four
personalities' idle memory is measured.

### 6b. Acquisition

1. **Music release parser** (`Parser.cs`) and **audio qualities**
   (`QualityParser.cs`, the 39 qualities and their groups), with the
   original's `ParserTests` (`MusicParserFixture`, `QualityParserFixture`,
   the others) as vectors.
2. **Search**: album and artist searches (`AlbumSearch`, `ArtistSearch`,
   `MissingAlbumSearch`, `CutoffUnmetAlbumSearch`), `t=music` with
   `artist` and `album`, the text fallback, the music categories, RSS sync.
   `parse`, on the parser.
3. **Decisions**: `RemoteAlbum`, mapping by artist and album, the music
   specifications beside the shared ones, prioritisation.
4. **Grab and queue**: NZBGet and qBittorrent with `musicCategory`; tracked
   downloads mapped to albums; queue, history, blocklist, pending, failed
   downloads, `release` and `release/push`.
5. **Indexer writes** for Newznab and Torznab; the Prowlarr sync into
   Lidarr recorded from the original Prowlarr into the original Lidarr
   (phase 5's decision 5, B, deferred until this fixture), replayed
   against Unarr's Lidarr. The real Lidarr's searches into the real
   Prowlarr recorded too: they are added to Prowlarr's goldens beside
   the `t=music` requests 5b wrote by hand, which are removed once the
   recorded ones pass (the one exception to "no Prowlarr golden
   re-recorded", since those were never recorded).

Exit: an `RssSync` and an `AlbumSearch` each end in a grab with the queue,
history and commands equal to the oracle; the parser and decision vectors
pass; Prowlarr's Lidarr sync replays.

### 6c. Import, identification, rename, notify

1. **Tags read**, the fields and audio properties `AudioTag` reads,
   quality and media info from them (decision 3), for the formats the
   maintainer's 4,726 track files have (read in 6a) and MP3 and FLAC in any
   case. The other extensions of `MediaFileExtensions` (Ogg, Opus, M4A and
   ALAC, APE, WavPack, WMA, WAV, AIFF, MP2) follow in a later step, each
   with its reader sized when it is planned; a file of a format not read
   yet is imported as the original imports a file whose tags it cannot
   read.
2. **Fingerprints** as `AllowFingerprinting` says: `fpcalc` (decision 2)
   and the AcoustID lookup, mocked in tests. Health as the original's
   `FpcalcCheck`: "fpcalc could not be found. Audio fingerprinting
   disabled." when it is missing, and "You have an old version of fpcalc.
   Please upgrade to 1.4.3 or newer." below 1.4.3, the floor; under
   decision 2 A the NAS meets the first unless `fpcalc` is provided.
3. **The metadata server, read**: the `api.lidarr.audio` client for what
   identification asks (`album/{id}`, `search`, `search/fingerprint`, as
   `GetRemoteCandidates` does), with recorded answers. Add, refresh,
   profiles and monitoring stay in 6d.
4. **Identification**: grouping, candidates (library, then the metadata
   server), distance, assignment, the threshold, the original's seven JSON
   cases and its unit tests as vectors.
5. **The import pipeline**: completed download handling, the
   specifications and aggregation, manual import (`manualimport` and its
   decisions), disk scan and root folder watching, upgrades, moves,
   deletion and recycle bin, lyrics and other extras.
6. **Rename**: `FileNameBuilder` for tracks and albums, multi-disc folders,
   `rename`, `config/naming` examples.
7. **Notifications**: Discord on grab and import, Plex on import (the
   music sections, by artist path), the webhook for the tests, in Lidarr's
   words and payloads.
8. **The `retag` preview**, read-only: what the original would write.

Exit: a mock client's completed download of the test clips ends as named
track files, identified to the right release with and without tags, with
history, hub messages and the Discord, webhook and Plex notifications equal
to the oracle; the identification vectors pass.

### 6d. Library, settings, tag writing, homelab

1. **Metadata**: `api.lidarr.audio` (decision 4) on 6c's client, lookup,
   add of artists and albums, refresh of artist, album, release and track, the
   metadata profiles, monitoring of new albums, `MediaCover`.
2. **Artist and album management**: edit, monitor, move, delete, the
   editors, `albumstudio`.
3. **The remaining writes**: every settings page, profiles of the three
   kinds, custom formats, tags, root folders, providers, with the original's
   validation; providers of a class the original no longer has removed at
   start.
4. **Tag writing** (decision 5), last and on the clips only, until each
   format is verified against the original.
5. **Backups, log files, housekeeping** for Lidarr.
6. **The audit** of `docs/audit/` on Lidarr; `make http-audit` against the
   original. High and medium findings closed.
7. **Measurements**: four personalities idle and at work, Lidarr's table in
   `docs/originals-comparison.md`.
8. **The clients of the homelab** (decision 10): their exchanges replayed.
   With them, what 6b left (its status below):
   - the Prowlarr sync into Lidarr recorded from the original Prowlarr
     into the original Lidarr, replayed against Unarr's Lidarr (6b's third
     exit criterion);
   - the real Lidarr's searches recorded into the real Prowlarr, replacing
     the `t=music` requests 5b wrote by hand (the one exception to "no
     Prowlarr golden re-recorded");
   - `parse` and `history/failed` (Mark as failed), recorded and replayed;
   - the hub of `golden-acquisition`, compared as Radarr's is.
9. **The homelab run**: Unarr replaces Lidarr beside the other
   personalities; `docs/homelab-compose.md` gains the `lidarr` alias and its
   checklist.

Exit: the UI adds an artist and saves every settings page; the audit's high
and medium findings are closed; the homelab's clients work unchanged;
Prowlarr's Lidarr sync replays, and the recorded Lidarr searches replace
5b's hand-written ones in Prowlarr's goldens; `parse`, `history/failed`
and the acquisition's hub replay as the original's; on the
homelab Unarr replaces Lidarr, and an album is searched, grabbed, identified,
imported and renamed with history, hub messages and notifications as the
original's.

## Decisions

Each with its options, the recommendation and the option taken. Those
settled by the facts of the maintainer's installation say so; the others
were settled by the maintainer on 8 December 2026.

- **The pin**: 3.1.6.5079, the latest stable and what the NAS runs.
- **The branch flavor** `lidarr`, already in `CLAUDE.md`. Branches:
  `lidarr/phase-6a-readonly`, `lidarr/phase-6b-acquisition`,
  `lidarr/phase-6c-import-identification`, `lidarr/phase-6d-library`.

### 1. How far identification goes

- **A. Tags and distance only.** Cost: untagged or badly tagged downloads
  fail where the original matches them; `AllowFingerprinting` would be a
  setting with no effect.
- **B. Tags, distance and fingerprints, as `AllowFingerprinting` says**
  (`Never`, `NewFiles`, `AllFiles`).

**Settled: B.** The maintainer's Lidarr fingerprints every new download (the
default), so A would import less than the original on the NAS.

### 2. `fpcalc`

- **A. External, as ffprobe** (section 13): `--fpcalc`/`UNARR_FPCALC`, else
  the `PATH`, as the original on Linux; the image does not bundle it;
  without it, fingerprinting is skipped as the original skips it.
- **B. Bundled**: chromaprint's static `fpcalc` in the image. Cost: some
  megabytes against the 20 MB image target, a binary to follow upstream.
- **C. Native**: a port of chromaprint and the audio decoders. Cost: the
  decoders for every format of decision 3, and fingerprints that must equal `fpcalc`'s
  bit for bit.

**Settled: A** by the maintainer, by the ffprobe precedent: `fpcalc` is
external and mounted into the container as ffprobe is. Checked on the NAS:
the linuxserver Lidarr image ships `/usr/bin/fpcalc` 1.6.0, built with
FFmpeg, so the maintainer's Lidarr fingerprints today. Unarr's image is
distroless with no C library, so that binary cannot be reused: the NAS
gets a static one, chromaprint's own release asset
`chromaprint-fpcalc-1.6.0-linux-x86_64.tar.gz` (github.com/acoustid/chromaprint,
tag `v1.6.0`, the version the NAS runs today), pinned by SHA-256. That it
is statically linked is checked when it is pinned. 1.6.0 meets the 1.4.3
floor of `FpcalcCheck`. The oracle and the tests use the same pinned
binary, as the replay uses the original's ffprobe.

### 3. Reading tags

- **A. A native Rust reader** (a crate under a licence `deny.toml`
  allows, or Unarr's own), the fields and audio properties mapped to what
  TagLibSharp gives, checked against the original on every format of the
  clips. The crates known to the map read no ASF, so WMA would need a
  reader of Unarr's own; which formats come first is 6c's point 1.
- **B. TagLib through C bindings.** Cost: a C++ dependency in the static
  musl build.

**Settled: A.** The build stays static; what matters is that the codec
description, bit rate and bit depth that feed `QualityParser` equal the
original's, which the clips' goldens check.

### 4. The metadata server and its outages

- **A. As the original**: `api.lidarr.audio/api/v0.4`, or the
  `MetadataSource` URL when set; an outage fails adds and refreshes with the
  original's errors and health, and leaves the library as it is.
- **B. A and a cache** of the server's answers on disk, served when it is
  down. Cost: a behaviour no original has, and stale data shown as fresh.
- **C. A and MusicBrainz directly** as a fallback (one request a second, a
  named user agent). Cost: a port of the server's mapping from MusicBrainz
  to its resources, which is not public code in this tree; the maintainer's
  14,700 releases would take hours to refresh.

Recommended: **A**. The imported library holds all its metadata and runs
without the server; the original already lets the user point at a mirror;
tests and the oracle use recorded answers under
`tests/fixtures/metadata/api.lidarr.audio/`, and the daily
`metadata-servers` check covers the new host.

**Taken: A**, as the original, as recommended. Whether the NAS's Lidarr has
`MetadataSource` set is read from the backup in 6a. Not checked: whether
`api.lidarr.audio` refuses data-centre networks; if it does, the
recordings and the daily check are made from the NAS.

### 5. Tag writing

It changes the user's files, the one place where a bug is not undone by a
rescan.

- **A. Not written**: the settings are stored and shown, the `retag`
  preview answers, nothing is written; a health message when a setting asks
  for writing.
- **B. Written in 6d**, last, format by format: each one enabled only after
  the clips written by Unarr read back equal to the clips written by the
  original, the embedded cover's bytes included (the stand-in cover of the
  recordings), only the padding set aside, with the `retag` preview as the
  dry run.

`WriteAudioTags` is `No` on the NAS and nothing is scrubbed, so nothing
is written there either way. Recommended: **B**, as #13 says, since the
setting is the original's.

**Taken: B**, in 6d, format by format, as recommended. The sizing already
counts it.

How a file is rewritten, settled in 6d: TagLib# writes the new tags into
the file itself, moving the audio within it when their size changes.
Unarr does the same when the tags keep their size (the usual case: the
padding absorbs the change); when they do not, it writes the file anew
beside the old one, the audio streamed from it, and renames it over it,
with the old file's mode and, where it may, its owner. A file that had
other hard links stops sharing them then, and a crash leaves the old
file whole rather than a file half moved. Taken as the lesser risk for
the user's files.

### 6. AcoustID's client key

`FingerprintingService` sends Lidarr's own key, which names Lidarr to
AcoustID.

- **A. Lidarr's key**, as the original sends it, as section 21.13 goes by
  the originals' names towards other services.
- **B. Unarr's own key**, registered with AcoustID for the project (free
  for non-commercial applications); the lookup and its answers are the
  same.
- **C. A setting**, the user's key, B as its default.

Recommended: **B**. A key is an application's registration, not a user
agent: using Lidarr's is a claim to be Lidarr that section 7's rule does
not cover.

**Taken: A for now**, against the recommendation: Lidarr's key, as the
original sends it. The question is tied to the user agents towards the
Servarr services, which are on hold (`docs/DESIGN.md` section 7), and is
settled with them. Follow-up outside phase 6: documentation on creating
MusicBrainz and AcoustID accounts for Unarr; nothing more is decided
here.

### 7. Import lists

**Settled: none implemented.** The maintainer has none: the endpoints, the
schemas and the exclusions are served, imported settings kept, the sync
task does nothing, as other unused kinds.

### 8. Indexers, download clients, notifications

**Settled by the installation**: Newznab and Torznab (all sixteen, from
Prowlarr); NZBGet and qBittorrent (two of them); Discord, Plex and the
webhook for the tests. Lidarr's native indexers (Gazelle, Redacted,
Headphones and the rest) are not ported: Unarr's Prowlarr serves every
native indexer of Prowlarr over Newznab and Torznab. The other kinds and the
three metadata writers keep their settings, as in the earlier phases.

### 9. Plugins

**Settled: not implemented, for now.** The maintainer confirmed that the
NAS's Lidarr has no plugin. `system/plugins` answers an empty list, an
install is refused with a message. In 6a the README says so, in a "What it
does not do" section (created then: the README has none today), for when
the Lidarr personality becomes available.

### 10. The clients of this personality

- **Prowlarr**: Unarr's own syncs into Unarr's Lidarr over HTTP (phase 5's
  decision 2); the real Prowlarr syncing into the real Lidarr is recorded
  in 6b.
- **The homelab's clients**: **settled**, their requests are read from the
  homelab repository and replayed in 6d. Endpoints and parameters only:
  nothing else of that repository enters this tree (no addresses, host
  names, keys or paths). All requests carry the `X-Api-Key` header, with
  JSON bodies.

| Client | Requests to Lidarr | Milestone |
|--------|--------------------|-----------|
| Unpackerr | `GET /api/v1/queue`, paged, polled for completed downloads. Its own requests are not in the repository: recorded against the original | 6b (queue), 6d (recording) |
| Unpackerr's import hook script (on the extracted event) | `GET /api/v1/queue?includeUnknownArtistItems=true&pageSize=2000`; `DELETE /api/v1/queue/{id}?removeFromClient=true&blocklist=false&skipRedownload=true`; `GET /api/v1/manualimport?folder=…&filterExistingFiles=false&replaceExistingFiles=false`, with `artistId` when known and no `downloadId` (Lidarr ignores `albumId` there, so the script filters by album itself); `POST /api/v1/command` with `name: ManualImport`, `importMode: move` and `files` carrying `albumId` and `downloadId` when known; `GET /api/v1/command/{id}`, polled until it completes | 6b (queue), 6c (manual import, the command) |
| `check-downloads` | `GET /api/v1/history/since?date=…&eventType=1` (grabbed) and `eventType=4` (download failed); reads `albumId`, `sourceTitle`, `data.indexer`, `downloadId`, `date` | 6a (read), 6b (the events written) |
| `assess-logs` | no request: reads Lidarr's log file `lidarr.txt`, so its name and line format are kept as the original writes them | 6a (log files) |
| `check-seeders`, `check-coverage` | none: they read Prowlarr only | |
| Recyclarr | none: it supports Sonarr and Radarr only | |
| Cleanuparr | confirmed by the maintainer on 8 December; its requests are not in the repository and are recorded against the original | 6d |

### 11. Credentials and the maintainer's data in `lidarr.db`

As phase 5's decision 3: an allowlist with the refusal kept. Where they
hide: `Indexers`, `DownloadClients`, `Notifications` (the Discord webhook,
the Plex token), `ImportLists`, `Metadata` settings; `Users`; `config.xml`;
`History.Data` (download URLs with keys); the root folder and file paths.
The artists, albums and tracks are public MusicBrainz data and kept, so
that identification and the metadata recordings stay true to them; the
file paths are rewritten under the fixture's root. **Settled**, as phase 5;
the fixture enters the tree only once the anonymiser refuses nothing.

### 12. The oracle

**Settled**, as #13 says: the real Lidarr 3.1.6.5079 from its tarball, on
mock indexers and mock clients, the metadata server answered by recordings
(`tests/fixtures/metadata/api.lidarr.audio/`) and `lidarr.servarr.com`
likewise, through the mock as the original's proxy, as Prowlarr's trackers
were. AcoustID cannot be recorded for the clips (it knows no generated
tone): its answers are hand-made in AcoustID's shape, each clip's
fingerprint mapped to the recording ids of its release, served by the
mock's gzip `POST` handler; the `client=` field is ignored when the
requests are compared (decision 6). Small audio clips made for the tests:
generated tones, a few seconds per track, in the formats of 6c point 1,
tagged with the MusicBrainz ids of recorded releases and untagged, as the
video clips of phase 3a; each format's encoder named and pinned in the
script that makes them (ffmpeg for most; Monkey's Audio's own encoder for
APE, which ffmpeg cannot write). The original's own clips (`nin.*`) are
under a non-commercial licence and do not enter the tree.

## Asked of the maintainer

Answered on 7 December 2026: the version, the backup, fingerprinting and
tag writing, the import lists, download clients, notifications, indexers
and metadata writers, what talks to Lidarr (the map above). Answered on 8
December 2026: decisions 2, 4, 5, 6, 9 and 10 (above), and Cleanuparr
among Lidarr's clients. Nothing is left open with the maintainer.

## Out of scope

Bazarr; streaming or playing music; import lists; download clients outside
Unarr's four; notification kinds beyond Discord, Plex and the webhook;
Lidarr's native indexers; the metadata writers (Kodi, WDTV, Roksbox);
plugins (for now); MusicBrainz asked directly (decision 4); HTTPS
serving; the switch of the user agents to Unarr's own (section 7, on hold);
anything the maintainer's Lidarr does not use.

## Sizing

Earlier phases: phase 2, 32 thousand lines; phase 4 (Radarr), about 40
thousand; phase 5 (Prowlarr), some 50 thousand, of which 19 thousand for the
native indexers. Lidarr retraces Radarr's ground with a library one level
deeper, and adds identification and tags, which have no twin.

| Milestone | Lines of Rust | Goldens |
|-----------|---------------|---------|
| 6a read-only, plumbing, importer | 7 to 9 thousand | about 200 |
| 6b parser, qualities, search, decisions, grab, queue | 8 to 10 thousand | about 250, and the parser and decision vectors |
| 6c tags (the NAS's formats, MP3, FLAC), fingerprints, metadata read, identification, import, rename, notifications | 12 to 15 thousand | about 300, and the seven identification cases |
| 6d metadata writes and refresh, management, writes, tag writing, audit, homelab | 8 to 11 thousand | about 250 |
| **Phase 6** | **35 to 45 thousand** | **about 1,000** |

The least certain line is 6c: identification is small in C# (1.9 thousand
lines) but its vectors carry the whole metadata of their releases, and the
tag reader is as large as the formats it covers: 6c reads only the NAS's
formats with MP3 and FLAC, and each other format is sized when it is
planned (WMA needs a reader of its own). If 6c's first half (tags,
fingerprints, metadata read, identification) is the size of 6b alone, it is
cut there, as 4c was.

## Verification strategy

As every phase: record from the original before writing a shape; port the
original's tests as data; mocks, never the maintainer's credentials; no
Docker in the cloud session. Added for Lidarr:

- **Recorded metadata**: the answers of `api.lidarr.audio` for the
  fixture's artists and albums that the goldens touch, recorded once from
  the NAS or a session that may reach it, and checked daily by
  `metadata-servers`; never contacted by tests.
- **AcoustID mocked**: the lookups answered by hand-made answers keyed by
  fingerprint (decision 12) and the original's `AcoustidResponses.json`;
  `api.acoustid.org` never contacted by tests.
- **Clips made for the tests** (decision 12), with their fingerprints
  computed by the pinned `fpcalc` and the hand-made lookups keyed by them.
- **Confined to the mock**: every run of the original (recording, compare,
  audit) through `confine-to-mock.py`, the fixture's real indexer and
  client hosts never reached.
- **Identification as data**: the original's seven JSON cases and its unit
  tests (`IdentificationServiceFixture`, `CandidateServiceFixture`,
  `TrackGroupingServiceFixture`, `TrackMappingFixture`, the three distance
  fixtures, `MunkresFixture`) pass as Unarr's tests.
- **Tags compared field by field** on every clip, read by Unarr and by the
  original (`trackfile` after a scan), and, under decision 5 B, written by
  each and read back.
- **Scale**: the whole anonymised backup under `.cache` (251,915 tracks)
  and the scaled fixture in the importer, the endpoints and
  `compare-originals`, with time and memory.
- **The audit method per milestone** for what it adds.
- **Credentials and the maintainer's data never in the tree**: checked
  before every merge.

## Conventions

`make ui && make check` green before every push (four UIs from 6a); `unarr`
in identifiers and Unarr in prose; commits with an imperative subject and a
body that says why; one branch per milestone (`lidarr/...`, above);
`docs/DESIGN.md` kept current, a decisions section per milestone, the open
questions last; the status table appended here;
`docs/originals-comparison.md` with Lidarr's table from 6a.

## Status of 6a, December 2026

Branch `lidarr/phase-6a-read-only`. Recorded and replayed on the
maintainer's Lidarr 3.1.6.5079 installation (migration 81), anonymised by
`scripts/arr-anonymize.py --app lidarr` and trimmed with
`--keep-artists`. The trimmed copy is in the tree: 9 artists, 36 albums,
3,199 tracks, 311 files and 120 history rows. The whole anonymised copy
stays under `.cache`: 96 artists, 1,520 albums, 251,915 tracks and 4,726
files.

| Exit criterion | Status |
|----------------|--------|
| `make ui && make check` green | Yes. It fetches four UIs. The Sonarr, Radarr and Prowlarr replays are unchanged: none of their goldens was re-recorded. |
| The Lidarr UI browses artists, albums, tracks, calendar, activity, wanted, every settings page and the system pages on 8686, with the three other personalities in one process | Yes. `make ui-smoke` (Playwright, headless Chromium) ran against the release binary with the four personalities in one process, on their fixtures. It opened 31 Lidarr pages, 30 of Sonarr's, 31 of Radarr's and 19 of Prowlarr's: no console error, no failed request, no page left loading. The smoke test listens on free ports. 8686 is the personality's default (`Personality::Lidarr`), used by the measurements above. |
| The read goldens replay | 123 of 124 (`tests/contract_lidarr.rs`). They were recorded from the original through the mock. `command` is pending until 6b, which brings the command runtime. `health` is not recorded yet: its checks come with that runtime. |
| Four personalities' idle memory is measured | Yes. The four in one process take 74 MiB, against 68 for the other three and 30 for Lidarr alone. The original Lidarr takes 274 MiB on the same fixture (`docs/originals-comparison.md`, section "Lidarr by hand (milestone 6a, read-only)"). |

What 6a delivered against its five points:

1. **The personality.** Lidarr has its own arm in each `match`, in its
   own commit. DESIGN.md section 4 covers it.
2. **Oracle and fixture.**
   - `upstream/lidarr.pin` and `scripts/lidarr-fixture.sh`, whose `shell`
     goes through the mock too.
   - `make ui-lidarr`, `make golden-lidarr` and `make lidarr`.
   - `confine-to-mock.py --app lidarr`.
   - The Lidarr hosts are refused by the mock. The answers of
     `lidarr.servarr.com` under `tests/fixtures/metadata/` are hand-made:
     no session of 6a may reach the host.
   - The anonymiser by allowlist, its refusal kept, with its tests and a
     made-up library to test it on.
   - `scale-fixture.py` grows the Lidarr fixture.
   - Read from the backup, for later milestones:
     - The track files are mp3 (2,695), flac (1,904), wma (91), wv (19)
       and m4a (17). WMA needs a reader in 6c (decision 3).
     - The `Config` table has no `MetadataSource` row, so the official
       server is used (decision 4).
     - The backup has no plugins.
3. **Plumbing.**
   - The migration set and the router.
   - The recorded schemas and strings, and the embedded UI.
   - The `PUT` resources, and RFC 9110 problem documents.
   - The importer and the defaults of a blank start, recorded from the
     original.
   - The replay, CI caching the fourth tarball, and the image exposing
     8686.
4. **Importer** (`unarr_import::lidarr`):
   - It accepts migration 81 only. Older is refused; newer is imported
     with a warning.
   - It copies each music table with one `INSERT … SELECT` from the
     attached original, read-only.
   - A legacy table it does not find is logged.
   - The fixture imports in about 15 ms. The whole backup imports in 2.3
     to 2.7 s, with a 30 MiB peak.
5. **Read endpoints.** All of the list. These deviations are deliberate:
   - No command runtime: `command` and `health` answer empty, and nothing
     runs in the background.
   - An unknown sort key falls back to the list's default, where the
     original answers a 500.
   - A track file's `audioTags` are the defaults of a file that cannot be
     read. The tag readers are 6c's.

DESIGN.md section 28 records the decisions. One change is shared with the
other personalities: a provider setting the database lacks keeps the
schema's value in `schemas.rs` (`render_fields`). Their replays are
unchanged.

Left to the later milestones:

- the command runtime and `health` (6b);
- the metadata server, AcoustID and the tag readers (6c);
- a `compare-originals` that runs Lidarr, with the scaled library.

The user-agent topic is on hold. The fourth pin follows the rule of
DESIGN.md section 7 as it stands, and nothing about it was decided.

## Status of 6b, December 2026

Branch `lidarr/phase-6b-acquisition`. Stopped at a coherent point at
about 8,500 lines of code, the top of the estimate: points 1 to 4 are
done, point 5 in part (below).

| Exit criterion | Status |
|----------------|--------|
| An `RssSync` and an `AlbumSearch` each end in a grab with the queue, history and commands equal to the oracle | Yes. `golden-acquisition` (52 answers, `make golden-lidarr-acquisition`) records the real Lidarr's interactive searches, grabs, push, queue, removal to the blocklist, then `RssSync` (7 reports, 3 grabbed), `AlbumSearch` (1 grabbed) and `ArtistSearch` (none). `tests/contract_lidarr.rs` replays all 52 with the command runtime against the Rust mock. Not compared: the clocks, and the download ids the clients make up (and the queue ids hashed from them). The hub is not compared yet. |
| The parser and decision vectors pass | Yes. The parser's (`music_parser_vectors.rs`), four methods skipped (three `[Ignore]` in the original, one random); the seven decision fixtures driven by test cases, 60 cases (`music::decision::specs`). |
| Prowlarr's Lidarr sync replays | No. Not recorded: moved to 6d, point 8, and its exit criteria. |

What 6b delivered against its five points:

1. **Parser and qualities**: `music::parser` (titles, artist and album
   names, release groups, the search-criteria variant) and
   `music::parser::quality` (the 38 qualities, codec, bitrate, extension).
2. **Search**: `AlbumSearch`, `ArtistSearch`, `MissingAlbumSearch`,
   `CutoffUnmetAlbumSearch` and `RssSync` as commands; `t=music` with
   `artist` and `album`, then the text tier; the music categories; the
   albums' last search time.
3. **Decisions**: `RemoteAlbum`, mapping by artist and album (the year
   matcher, the fuzzy matches), the 32 specifications in the original's
   order, prioritisation, the dedupe of a search.
4. **Grab and queue**: NZBGet and qBittorrent with `musicCategory`;
   tracked downloads mapped to albums by title or by the grab's history;
   `queue` (list, status, details, removal, bulk), history and download
   history, the blocklist and its deletes, pending releases, failed
   downloads with their redownload, `release` and `release/push`. The
   command runtime and `health` run for Lidarr.
5. **Indexer writes**: create, update, delete, test, bulk and actions for
   Newznab and Torznab, and the download clients', on the shared handlers.
   `golden-acquisition` replays the creations, a duplicate refused, the
   tests (a wrong key among them) and the clients' bulk edit.

Measured by hand (`docs/originals-comparison.md`, "Lidarr at work"):
302 MiB idle for the original against 41, 6.06 s of CPU over the commands
and reads against 0.17.

Moved to 6d, point 8: the Prowlarr sync into Lidarr, the real Lidarr's
searches into the real Prowlarr, `parse` and `history/failed`, and the hub
of the acquisition list.

Not done otherwise:

- Lidarr's custom formats (score 0, an empty list), the pending releases
  listed in the queue, the `RemovedArtistCheck`.

Fixed on the way, shared with the others: none of Sonarr's or Radarr's
goldens was recorded again. The root folder and mount health checks read
Lidarr's artists (they read Sonarr's series before).

## Status of 6c, December 2026 (first half)

Branch `lidarr/phase-6c-import-identification`. Cut after the first half,
as this document foresees: points 1 to 4 (tags, fingerprints, metadata
read, identification) came to some 18 thousand lines with their tests and
vectors, more than 6b whole. Points 5 to 8 are left to a second branch.

| Exit criterion | Status |
|----------------|--------|
| A completed download of the clips ends as named track files, identified with and without tags, with history, hub and notifications equal to the oracle | No: the import pipeline, rename and notifications are the second half. |
| The identification vectors pass | Yes, on recorded metadata. 4 of the original's 7 cases give the release they name; in 3 the server's data has moved since they were written (two exact ties, one new release), and the tests state what the original's rules pick and why. The six unit fixtures pass (71 tests), and `MunkresFixture` (11). |

What the first half delivered:

1. **Tags** (`music::tags`): MP3, FLAC, WMA, WavPack and M4A, the formats
   of the maintainer's 4,726 files. The clips of decision 12
   (`tests/fixtures/music`, `make music-clips`) read field for field as
   the original reads them (15 of 15, recorded from `manualimport`).
   `trackfile/{id}` reads its `audioTags` from the file, as the original.
2. **Fingerprints** (`music::fingerprint`): `fpcalc` (`--fpcalc`,
   `upstream/fpcalc.pin`), the AcoustID lookup with the original's
   vectors, `FpcalcCheck`. Both mocks answer AcoustID by fingerprint.
3. **Metadata read** (`music::metadata`): `album/{id}`, the album search
   and `search/fingerprint`, with `album/{id}` and `search/fingerprint`
   recorded through the original.
4. **Identification** (`music::identification`): grouping, candidates,
   distance, Munkres, the service, and `AggregateFilenameInfo`.

Found on the way, for this document's map:

- The original's tarball ships a static `fpcalc` in its install folder:
  the oracle fingerprints with it. The NAS's image has its own 1.6.0.
- The metadata server is asked only by a root folder scan that adds
  artists (`RescanFolders`, `AddNewArtists`), never by a download or a
  manual import.
- With fingerprints, the original identifies the untagged clips to their
  tracks but rejects them (album match 40.2 % against 80 %): six-second
  clips are far from the tracks' lengths, and untagged files name no
  artist or album. The second half's exit criterion "without tags" is to
  be read against that.
- The album search (`search?type=album`) answered 500 from the real
  server for the query tried; it is not recorded.

Left to the second half: points 5 to 8 (the import pipeline, manual
import, disk scan and watching, rename, notifications, the `retag`
preview), the Rust mock's `search/fingerprint` by body, and the
measurements at work of the import.

## Status of 6c, December 2026 (second half)

Branch `lidarr/phase-6c-import-rename`: points 5 to 8, some 6,700 lines
of Rust with their tests, on top of the first half's 18 thousand. The
oracle's import is recorded in `tests/fixtures/lidarr/golden-import`
(`make golden-lidarr-import`) and replayed by `tests/contract_lidarr.rs`:
56 answers, the hub's messages between them, and what the mock's Discord,
webhook and Plex received. Its rename is recorded in `golden-rename`
(`make golden-lidarr-rename`), on a copy with renaming on: the previews
of the nine artists' 311 files and a `RenameFiles`, with its history,
hub and notifications.

| Exit criterion | Status |
|----------------|--------|
| A completed download of the clips ends as named track files, identified with and without tags, with history, hub and notifications equal to the oracle | Yes, as the oracle does it. The tagged clips are identified and imported by the download monitor into the artist's folder under their own names (the fixture renames nothing, `RenameTracks` off); an upgrade of one track is refused as the original refuses it ("Has missing tracks"). The untagged clips are identified to their tracks by fingerprint and refused (40.2 % against 80 %), as the first half found, then imported by `ManualImport`. History, download history, hub messages and the three targets' payloads are equal. |
| The identification vectors pass | Yes, the first half's, unchanged. |

What the second half delivered:

1. **Import** (`music::import`): the decision maker with its album and
   track specifications, the approved-tracks import (upgrades, the old
   file deleted to the recycle bin), completed download handling with
   Lidarr's `importFailed`, `manualimport` (`GET`, and the `ManualImport`
   command), the root folder scan (`RescanFolders`).
2. **Rename** (`music::naming`, `import::rename`): the track formats,
   multi-disc included, `rename` and `RenameFiles`; the original's
   `TruncatedTrackTitlesFixture` and `NestedFileNameBuilderFixture`.
3. **Notifications** (`music::notifications`): Discord, the webhook and
   Plex, created, tested and sent in Lidarr's words, on grab, import,
   import failure and rename.
4. **The `retag` preview**, read only.
5. **Mocks**: both put the clips in a completed download
   (`complete ... music=`), the Rust mock answers `search/fingerprint` by
   its body, and the Python mock's Plex has a music section.

Left to 6d: `config/naming/examples` and the reprocessing
`POST /manualimport`; possibly also extras (lyrics and other files), root
folder watching, `DownloadedAlbumsScan` and the metadata server in scans
that add artists.

## Status of 6d, December 2026 (first half)

Branch `lidarr/phase-6d-library`: points 1 to 5 of 6d, some 8,900 lines
of Rust with their tests. Every write is recorded from the oracle and
replayed by `tests/contract_lidarr.rs`, in five new sets:

- `golden-settings` (`make golden-lidarr-settings`, 147 answers): every
  settings page saved, with the original's validation (good and bad
  values), the three kinds of profiles, custom formats and auto tagging,
  tags, root folders, release profiles, remote path mappings, the
  providers of the five kinds (created, tested, edited, deleted, in bulk),
  import list exclusions, `config/naming/examples`; four providers of
  classes the original no longer has (`setup.sh`) are removed at start, as
  the original removes them.
- `golden-library` (`make golden-lidarr-library`, 56 answers): lookups,
  an artist added (its metadata, albums and covers from the mock's
  `api.lidarr.audio`), an album of a new artist added, refreshes of an
  artist and of an album, edits, monitoring, a move, the editors,
  `albumstudio`, deletions with their exclusions.
- `golden-manualimport` (`make golden-lidarr-manualimport`): the
  interactive import's reprocessing (`POST /manualimport`) with a release,
  an album and a quality picked.
- `golden-trackfile` (`make golden-lidarr-trackfile`): track files
  deleted by hand, one and in bulk (the UI's "delete file"), a missing
  one and a bulk naming one, with the history and the hub.
- `golden-retag` (`make golden-lidarr-retag`): tag writing (decision 5,
  B). Eleven track files, one clip per format, previewed, re-tagged by
  `RetagFiles`, previewed again, two of them after `ScrubAudioTags` is
  turned on; the files the original wrote are kept in `written/` and
  compared with Unarr's byte for byte.

| Exit criterion | Status |
|----------------|--------|
| The UI adds an artist and saves every settings page | Yes: the requests the UI sends are those of `golden-library` and `golden-settings`, answered as the original answers them. |
| Every write recorded from the oracle and replayed by goldens | Yes, the five sets above. |
| Tag writing verified format by format | FLAC and MP3 (ID3v2.3, ID3v2.4, a tag with almost nothing in it, a scrubbed file, the cover embedded or not): the eight files Unarr writes are byte for byte the original's, padding included. M4A, WMA and WavPack are recorded but not written yet (see below). |
| No Sonarr, Radarr or Prowlarr golden changed | Yes. |
| `docs/originals-comparison.md`, Lidarr only, by hand | Yes, "Lidarr's library at work (milestone 6d, first half)". |

What the first half delivered:

1. **Metadata** (`music::metadata`, `music::remote`, `music::refresh`):
   artist and album lookup and search on 6c's client, artists and albums
   added, `RefreshArtist` and `RefreshAlbum` (releases, tracks, the
   metadata profiles' filters, new albums monitored as the artist asks,
   albums and releases gone deleted), the covers kept in `MediaCover`
   from the artist's images.
2. **Management** (`music::manage`, `routes/lidarr/library_writes.rs`):
   artist and album edits, monitoring, `MoveArtist` and `BulkMoveArtist`,
   deletions (files to the recycle bin, exclusions added), the artist
   editor, `albumstudio`.
3. **Settings writes** (`config_writes.rs`, `catalog_writes.rs`, the
   shared settings and provider writes): every page, the profiles, custom
   formats, tags, root folders (a scan pushed on creation), providers.
4. **`POST /manualimport`**: an item sent back with an album, a release,
   a quality picked, answered as the original reprocesses it.
5. **Tag writing** (`music::tags::write`, `write_id3`): `AudioTag.Write`
   on TagLib#'s writers, as the bundled TagLib# 2.2.0.27 does it (its IL
   was read where its published source differs). FLAC: the Vorbis comment
   ordered as TagLib's dictionary orders it after removals, the cover as a
   `PICTURE` block, the padding left. MP3: the ID3v2 frames kept in their
   order, re-rendered when a getter parsed them and copied as they were
   otherwise, the dates as each version keeps them, an ID3v1 tag added
   and copied from the ID3v2 one, numeric genres on the first write of the
   process only (Lidarr turns them off after it). `RetagFiles`,
   `RetagArtist` and the import's `WriteTags` write these two formats;
   the retag preview counts the cover.
6. **Backups, logs, housekeeping**: `Backup` and the restores,
   `CleanUpRecycleBin`, `Housekeeping` with Lidarr's housekeepers (orphaned
   albums, releases, tracks, track files, artist metadata, history,
   blocklist, pending releases, unused tags).

Not done in this half:

- **Tag writing of the other formats**: M4A, WMA, WavPack (recorded in
  `golden-retag/written`), Ogg, Opus and APE files are left as they are.
  An MP3 or FLAC file whose tags Unarr cannot render as TagLib does
  (ID3v2.2, flags, an extended header or a footer; `COMM`, `USLT`, `PRIV`,
  `POPM`, URL and other frames TagLib re-renders; an APE tag; a FLAC file
  with an ID3 tag) is left as it is too, with a warning.
- **`WriteAudioTags = Sync`** (tags rewritten after a refresh) and the
  MusicBrainz tags removed from the files of an album a refresh deletes;
  the retag notification (`OnTrackRetag`).
- **Track file edits**: `PUT /trackfile` and its editor (the quality and
  release group); the artist import (`/artist/import`). Deleting track
  files, one and in bulk, is done (`golden-trackfile`).
- **The retag preview** lists the files of formats Unarr does not write
  yet, as the original would; `RetagFiles` then leaves them as they are.
  The preview's resource has no field to say so, and the original's UI
  would not show one: Unarr logs it.
- **The optional points**: `DownloadedAlbumsScan`, extras (lyrics and
  other files), the metadata server in scans that add artists
  (`AddNewArtists` adds no artist yet). Root folder watching was done
  later ("Root folder watching", below).

## Status of 6d, December 2026 (second half)

Branch `lidarr/phase-6d-homelab`: points 6 to 8 of 6d, the preparation
of point 9, and a static `fpcalc` for linux-arm64. The run on the NAS
itself is the maintainer's, with the main session (below).

| Exit criterion | Status |
|----------------|--------|
| The audit's high and medium findings are closed | Yes: no high finding, sixteen medium ones closed (`docs/audit/11-lidarr.md`). What is left is low, said why. `make http-audit AUDIT_APP=lidarr` against the original: 208 requests, 6 differences, all low, 2 left (`system/routes`, an empty search). |
| The homelab's clients work unchanged | Yes, as far as a replay shows it: `golden-clients` (55 answers and the hub) records what Unpackerr, its import hook, `check-downloads` and Cleanuparr ask, written as each client sends it (from their sources), against the real Lidarr, and `contract_lidarr` replays it. `assess-logs` reads `lidarr.txt`, whose name and line format (`date|Level|Logger|message`) are the original's. |
| Prowlarr's Lidarr sync replays | Yes: `golden-prowlarr-sync` (`make golden-lidarr-prowlarr-sync`) keeps every exchange of the original Prowlarr with the real Lidarr (the syncs, the application's test, an indexer added and deleted, Lidarr's own requests to Prowlarr); the 54 requests Prowlarr sent are answered by Unarr's Lidarr as by the real one, and Lidarr then holds the same indexers. |
| The recorded Lidarr searches replace 5b's hand-written ones | Yes: the real Lidarr's RSS sync and album search through the indexers Prowlarr synced into it, recorded in the same set, replace `served-lidarr-rss`, `served-lidarr-artist` and `served-tpb-lidarr`; the real Lidarr asks `t=search&q=` for an album on these indexers, not 5b's `t=music&artist=&album=`. Three later Prowlarr answers (history, statistics) were taken from the same re-recording, and `history-after-clean-up` keeps its rows with a count two higher: they follow the new requests. No other Prowlarr golden changed. |
| `parse`, `history/failed` and the acquisition's hub replay as the original's | Yes: both are in `golden-clients`; the acquisition replay now compares the hub stretch by stretch, as the import replays do. |
| On the homelab, Unarr replaces Lidarr | Not run here: the maintainer runs it with the main session, after this branch is merged (the checklist below). |
| No Sonarr or Radarr golden changed; `docs/originals-comparison.md`, Lidarr only | Yes. |

What the second half delivered:

1. **The audit** (`docs/audit/11-lidarr.md`): `route-audit.py` and
   `http-audit.py` cover Lidarr. Closed: `GET /parse`,
   `POST /history/failed/{id}`, `GET /delayprofile/schema`, the track
   file editor, `RenameArtist`, `ResetQualityDefinitions`,
   `ApplicationUpdateCheck`, `FileDate = albumReleaseDate`,
   `RemoveFailedDownloads` on automatic failures, the notifications on a
   failed download and on an artist added or deleted or an album deleted,
   the searches for an album added with "search" and for the albums a
   refresh finds, the refresh after a new metadata profile, the rematch
   after another monitored release, held releases in the queue (grab and
   removal included; `golden-pending`). Found by the replays: a manual
   import whose download is no longer tracked fails as the original's
   does (the hook meets it only when it fires again after a run that
   cleared the queue), and a failure marked from the queue names its
   indexer.
2. **Measurements** (`docs/originals-comparison.md`, "Lidarr's homelab
   clients and housekeeping"): the four personalities idle in one
   process, the clients' replay on both sides, housekeeping on a library
   of the maintainer's size. Housekeeping's `VACUUM` held Unarr's
   database thread, and every request behind it, for 0.6 to 0.9 s on
   255,920 tracks here, some seconds on the NAS's Cortex-A72: it now runs
   on a connection of its own, and the API's reads go on.
3. **The homelab clients** (decision 10): `golden-clients`, above. Unpackerr
   1.1.0's queue request (golift.io/starr 1.4.1) and its manual import of a
   split FLAC; the hook script's requests, in its order; `check-downloads`'
   `history/since`; Cleanuparr's reads, its removal of a stalled download
   with a blocklist entry and its search again. Running the clients
   themselves was not possible here; their requests are written as their
   sources build them.
4. **6b's leftovers**: Prowlarr's sync into Lidarr and the recorded
   `t=music` searches (above); `parse` and `history/failed`; the hub of
   `golden-acquisition`.
5. **A static `fpcalc` for linux-arm64** (`make fpcalc-arm64`,
   `scripts/fpcalc.sh`): chromaprint 1.6.0 and FFmpeg 8.0 (the one
   chromaprint's release links, with the same audio-only configuration),
   cross-compiled with zig 0.13.0 against musl and linked statically,
   2.9 MB. `make fpcalc-arm64-check`: no dynamic section, no interpreter,
   and under qemu the same fingerprints as the x86_64 release on the
   eleven test clips. `upstream/fpcalc.pin` has an entry per architecture,
   the arm64 one the binary's SHA-256 and the recipe. Decision 2 is
   unchanged: `fpcalc` is mounted, not bundled. Publishing: the `fpcalc`
   workflow builds and checks it on every pull request that changes the
   recipe (the pinned hash required, so the build is shown reproducible),
   and, run by hand (`workflow_dispatch`), attaches it and its `.sha256`
   to the GitHub release `fpcalc-1.6.0`. It was not run from here.
6. **Homelab preparation** (point 9): the README's move section has the
   `lidarr` alias, the import folder, port 8686 and the `fpcalc` mount;
   the checklist below.

### Replacing Lidarr on the NAS

No homelab data is in this repository: names below are placeholders.

Before:

1. **Check the NAS Lidarr's settings that Unarr does not implement**, in
   its UI or its backup: Settings > Media Management > *Import Extra
   Files* (lyrics and other files), and Settings > Metadata (Kodi, WDTV,
   Roksbox, off on the NAS). If extra files are on, they stay in the
   download folder. Also: plugins (none), *Write Audio Tags* (No on the
   NAS; Unarr writes FLAC and MP3 only). *Watch Root Folders for file
   changes* (on on the NAS) is implemented: check the inotify limit on
   the NAS's host, `cat /proc/sys/fs/inotify/max_user_watches`. Unarr
   needs one watch per folder of the library, about 1,620 for the
   maintainer's (the root folder, 96 artists, 1,520 albums, and any disc
   subfolders); the limit is shared by every process of the same user on
   the host, containers included, and is at least 8,192.
2. **`fpcalc`**: fetch the arm64 binary (the `fpcalc-1.6.0` release asset,
   or `make fpcalc-arm64` on any Linux machine with Python 3, cmake and
   make), check `sha256sum fpcalc` against `arm64.sha256` in
   `upstream/fpcalc.pin`, `chmod 755`, and mount it at
   `/usr/local/bin/fpcalc` read-only. `docker exec <unarr> fpcalc -version`
   must say 1.6.0.
3. **Backups**: stop Lidarr, keep a copy of its config folder (`lidarr.db`,
   `config.xml`); Unarr imports it read-only and changes nothing in it.

The switch:

4. Add `lidarr` to `UNARR_PERSONALITIES`, its config folder to
   `UNARR_IMPORT_FROM` (mounted `:ro`), port 8686, the `lidarr` network
   alias, the music library and downloads at the paths Lidarr saw, and the
   `fpcalc` mount (the README's example). Remove or stop the Lidarr
   container, so that the alias resolves to Unarr alone.
5. Start Unarr. Its log says `imported legacy database ... migration=81`
   with the artist, album, track and file counts of the backup (96,
   1,520, 251,915, 4,726 on the backup of 6 December).

Verify:

6. The UI on 8686 with the same login; System > Status says 3.1.6.5079;
   System > Health has no `fpcalc` warning and no root folder or client
   error the original did not have.
7. Prowlarr: Settings > Apps > Lidarr > Test, then Sync App Indexers;
   Lidarr's Settings > Indexers lists the synced ones, and a test of one
   passes.
8. The clients, unchanged: Unpackerr's log polls Lidarr's queue without
   error; `check-downloads` and Cleanuparr run without error against it;
   `assess-logs` reads `lidarr.txt` (Unarr's file is at
   `/config/lidarr/logs/lidarr.txt`: if `assess-logs` reads the path of
   the old container's volume, point it there).
9. An album end to end, as 6d's exit asks: a search (interactive or
   `AlbumSearch`), a grab to the client, the download completing, the
   import identified (fingerprinted when untagged), renamed as the naming
   settings say, with History, the Activity page's hub updates and the
   Discord and Plex notifications as the original sends them. If Unpackerr
   extracts it, the hook script's import too: its `ManualImport` with the
   `downloadId` while the download is in the queue, then, once the
   command completed, the queue cleared (nothing left to delete). One
   thing to look at there: if the hook fires again for a download it
   already imported, its `ManualImport` names a download no longer
   tracked, and the original's fails (`NullReferenceException`, nothing
   imported); Unarr's fails the same way (`docs/audit/11-lidarr.md`,
   finding 14).
10. Housekeeping (System > Tasks > Housekeeping) runs, and the UI stays
    responsive while it compacts the database.
11. Root folder watching: the log says `Watching directory <root folder>`
    at the start, and no `Error watching path` or `Error in Directory
    watcher`. A file copied by hand into an album folder is followed,
    about 30 seconds later, by one `RescanFolders` of the root folder
    (System > Tasks, or the Activity page's hub); the album shows the
    file, and History has no row for it. An import of a download is not
    followed by one.

The way back: stop Unarr, start the original Lidarr on its untouched
config folder.

## Root folder watching, December 2026

Branch `lidarr/root-folder-watching`, issue #13: the original's
`RootFolderWatchingService` (Lidarr 3.1.6.5079), for the maintainer's
Lidarr, which has *Watch Root Folders for file changes* on.

What it does, as the original:

- **When**: with `WatchLibraryForChanges` on (the default), each root
  folder is watched with all its subfolders from the start; saving the
  settings starts or stops it when the setting changed; a root folder
  added is watched, one deleted is not.
- **What is gathered**: creations, deletions, renames and writes
  (`FileName | DirectoryName | LastWrite`). Once 30 seconds pass without
  another change (the debouncer restarts at each), the changes are
  sorted: `.partial~` and `.backup~` files, files whose extension is not
  an audio one, and paths with no extension that are no folder are
  ignored; so is what Lidarr reported changing itself
  (`ReportFileSystemChangeBeginning`), with the folders above it and the
  folder it is in. The paths reported are kept only while a root
  folder's watcher is alive, so that none piles up once watching
  stopped or failed. Unarr reports where the original does: the import's
  and the rename's folders and files (`TrackFileMovingService`), each
  file before its tags are written (`AudioTagService`), and both folders
  of an artist moved (`MoveArtistService`). The paths are compared as
  strings, without the disk, as the original's are: a name with a dot
  ("Mr. Bungle") has an "extension" and is ignored there too.
- **What is queued**: one `RescanFolders` of the root folders the
  changes fell in, `filter: known`, `addNewArtists: true`, no artist
  ids, trigger `unspecified`. This is the original's scope: the root
  folder, not the artist's folder. The `known` filter reads only the
  files that are new or changed, and drops the rows of files gone, so
  the scan of the maintainer's root folder lists its 4,726 files and
  identifies none but the new ones. A disk scan writes no history; the
  hub has the track files, albums and artists it changed, and the
  command.
- **Errors**: an inotify queue overflow is a warning (`The file system
  watcher experienced an internal buffer overflow for: <root>`) and
  queues the scan of that root folder. Two differences, on purpose: the
  root folder is scanned even when Lidarr reported a change under it in
  the same window (the original's ignore rules then drop it, and the
  changes lost go unscanned), and the tree is walked again for watches,
  so that a folder whose creation was lost is watched. A root folder that cannot be
  watched is `Error watching path: <root>`; a subfolder whose watch
  cannot be added (`max_user_watches` reached: `The configured user limit
  (N) on the number of inotify watches has been reached, ...`, as .NET
  words it) is `Error in Directory watcher for: <root>`, then `Stopping
  directory watching for path <root>`: that root folder is no longer
  watched, as in the original, and nothing else stops. Neither crashes
  the process.

How: inotify through the `inotify` crate (ISC; `notify` is CC0-1.0,
which `deny.toml` does not allow), one instance per root folder and one
watch per folder, as .NET's `FileSystemWatcher` on Linux; no polling,
which the original does not have either. The events are read on Tokio's
reactor, and the debouncer waits on a notification: idle, watching costs
no CPU and no wake-up. Each watch costs the kernel about 1 KB.

Tests: unit tests of the path cleaning, the ignore rules, the mapping to
root folders and the debounce (paused clock), and of the watcher on a
temporary folder (`music::watch`): folders made, moved and filled after
the start, an overflow; `tests/lidarr_watch.rs` runs the
fixture with a temporary root folder: a manual import by Unarr queues no
scan, a file removed and a file added from outside each queue one
`RescanFolders` of the root folder, with the hub messages above and no
history. The Lidarr replays keep the setting on, as recorded, with a
debounce of a day (no scan of the watcher shows in any recording).

Not recorded against the original: the trigger is a kernel event
followed by a 30-second timer in real time, while the recordings drive
the original step by step and the replays on a frozen clock, and the
fixture's recordings show none of the original's watcher scans. What the
scan itself does is the `RescanFolders` already replayed in
`golden-import` and `golden-library`.

Not done: a scan that meets a folder of an artist not in the library
adds no artist (`AddNewArtists`, above), as for every scan. `docs/originals-comparison.md` is unchanged: watching adds no idle CPU
and its memory is the kernel's.

## A copy of a mapped file, December 2026

A deliberate deviation from Lidarr 3.1.6.5079, found on the NAS (issue
#13, "The NAS run": "Bones" of "An End Has a Start" went 9/10 with its
file still on disk).

What the original does: a byte-identical copy of a mapped file put in
the album's folder is scanned (`RescanFolders`, `filter: known`, as the
root folder watcher queues it). Identification adds the album's files
to the new one, the copy and the original tie for the track, and the
tie goes to the copy, which comes first. The import then points the
track at the copy and leaves the original's row with no track. Once the
copy is deleted, the scan drops its row, and the `known` filter skips
the original, unchanged: the track has no file until a full scan.

What Unarr does, in two parts:

- A file of the library (`existing_file`) is rejected, "Track already
  has a copy of this file on disk", when a track it would take has a
  file of the same size at another path, on disk, that this
  identification gives no track. The copy stays a file with no track,
  the original keeps it, and deleting the copy changes nothing. A file
  of another size (a better one put next to it by hand, another
  recording) is not a copy: it takes the track, as in Lidarr. Nor are
  caught a file renamed or moved from outside (its old path is gone,
  and the scan dropped its row first), two files that trade tracks,
  each mapped in the same identification, or a download or a Manual
  Import, which are not `existing_file`.
- When the scan drops the row of a file gone that held a track, its
  `known` filter becomes `matched`: the files of the library with no
  track are read again too. So deleting the original and keeping the
  copy gives the copy the track, as Lidarr's order of things did.

Test: `tests/lidarr_duplicate.rs` maps the four tracks of the fixture's
"Remixes" (durations set to the clips', so that the tie happens), then
scans after each change: a copy of track 1's file made, then deleted; a
copy made and the original deleted; a FLAC of the track added, then
deleted; the original renamed.
