# Configuration

Every option of `unarrd`, the daemon in the image. The
[README](../README.md) has the compose examples and the move from the
originals.

## Options and variables

Each option has an environment variable; the option wins.

| Option | Variable | Default | What |
|---|---|---|---|
| `--personalities` | `UNARR_PERSONALITIES` | `sonarr` | The personalities to run, comma separated: `sonarr`, `radarr`, `prowlarr`, `lidarr`. |
| `--data` | `UNARR_CONFIG` | `/config` | Unarr's own files, one folder per personality (`sonarr/`, `radarr/`, `prowlarr/`, `lidarr/`). |
| `--import-from` | `UNARR_IMPORT_FROM` | | The originals' folders to import at first start, repeated or comma separated: each personality takes the one holding its database. Needed at the first start only. Their data is never changed, and they can be mounted read-only. Without it, each personality looks in `<data>/<personality>`, then in `<data>`. |
| `--bind` | `UNARR_BIND` | `BindAddress` of `config.xml` | The address every personality listens on. `*` means every IPv4 address (`0.0.0.0`). The port is always the one of `config.xml`. |
| `--ffprobe` | `UNARR_FFPROBE` | `ffprobe` on the `PATH` | The `ffprobe` binary for media info. The `-full` images include it. The others have none: mount a static build, at `/usr/local/bin/ffprobe` it is on the `PATH`: for example from these [static FFmpeg builds](https://johnvansickle.com/ffmpeg/), `amd64`, `arm64`, or `armhf` for armv7 (32-bit ARM). |
| `--fpcalc` | `UNARR_FPCALC` | `fpcalc` on the `PATH` | The chromaprint `fpcalc` binary for Lidarr's audio fingerprints. The `-full` images include it. The others have none: mount a static build, at `/usr/local/bin/fpcalc` it is on the `PATH` (the [README](../README.md) says where to get one, for armv7 too). Without it, Lidarr's health page says so and imports go on without fingerprints. |
| `--search-cache-minutes` | `UNARR_SEARCH_CACHE_MINUTES` | `15` | How long Prowlarr keeps an indexer's answer to a search and answers the same search from it, without asking the indexer. `0` turns it off. RSS fetches and indexer tests are never kept. A release published meanwhile is seen once the answer expires. |
| `--prowlarr-flaresolverr-concurrency` | `UNARR_PROWLARR_FLARESOLVERR_CONCURRENCY` | `1` | How many calls Prowlarr sends to one FlareSolverr proxy (FlareSolverr or Byparr) at a time; `0` is the default. The others wait their turn, and the wait counts against the call's own timeout (the proxy's Request Timeout and 5 s): an indexer whose turn does not come in time fails for that search as a time-out. A request to a site that shows no challenge, or that sends a stored clearance, never waits. The original Prowlarr has no such limit. |
| `--sonarr-backlog-minutes`, `--radarr-backlog-minutes`, `--lidarr-backlog-minutes` | `UNARR_SONARR_BACKLOG_MINUTES`, `UNARR_RADARR_BACKLOG_MINUTES`, `UNARR_LIDARR_BACKLOG_MINUTES` | `1440` | Minutes between an application's backlog searches (below): one a day. `0` turns them off. |
| `--sonarr-backlog-count`, `--radarr-backlog-count`, `--lidarr-backlog-count` | `UNARR_SONARR_BACKLOG_COUNT`, `UNARR_RADARR_BACKLOG_COUNT`, `UNARR_LIDARR_BACKLOG_COUNT` | `1` | Searches per backlog run: a movie, an album, or a Sonarr season group each. At least 1. |

`unarrd healthcheck` is the health check (below); `unarrd --help` prints
the options.

## Backlog search

Sonarr, Radarr and Lidarr grab on their own only what the indexers' RSS
feeds bring: new releases. What was already missing when it was added,
what came out while no indexer had it, and what is below the profile's
cutoff are searched again only by *Search All* in *Wanted*, which searches
the whole list at once and can trip an indexer's API limit or a Usenet
indexer's daily quota.

The backlog search is on by default, at one search a day per application
(`UNARR_<APP>_BACKLOG_MINUTES=1440`, `UNARR_<APP>_BACKLOG_COUNT=1`): a
default install spends about one request of each indexer's daily quota
per application a day. `UNARR_<APP>_BACKLOG_MINUTES=0` turns it off for
that application; a shorter interval or a higher count searches more (the
budget, below).

With `UNARR_<APP>_BACKLOG_MINUTES` above 0, the application gets a
*Backlog Search* task (System > Tasks, where *Run* starts it by hand). Each
run searches at most `UNARR_<APP>_BACKLOG_COUNT` items:

- first the items of *Wanted > Missing*, then those of *Wanted > Cutoff
  Unmet* with what is left of the count;
- only what the application counts as due: Sonarr's aired episodes,
  Radarr's movies past their minimum availability (plus *Availability
  Delay*), Lidarr's released albums (on both lists);
- not what is in the queue, downloading or pending;
- never searched first, then the one searched longest ago; an item
  searched in the last 7 days waits;
- Sonarr's missing episodes of one season are one search, of the season;
- each as a scheduled search, also when run by hand: delay profiles,
  pending releases and Radarr's minimum availability apply.

An item whose tags match no indexer is skipped, without counting. One that
no indexer answered for waits a week, as if searched. A run stops early
only when no indexer is left enabled for automatic search (indexers
backed off after errors or a request limit are left out of every search
already). Each run logs one line at Info: what it searched, what it
skipped and why, and why it stopped.

A newly registered task counts as run at the start, so its first run
comes one interval later: a day, by default. An overdue run waits at least
15 minutes after Unarr starts, and the three applications are kept 5
minutes apart (Sonarr, Radarr, then Lidarr). With the interval back at 0,
the task is removed at the next start and System > Tasks lists what the
original lists.

**After an upgrade** from a version where it was off by default: an
install that set nothing gets the task at the next start, and its first
run a day later. One that set both values keeps them. One that set only
the interval now searches 1 item per run, not 10; set
`UNARR_<APP>_BACKLOG_COUNT=10` to keep the old count. One that had set an
interval and drops it keeps its last run and takes the daily interval.

**The budget.** Searches per day are `COUNT × 1440 / MINUTES` per
application. A search sends about one request to every indexer enabled
for automatic search that its tags allow, so an indexer gets about the sum
of the three applications' searches a day, plus what Prowlarr's own
paging adds; more for Lidarr (a text search per album) and for a season of
an anime or daily series (one request per episode). Keep that sum under each indexer's limit, as set in Prowlarr
(*Query Limit*) or by the indexer, with room for RSS sync and your own
searches: the default is 1 a day per application, 3 with all three; 10
searches every 60 minutes would be 240 a day per application.

**The risk.** An indexer that answers a request limit is backed off for at
least an hour, by the application, for every use: while it is, RSS sync
does not reach it either.

## The originals' settings

Each personality keeps the settings of its `config.xml` (port, URL base,
API key, authentication, log levels), imported from the original or
generated at a blank start. Which file a save in Settings > General
changes:

- **Unarr's own `config.xml`**, the one it wrote in `<data>/<personality>/`
  at the import or at a blank start (`.config.xml.unarr` next to it says
  so): the saved settings are written into it, as the originals write
  theirs. The other elements and their order are kept; the file is
  replaced at once (a temporary file renamed over it) and keeps its owner
  and mode. A hand edit of it takes effect at the next start.
- **An original's `config.xml`**, read in place (the original's folder
  mounted as Unarr's data, or a file Unarr did not write): never written.
  The saved settings are kept in Unarr's database and laid over the file.

At start, the settings are read in this order, each over the one before:
`config.xml`; the settings saved in the database (only with an original's
file: with Unarr's own, any an earlier version kept there are written into
the file once and removed from the database); the environment variables
below.

The originals' environment overrides apply too. Each name is the
application's name, two underscores, then one of those below, in any case:
`SONARR__SERVER__PORT`, `RADARR__AUTH__APIKEY`, `PROWLARR__LOG__LEVEL`.
They win over `config.xml` and the UI, and are never written into the
file. A name not listed here is ignored;
a value that cannot be used is ignored with a warning.

| Section | Names, after `<APP>__` |
|---|---|
| Server | `SERVER__PORT`, `SERVER__URLBASE`, `SERVER__BINDADDRESS`, `SERVER__ALLOWEDHOSTS`, `SERVER__TRUSTEDNETWORKS`, `SERVER__ENABLESSL`, `SERVER__SSLPORT`, `SERVER__SSLCERTPATH`, `SERVER__SSLCERTPASSWORD`, `SERVER__SSLKEYPATH` |
| Authentication | `AUTH__APIKEY`, `AUTH__METHOD`, `AUTH__REQUIRED`, `AUTH__TRUSTCGNATIPADDRESSES`, `AUTH__OIDCAUTHORITY`, `AUTH__OIDCCLIENTID`, `AUTH__OIDCCLIENTSECRET`, `AUTH__OIDCUSERIDENTIFIER`, `AUTH__OIDCSCOPES` |
| Application | `APP__INSTANCENAME`, `APP__THEME`, `APP__LAUNCHBROWSER` |
| Logs | `LOG__LEVEL`, `LOG__CONSOLELEVEL`, `LOG__CONSOLEFORMAT`, `LOG__ANALYTICSENABLED` |
| Updates | `UPDATE__BRANCH` |

HTTPS is not served: with `EnableSsl` on, the start warns to put a reverse
proxy in front. OIDC sign-in (Radarr) is refused.

## Logs

Each personality writes its log files where the original does, under its
name: `<data>/<personality>/logs/sonarr.txt`, with `sonarr.debug.txt` and
`sonarr.trace.txt` at those levels (`radarr`, `prowlarr`, `lidarr` alike). The
System > Logs pages show them.

The level is the Log Level of Settings > General (info by default) and
changes as soon as it is saved. `RUST_LOG` on the container overrides it:
leave it unset unless a level per module is needed, such as
`RUST_LOG=info,unarr=trace`.

The console (what `docker logs` shows) stays at info whatever that level
is, as in the originals, unless `ConsoleLogLevel` in `config.xml` or
`SONARR__LOG__CONSOLELEVEL` names another. `ConsoleLogFormat` `Clef`, or
`SONARR__LOG__CONSOLEFORMAT=Clef`, writes one JSON object a line, for a log
shipper (`RADARR__`, `PROWLARR__`, `LIDARR__` for the others).

## Custom scripts

A *Custom Script* connection (Settings > Connect) runs in Sonarr, Radarr,
Prowlarr and Lidarr.

- **The path** is the script's in the container, absolute, with no
  arguments. The file must be executable and start with the program that
  runs it (`#!/bin/bash`): no shell reads the path.
- **The image.** The default image has no shell and no interpreter, so
  only a static program can run there. For a shell script use the full
  image, whose tags end in `-full`. *Test*, the log and a health check say
  so when the interpreter is missing.
- **The variables** are the original's, and reach the script in lower case,
  as from the original in a container. Each name starts with its
  application's: `sonarr_eventtype`, `radarr_movie_title`,
  `prowlarr_release_title`, `lidarr_addedtrackpaths`. A value that is
  missing is an empty variable, but in Radarr some are then not set at all,
  as from Radarr 7 (`radarr_movie_overview`, `radarr_release_title`). The
  script also gets the daemon's own environment, and runs in its folder and
  as its user.
- **How long it may take.** An event waits for its script up to 5 minutes,
  then goes on while the script keeps running: a script that needs the
  download's own files must be done with them by then. A script is stopped
  after 24 hours, and after 5 minutes in *Test*. In Prowlarr an
  application's download is answered once the script of its grab ends, as
  in the original: keep that script short.
- **What it prints** is in the log: standard output at Debug, standard
  error at Error, 256 KB a run.

## Health check

The image has no shell and no `curl`, so the daemon checks itself:
`unarrd healthcheck` asks `GET /ping` of every personality the running
daemon serves, at the address and URL base it recorded when it started
listening (`<data>/listening`), and exits with 0 when all answer. A
personality that did not start counts as unhealthy.

The image declares it as its `HEALTHCHECK`. In a compose file that sets
its own:

```yaml
healthcheck:
  test: ["CMD", "/usr/local/bin/unarrd", "healthcheck"]
```

The check is a second process: of the daemon's options it needs only the
data directory, which the image sets through `UNARR_CONFIG`. A data
directory given to the daemon as `--data` must be given to the check too.

`GET /ping` needs no key and answers `{"status":"OK"}`, for monitors such
as Uptime Kuma.

## Without the image

The release binaries are static (`unarrd-linux-amd64`,
`unarrd-linux-arm64`, `unarrd-linux-armv7`, from the first release). The
same options apply:

```sh
unarrd --data /var/lib/unarr --import-from /path/to/sonarr/config
unarrd --data /var/lib/unarr --personalities sonarr,radarr \
       --import-from /path/to/sonarr/config,/path/to/radarr/config
```
