# Radarr fixture

A `config.xml` and `radarr.db` from a real Radarr 6.4.4.10685 installation,
anonymised, plus the responses the real Radarr gives on that data. The
contract tests import the database into Unarr and replay the same requests
against it.

| File | Origin |
|------|--------|
| `config.xml` | The installation's file passed through `scripts/arr-anonymize.py --app radarr`: API key `0123456789abcdef0123456789abcdef`, forms authentication (set to always required afterwards, as the goldens assume the login form), allowed hosts `*`, no trusted networks, telemetry off. |
| `radarr.db` | The installation's database (migration level 242) passed through the same script: one user `unarr` / `fixture`, every credential, URL, host and e-mail replaced, release ids pseudonymised, root folder `/movies`, raw ffprobe output dropped, commands and provider status emptied. Movies, credits, collections, translations and release names are public data and kept. |
| `golden/requests.txt` | The requests replayed, one per line: `name METHOD path [body file]`. `sleep N` pauses the recording while the original's background work runs (the replay moves its clock by as much and waits for its commands to finish); `{id:name}` in a path is the id the answer recorded as `name` carried, or its first item's. |
| `golden/bodies/*.json` | The bodies of the writes. One with `$from` and `$set` is derived from an earlier answer: the resource a `PUT` sends back changed. |
| `golden/*.json` | `{"request", "recordedAt", "status", "body"}` as recorded by `scripts/record-golden.py` against the real Radarr. `recordedAt` pins Unarr's clock during the replay, so availability, the calendar and the wanted lists do not drift as the calendar moves on. |
| `golden-hub/` | A second, short request list with its answers and `signalr.json`, recorded the same way (the list's header has the command) and replayed by `the_hub_and_the_refresh_after_a_scan_are_the_originals`. Steps about the hub or the command list that the long list does not have go here, so the long list is not recorded again for them. |
| `golden-library/` | Milestone 4d's first list, with `signalr.json`: the movies looked up, refreshed, added, edited, moved and deleted, and every settings page written. Replayed by `the_library_goldens_match`. |
| `golden-list/` | Milestone 4d's import lists: the IMDb watchlist written, tested and synced, and what an exclusion does to the next sync. Replayed by `the_import_list_goldens_match`. The watchlist is served by the mock from the hand-made `tests/fixtures/metadata/api.radarr.video/v1/list/imdb/ur0000001.json`. |
| `golden-backup/` | Milestone 4d's backups and log files. Replayed by `the_backup_goldens_match`. The contents of a log file are not recorded: a log names the paths of the machine that wrote it. |
| `golden-audit/` | Milestone 4d's audit (`docs/audit/8-radarr.md`): the routes and commands the original has and Unarr lacked. Replayed by `the_audit_goldens_match`. |
| `golden-review/` | What the reviews of milestone 4d found: a movie's path and a root folder against the recycling bin and the system folders, however the path is spelled; a library import that names no root folder or a spaced one; a filter with no value or with spaces; a Discover add with a movie TMDB does not know. Taken through the mock as golden-library is. Replayed by `the_review_goldens_match`. |
| `golden-notifications/` | What a movie added or deleted tells the connections: a webhook, a Discord and a Plex connection created as the long list creates them; a movie added with its options and one without (the webhook's payload reads the add method off a null and the original records the failure, Discord is sent all the same); one deleted with its files (Plex refreshes its folder once the deletion is done) and one without. The mock's captures are goldens; the replay sends the connections to its own mock's port and puts 18989 back in the answers. Replayed by `the_notification_goldens_match`. |
| `golden-blank/` | What Radarr puts in a database it creates at its first start: the quality definitions, the six quality profiles, the delay profile, the metadata consumers. `setup.sh` removes the fixture's database before the start (`GOLDEN_SETUP`); the list's header has the command. Replayed by `a_blank_start_has_the_originals_defaults`, on a blank database with what Unarr's start ensures. |
| `golden-script/` | What a *Custom Script* connection's script receives from the original, event by event (`script-*.json`, a list of runs), and what *Test* answers to a path it refuses. The script is `tests/fixtures/custom-script/record.py`, which writes only the variables named after the application. `setup.sql` is applied to the copy first. The moment of the recording and made-up ids are replaced (`<now ...>`, `<new id>`). Recorded with `make golden-script APP=radarr`, replayed by `radarrs_scripts_receive_what_the_originals_do`. |
| `golden-script-health/` | The same for the health events, which the original sends only 15 minutes after its start: `make golden-script APP=radarr SCRIPT_LIST=golden-script-health`. Replayed by `the_health_reaches_the_scripts_as_the_originals`. |

Each list is recorded in one run of its own, so the long list next door is
never re-recorded for a step a milestone adds:

    GOLDEN_REQUESTS=tests/fixtures/radarr/golden-list/requests.txt \
        GOLDEN_OUT=tests/fixtures/radarr/golden-list make golden-radarr

`RECORD_METADATA=1` lets the mock fetch an answer `tests/fixtures/metadata`
does not hold yet, which is how a new movie's fixtures are made.

`make golden-radarr` re-records the responses: it downloads the official
linux-core-x64 release (self-contained, no Docker needed) into
`.cache/radarr/`, pinned by SHA-256, starts it on a copy of the fixture with
every scheduled task marked as just run (so it neither refreshes movies and
collections from its metadata server nor syncs the import list while
recording) and replays `requests.txt`. ICU must be installed, as for Sonarr:
without it the original sorts by code point, and the script refuses to
record. `make radarr` starts the real application on a copy of the fixture
for manual comparison; `RADARR_PORT` moves it off 7878, to run it beside an
Unarr that serves the same fixture (`make http-audit`).

Since milestone 4b the recording also starts `scripts/mock-servarr.py` on
port 18989: two indexers that serve the movie feeds of
`tests/fixtures/indexers/movies` and the four download clients. The original
runs with the mock as its proxy instead of the environment's, from its first
request: the mock answers for `api.radarr.video`, `radarr.servarr.com` (the
update check, the recent releases, the notifications, the clock) and TMDB's
images, and refuses any other host at once, so the original reaches nothing
outside the machine (issue #9, `upstream/README.md`); the fixture's own
indexers and clients point at `.invalid` hosts. The clients report their
downloads under `/downloads` and the movies live under `/movies`: the script
creates both when missing and empties `/downloads` only when it carries the
marker `.unarr-fixture`, so a folder that is someone's is never touched.

## What the requests do, in order

1. **Reads** (milestone 4a): every endpoint the UI and Bazarr read, the
   errors (404, no key, a wrong key), the calendar feed. Two calendar
   requests cover pairs of movies that share a cinema date, chosen so that
   their TMDB ids, titles and ids disagree on the order.
2. **Provider writes**: indexers and download clients created on the mock
   (ids 20 and 21, 4 to 7), tested, refused when invalid or unreachable.
3. **Search, grab, queue, history**: an interactive search by id (The
   Holdovers) and one that falls back to the title (Nightmare Alley), the
   RSS list, pushes; three grabs, one per kind of client; the queue as the
   UI, Unpackerr and Cleanuparr read it; a removal, a removal with
   blocklist.
4. **Commands**: the fixture's clients and the mock NZBGet disabled, then
   `RssSync` (one grab), `MoviesSearch` (one that grabs, one whose movie is
   queued), `RefreshMonitoredDownloads`, the errors, the task list and the
   health checks after them.
5. **Pending releases**: a delay of a year on the default profile, two
   pushes that wait in the queue, one grabbed from there, one removed and
   blocklisted, the delay taken off again.
6. **Provider updates and deletes**, last, since they remove what the rest
   uses.

The releases the mock lists are made up; the ones meant to be approved are
under 8 GB and one is 4 TB, so that the free space check rejects that one on
any machine and none of the others. The replay therefore needs some 9 GB
free on the disk `/movies` would be on, and says so when it finds less.

## Contents

193 movies (100 with a file, 93 without; 183 released, 3 in cinemas, 7
announced, some with a release still to come, which is what makes the pinned
clock necessary), 284 metadata rows (the others belong to collections and to
the import list), 32 collections, 9,935 credits, 1,550 alternative titles,
6,037 translations, 669 history rows, 86 blocklist rows, 644 download history
rows, 12 quality profiles, 62 custom formats (TRaSH-style), 12 indexers
(Newznab and Torznab), 3 download clients (NZBGet, two qBittorrent), 3
notifications (Discord, webhook, Plex), one import list (IMDb) with 88 list
movies, 21 import exclusions, 5 metadata consumers, two tags (`ita`,
`usenet-only`), two delay profiles, three custom filters, 75 subtitle files,
22 extra files and 156 metadata files. Movie ids are not contiguous (removed
movies), and the fixture has no `MediaCover` images, so the UI shows
placeholders.

The media files themselves are not part of the fixture: Unarr serves what the
database says about them.

## Replacing the fixture with another database

Take a backup from the real Radarr (System > Backup > Backup Now, then
download the zip) and run

    scripts/arr-anonymize.py --app radarr --from ~/Downloads/radarr_backup.zip \
        --out .cache/anonymized --api-key 0123456789abcdef0123456789abcdef

The script re-reads its output and refuses to write if any original value is
still present, naming the table and column where it survives. Copy the two
files here, set `AuthenticationRequired` to `Enabled` in `config.xml`, adjust
the ids in `golden/requests.txt` to ones that exist, then run
`make golden-radarr`.
