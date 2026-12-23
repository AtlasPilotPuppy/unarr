# Lidarr fixture

A `config.xml` and `lidarr.db` from the maintainer's Lidarr 3.1.6.5079
installation (migration 81), anonymised and trimmed, plus the responses
the real Lidarr gives on that data. The contract tests
(`crates/unarr-api/tests/contract_lidarr.rs`) import the database into
Unarr and replay the same requests against it.

| File | Origin |
|------|--------|
| `config.xml` | The installation's file passed through `scripts/arr-anonymize.py --app lidarr`: API key `0123456789abcdef0123456789abcdef`, forms authentication (set to always required afterwards, as the goldens assume the login form), allowed hosts `*`, no trusted networks. |
| `lidarr.db` | The installation's database of 6 December 2026 (96 artists, 1,520 albums, 14,700 releases, 251,915 tracks, 4,726 track files, 685 history rows) passed through `scripts/arr-anonymize.py --app lidarr --keep-artists 9 --artist 16 --artist 27 --artist 39 --artist 51 --artist 56 --artist 65 --artist 82 --artist 92 --artist 96` (decision 11 of `docs/phase-6-lidarr.md`), which leaves 9 artists, 36 albums, 3,199 tracks, 311 files and the history and blocklist of those artists: monitored and unmonitored artists, with and without history, a blocklisted release, MP3, FLAC and AAC (M4A) files. The trim: one user `unarr` / `fixture`; every provider setting, `Config` value and history datum replaced unless the allowlist names it as configuration; root folder `/music`; commands, provider status and pending releases emptied; then trimmed to a few artists with all their albums, releases, tracks and files, the settings and providers whole. Artists, albums, releases and tracks are public MusicBrainz data and kept. |
| `schema-81.sql` | The schema the pinned Lidarr creates at its first start, with no rows: the importer's and the anonymiser's tests build their databases on it. |
| `golden/requests.txt` | The requests replayed, one per line: `name METHOD path [body file]`; `{id:name}` in a path is the id the answer recorded as `name` carried, or its first item's. |
| `golden/*.json` | `{"request", "recordedAt", "status", "body"}` as recorded by `scripts/record-golden.py` against the real Lidarr. `recordedAt` pins Unarr's clock during the replay. |
| `search-scale/search.txt`, `search-scale/rss.txt` | Not the original's: Unarr's own decisions, one line per release (title, artist, albums, rejections), on the fake library and releases that `crates/unarr-core/tests/lidarr_search_scale.rs` makes, of an interactive search and of an RSS sync. Recorded at `9453259`, before issue #140's fix, by that commit's `StoreMusicLookup` on the database thread. The library aims blocklist rows, history, pending releases, a queue and a delay at some of the releases, so every specification that reads the library rejects some of them. The test checks that both lookups still decide the same way. |
| `golden-script/` | What a *Custom Script* connection's script receives from the original, event by event (`script-*.json`, a list of runs), and what *Test* answers to a path it refuses. The script is `tests/fixtures/custom-script/record.py`, which writes only the variables named after the application. `setup.sql` is applied to the copy first. The moment of the recording and made-up ids are replaced (`<now ...>`, `<new id>`). Recorded with `make golden-script APP=lidarr`, replayed by `lidarrs_scripts_receive_what_the_originals_do`. |
| `golden-script-health/` | The same for the health events, which the original sends only 15 minutes after its start: `make golden-script APP=lidarr SCRIPT_LIST=golden-script-health`. Replayed by `the_health_reaches_the_scripts_as_the_originals`. |

The whole anonymised backup (284 MB, above GitHub's limit) is never
committed: it lives under `.cache/lidarr/full/`, for the scale runs
(`make scale-fixture`, `make compare-originals LIBRARY=scaled`).

`make golden-lidarr` re-records the responses: it downloads the official
linux-core-x64 release (self-contained, no Docker needed) into
`.cache/lidarr/`, pinned by SHA-256 in `upstream/lidarr.pin`, starts it on a
copy of the fixture with every scheduled task marked as just run, with the
mock (`scripts/mock-servarr.py`) as its only way out, and replays
`requests.txt`. ICU must be installed. `make lidarr` starts the real
application on a copy of the fixture, also through the mock
(`SHELL_DIRECT=1` lets it out, with a warning); `LIDARR_PORT` moves it off
8686.

## What the requests do

Milestone 6a's requests only read: the system pages, the library (artists,
albums, tracks, track files, wanted, calendar and its feed), the activity
(history and the requests `check-downloads` makes, the blocklist, the empty
queue as Unpackerr asks it), every settings page and the providers with
their schemas, and the errors (a missing id, a refused query).

## Not compared

- `command`: the original runs the commands of its start; Unarr runs no
  command for Lidarr until 6b. `health` is not recorded: its checks
  come with the command runtime, in 6b.
- What the machine is (`system/status`'s paths, runtime and start time),
  the log's lines, the free space of the root folder's disk.
