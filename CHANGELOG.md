# Changelog

Unarr's own versions, newest first. Unarr's version is not the version of
the originals it answers as: `system/status` reports the original's in
`version`, which clients branch on, and Unarr's in `packageVersion`.

Each entry says what that version promises: the originals it answers as, the
database levels it imports, the clients it was verified with. A new pin of
an original (issue #9) is an entry of its own. How a version is cut:
`docs/releasing.md`.

## Unreleased

**Fixed**

- Custom formats and release profiles with a look-behind that holds a word
  boundary, such as `(?<!\bweb[ ._-]?(dl|rip)?\b.*)-(EVO)\b`, matched when
  they should not, or did not when they should: the release got the wrong
  score. They match as in the originals.

**Before you upgrade**

- *Email* connections run now. If you imported one, it starts sending mail
  after this upgrade: turn the connection off first if you do not want that.
- *Telegram* and *Emby / Jellyfin* connections run now. If you imported one,
  it starts sending messages and updating the library after this upgrade:
  turn the connection off first if you do not want that.

**New**

- Sonarr, Radarr, Prowlarr and Lidarr send email, for every event the
  originals send one for, with the same subjects and texts. The server's
  certificate is judged by *Certificate Validation*, as in the originals.
- Sonarr, Radarr, Prowlarr and Lidarr send Telegram messages, for every event
  the originals send one for, with the same texts, links, topic and silent
  mode. *Test* says which setting Telegram refused.
- Sonarr, Radarr and Lidarr update the library of Emby and Jellyfin after an
  import, a rename and a deletion, path mapping included, and send Emby's
  notifications. *Differs* from the originals: an item in the server's
  library whose TVDb, TMDb or TVmaze id is not a number is passed over; the
  originals stop there and update nothing.

## 0.3.0 — 2026-12-24

**Before you upgrade**

- *Custom Script* connections run now. If you imported one, its script
  starts running after this upgrade: turn the connection off first if you do
  not want that. The standard image has no shell, so a shell script needs the
  `-full` image.
- Radarr does not run a script in `/usr/sbin`, `/usr/local/bin` or
  `/usr/local/sbin`: move it, for example under `/config`. It refuses these
  folders for a root folder, a movie and the recycling bin too.
- A connection whose settings are not valid is no longer used, for example a
  webhook with a space in its URL or a *Custom Script* that still has
  arguments. It stays in the list, and *Test* says what is wrong.

**New**

- Sonarr, Radarr, Prowlarr and Lidarr run custom scripts, for every event,
  with the original's variables. *Test*, the log and a health warning say so
  when a script cannot start. *Differs* from the originals: an event waits
  for its script 5 minutes at most, then goes on while the script keeps
  running; a script is stopped after 24 hours; at most 256 KB of what it
  prints is logged.
- A second image, with `-full` at the end of its tags (`latest-full`), adds
  `bash`, `curl`, `jq`, `python3`, `ffmpeg`, `ffprobe` and `fpcalc`: media
  info and Lidarr's fingerprints work without mounting anything.
- Radarr answers as 7.1.2.11103, with that release's web UI. It recognises
  H.266 (VVC), the *Encore* and *Redux* editions and a year inside a movie's
  title; commentary tracks do not count among a file's languages; ffprobe is
  stopped after five minutes on a file; TMDb user lists are read newest
  first; virtiofs mounts are shown in disk space; more secrets are hidden in
  the logs; housekeeping runs alone.
- Prowlarr answers as 3.2.1.5871, with that release's web UI. RuTracker,
  GazelleGames, XSpeeds, SpeedApp and NzbIndex have the release's categories;
  Toloka keeps the session a search brings; Slack webhook URLs are hidden in
  the logs; housekeeping runs alone. HD-Torrents and Secret Cinema can no
  longer be added as native indexers: stored ones still run, and a health
  warning asks to add them again.

**Fixed**

- Releases Radarr held back (a delay profile, a download client that could
  not be reached) are held back after the import too; they were skipped. A
  database imported before this version keeps the unreadable rows.
- Sonarr and Radarr: `history/since` answers a client that asks for a
  compressed response; the connection was dropped before the end.
- Sonarr, Radarr and Lidarr wait two seconds between two requests to the same
  indexer, as the originals do: a search of everything missing ran into the
  indexer's limit. *Differs*: Unarr's own Prowlarr is not waited for, because
  it spaces the requests itself.
- An indexer that answers 429 is left alone for as long as its `Retry-After`
  asks, and for an hour when it does not say. A long search goes back to it
  when the time is over.
- Sonarr, Radarr and Lidarr send the notifications of an import before the
  download is removed, so a script still finds the download's own files.
- Lidarr's manual import, and Sonarr's `DownloadedEpisodesScan` for a
  download it tracks, mark the download as imported and remove it at once.
- Sonarr and Radarr send *On Manual Interaction Required* for a finished
  download they did not grab and whose only file is rejected.
- Lidarr sends *On Album Delete* for each album of a deleted artist, and for
  an album a metadata refresh removes or merges; *System > Health* reports a
  failing connection that has only Lidarr's own events on; the message for an
  NZBGet it cannot reach is the original's.
- A torrent pushed to Radarr keeps its indexer flags; a release pushed to
  Lidarr with `"protocol": "torrent"` loses them, as in the original.
- Radarr and Lidarr refuse a system folder as the local path of a remote path
  mapping.
- In file names, Sonarr and Radarr write every audio and subtitle language as
  the originals do: Kannada is `[KN]`, not `[kan]`. A language without a
  two-letter code is in upper case, `[YUE]`, and Filipino is `[FIL]`.
- Prowlarr answers a command, tag, custom filter or app profile that does not
  exist with the original's error body and headers, and takes a `PUT` without
  an id in the path for applications, app profiles and indexer proxies too.
  In every application, the `Allow` of a 405 lists that `PUT`.

## 0.2.1 — 2026-12-21

- Lidarr's Discord messages for Application Update, Health Issue and
  Health Restored carry the instance name and Lidarr's logo, not
  Sonarr's; its webhook's Health and Application Update payloads include
  `applicationUrl`; its Discord, webhook and Plex tests answer with
  Lidarr's texts (#185).
- Lidarr: an artist that a metadata refresh removes is deleted as the
  original deletes it, its history with it and its folder to the recycle
  bin, and On Artist Delete is sent (#186).
- Sonarr: Manual Interaction Required is sent when a finished download
  cannot be imported, once per download, also to the connections without
  tags when the download matches no series; Plex is refreshed when a
  series is added; the Plex test's text for an unreachable server is the
  original's (#186).
- Prowlarr's Discord and webhook go out on Prowlarr's own HTTP client (its
  user agent, proxy and certificate settings), not Sonarr's; a failed grab
  notification is logged at Error, as the original (#186).
- Prowlarr runs the original's other health checks, so Health Issue and
  Health Restored are sent for them: ApplicationStatus,
  ApplicationLongTermStatus, IndexerProxyStatus, IndexerVIP,
  IndexerVIPExpired, IndexerCheck, Proxy, ApiKeyValidation, AllowedHosts
  (bind addresses left out, as the original does) and SystemTime (#186).
- Discord and webhook connections behave as the originals' (#186): the
  instance name follows each original's rule (Sonarr's starts or ends with
  the application's name, the others' contains it, case ignored); a Discord
  connection whose settings lack a field list sends the original's default
  fields; the Discord test names the application and its failure reads
  "Unable to post payload"; HTTP errors read
  `HTTP request failed: [404:NotFound] [POST] at [url]` and Prowlarr's
  webhook test wraps them once; ratings and audio channels keep their
  decimal ("8.0", "AC3 5.0"); bodies are indented; `dateAdded` drops
  trailing zeros; a redirect is not followed. Saving an instance name
  the original would replace is refused with its message ("Must start or
  end with Sonarr", "Must contain Radarr", "Must contain lidarr"). Radarr's
  and Lidarr's logs are cleansed with their own URL rules and Lidarr's
  Notifiarr path, and a failed notification's error never names the
  credentials of its URL.
- A restore of a backup that fails to open closes its database before the
  previous one is put back and reopened, where the two could race.
- **Differs from the originals**, by decision:
  - A Discord import of a file without media info, with the Codecs field
    chosen: the originals throw and send nothing; Unarr sends the embed
    without the Codecs field.
  - Webhook and Discord bodies list their keys sorted, where the originals
    write them in their classes' order. JSON gives the order no meaning,
    and keeping it would mean either `serde_json`'s `preserve_order` for
    the whole process, which changes the order of every API response, or
    rebuilding every payload with ordered types.

## 0.2.0 — 2026-12-21

- Radarr's six TMDb import lists (Company, Keyword, List, Person,
  Popular, User) are fetched, tested and synced as the original does,
  TMDb's sign-in for the user's lists included (#179). They used to pass
  their test untested and be skipped at each sync.

## 0.1.0 — 2026-12-20

The first version, cut after four weeks in daily use on the maintainer's
home server (issue #10).

**Answers as**

| Original | Version | Port | API | Web UI |
|---|---|--:|---|---|
| Sonarr | 4.0.20.3014 | 8989 | `/api/v3` | the release's, embedded |
| Radarr | 7.0.3.10918 | 7878 | `/api/v3` | the release's, embedded |
| Prowlarr | 3.1.0.5799 | 9696 | `/api/v1` | the release's, embedded, with the indexer definitions of `Prowlarr/Indexers` at `e33e63b` |
| Lidarr | 3.1.6.5079 | 8686 | `/api/v1` | the release's, embedded |

All four run in one process (`--personalities sonarr,radarr,prowlarr,lidarr`),
each with its own database, settings, API key and log files.

**Imports**, at a personality's first start (`--import-from`): `sonarr.db`
at migrations 196 to 240, `radarr.db` at 208 to 243, `prowlarr.db` at
37 to 44 and `lidarr.db` at 81, with their `config.xml`. An older level is refused; a newer one
is imported with a warning, its unknown columns ignored. The
original's data is never changed, and its folder can be mounted read-only
(a `-wal` or `-journal` left by an original not stopped cleanly is then
refused): going back is starting the original again, which does not know
what Unarr did meanwhile.

**Verified with**

- Recyclarr 8.8.1: its exchange with each original recorded, and Recyclarr
  itself run against Unarr (`make recyclarr`, `make recyclarr-radarr`).
- Prowlarr 3.0.2 and Bazarr 1.6.2, run against Unarr's Sonarr and Radarr
  on the maintainer's installation (#10): Prowlarr's indexer sync into
  both, Bazarr's reads and its SignalR feed. Their requests are also
  replayed in the tests.
- Unarr's Prowlarr: the sync into the original Sonarr 4.0.20.3014 and
  Radarr 7.0.3.10918 recorded and replayed, and into Unarr's own; run in
  place of the original on the maintainer's installation since 4 December,
  beside Sonarr and Radarr in one container (#12).
- Unarr's Lidarr: run in place of the original on the maintainer's
  installation since 10 December, beside the other three in one container
  (#13), where Prowlarr, Unpackerr and Cleanuparr ran against it.
  Prowlarr's sync recorded with the original Lidarr and replayed; the
  requests of Unpackerr, its import hook and Cleanuparr, written from
  their sources, recorded with the original Lidarr's answers and
  replayed.
- Download clients: NZBGet, qBittorrent and a qBittorrent-compatible client
  replayed from exchanges recorded on the maintainer's installation;
  SABnzbd 4.2.2 and Transmission 4.0.5 replayed from exchanges recorded
  with the original Sonarr and Radarr in a container (the grab, the queue,
  an import, a failure and the removals; SABnzbd's news server a stand-in).
  Not recorded: SABnzbd's repair and unpacking, Transmission with a
  password, a magnet link, Transmission before 4.0.
- Notifications: Discord, the webhook and Plex (a library update, and the
  daily ping to plex.tv that keeps the token alive). Plex's *Authenticate
  with Plex.tv* and its *Server* menu, recorded on both originals and
  served against a mock plex.tv: the PIN, the sign-in page and the token
  as theirs, the server list from a resources list built from plex.tv's
  documented shape (no account's list recorded).

**Differs from the originals**, by decision or not yet done:
`docs/audit/7-triage.md` lists every row, and `docs/DESIGN.md` section 21
the decisions with their options. In short: import scripts are not run
(a health warning says so), the hub is served over WebSockets only, the UI
is in English only, allowed hosts and trusted networks apply without a
restart, a backup download is never kept by a cache (the originals let one
keep it a year), notifications other than Discord, the webhook and Plex keep
their settings and send nothing. Lidarr does not import extra files
(lyrics and the like), run `DownloadedAlbumsScan`, add the artists a scan
finds, write tags other than FLAC and MP3, or load plugins
(`docs/phase-6-lidarr.md`). Prowlarr keeps an indexer's answer to a
search for 15 minutes (`--search-cache-minutes`, 0 turns it off) and
answers the same search from it: a release published meanwhile shows up
once the answer expires (`docs/DESIGN.md`, section 21.15). Sonarr, Radarr and Lidarr can search
their backlog one item at a time by default (more with
`UNARR_<APP>_BACKLOG_COUNT`), a task of Unarr's own that the
originals do not have, on by default at one search a day per application
(`UNARR_<APP>_BACKLOG_MINUTES=1440`, `UNARR_<APP>_BACKLOG_COUNT=1`; `0`
minutes turns it off, and it is then absent from System > Tasks;
`docs/configuration.md`, #138). Towards indexers, download clients and
notification targets each personality sends the pinned original's user
agent, `Sonarr/4.0.20.3014 (ubuntu 24.04)`, `Radarr/7.0.3.10918 (ubuntu
24.04)`, `Prowlarr/3.1.0.5799 (ubuntu 24.04)` or `Lidarr/3.1.6.5079 (ubuntu
24.04)`, as it already did towards the Servarr metadata servers: indexers
and Prowlarr see the application Unarr replaces (`docs/DESIGN.md`, section
21.13). An interactive search, Prowlarr's own or one of Unarr's Sonarr, Radarr
and Lidarr (whose requests to a Prowlarr of the same process say so with
`X-Unarr-Interactive: true`), waits 15 s for a request to an indexer's
site, asks it once more, then leaves the indexer out failed, without
moving its back-off up, and shows the others' releases; the originals
wait 100 s for every search. An automatic search and RSS keep that wait,
and so do an indexer with its own Query Timeout and a FlareSolverr
proxy's solve (`docs/DESIGN.md`, section 21.17). Prowlarr keeps a
FlareSolverr solver's user agent with the indexer's cookies, so a
search after a restart sends the stored clearance with the user agent it
was issued for and is not challenged again; it expires with the cookies.
It is also kept under the host first asked when the site redirected
(to `www.`). The original forgets it at a restart (#155, `docs/DESIGN.md`,
section 21.18). Prowlarr sends one call at a time to each FlareSolverr
proxy (`UNARR_PROWLARR_FLARESOLVERR_CONCURRENCY`, default 1); the others
wait their turn within their own timeout, so the tagged indexers of one
search no longer open one solver browser each at once. The original sends
them all together (#157, `docs/DESIGN.md`, section 21.19). A
FlareSolverr solve that has started runs to its end even when the search
that asked gave up on its timeout, and its solution is kept: the indexer's
cookies and the solver's user agent, so its next search goes straight to
the site. The search still fails at its timeout. The original cancels the
call with the search and throws the clearance away (#165,
`docs/DESIGN.md`, section 21.21). Radarr does
not list *Clear Expired Cache* in System > Tasks: Unarr's Radarr has no
cache that expires, so the task had nothing to do; the row a database
imported from Radarr holds is removed at the first start. The original
runs it every 5 minutes (#151, `docs/DESIGN.md`, section 21.20).

**Fixed before the first version**: the Plex connection's *Authenticate
with Plex.tv* gave no token and its *Server* menu stayed empty, every
action answering `{}` (#16). Both work as in the originals now; a token
imported from them was never affected.

Radarr's *On Movie Added* and *On Movie Delete* sent nothing: Discord and
the webhook were not told, and Plex was not asked to refresh the folder of
a movie deleted with its files, so the movie stayed in Plex (On Deck
included) until Plex's own next scan. Both are sent as the original sends
them now, the webhook's `addMethod` and `movieFolderSize` included, as
recorded from Radarr 7.0.3.10918 (`tests/fixtures/radarr/golden-notifications`).

*On Application Update* sent nothing on either personality: Unarr is not
updated by the originals' updater, and nothing recorded the version a start
ran. Each database now keeps the versions it was started with
(`update_history`, schema 10 for `unarr-sonarr.db`, 2 for
`unarr-radarr.db`), and a start on another version than the last one tells
Discord and the webhook as the originals do ("Radarr updated from 0.1.0 to
0.2.0"). The versions are Unarr's own: the one the originals answer as
moves only with a new pin. The first start after this change records its
version and tells nobody.

Host settings saved in *Settings → General* (`PUT config/host`) were kept
in the database and never written to `config.xml`, even to the copy Unarr
wrote in its own folder: the file disagreed with the page, and a hand edit
of it was ignored for any setting ever saved (#141). A `config.xml` Unarr
wrote (marked by `.config.xml.unarr`) now takes the saved settings, as the
originals write theirs; the first start after this change moves those an
earlier build kept in the database into it. An original's `config.xml`
read in place is still never written.

Prowlarr's calls to a FlareSolverr indexer proxy (FlareSolverr or Byparr)
waited the 2 s turn of the proxy's host: when several indexers of a search
met a Cloudflare challenge, each further one reached the proxy 2 s after
the last (#147). The calls go at once now, as the original's do, whose
request to the proxy has no rate limit; each site's own requests keep
their turn.

**From a `main` build before `4600d61`**: Sonarr's "Backup Now" wrote its
backups under `Backups/scheduled`: listed as scheduled, and deleted by
the next scheduled backup once older than the retention (28 days unless
set). Move them to `Backups/manual`, where only a manual backup's
clean-up reaches them; Radarr's were already there.

**From a `main` build before #152**: the backlog search was off by
default, 10 items per run. An install that set nothing now gets the task
at its next start, its first run a day later; set
`UNARR_<APP>_BACKLOG_MINUTES=0` to keep it off. One that set only the
interval now searches 1 item per run, not 10; set
`UNARR_<APP>_BACKLOG_COUNT=10` to keep the old count.

**The project moved** to `github.com/unarr-hq/unarr`, and the image with
it: it is now `ghcr.io/unarr-hq/unarr`. Change the image name in your
compose file (`image: ghcr.io/unarr-hq/unarr:main`): the old
`ghcr.io/bateman/unarr` no longer receives updates.

**The image**: `ghcr.io/unarr-hq/unarr`, a static musl build on distroless,
for amd64, arm64 and armv7 (32-bit ARM, cross-compiled; issue #170), with
jemalloc as its allocator (musl's own served a fifth of the requests under
load: `docs/DESIGN.md`, section 21.6). On armv7, `ffprobe` is the `armhf`
build of John Van Sickle's static FFmpeg, and a static `fpcalc` is
published for it (`make fpcalc-armv7`, the release `fpcalc-1.6.0`).
