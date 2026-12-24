# Unarr beside the originals

What Unarr saves against the Sonarr, Radarr and Lidarr it replaces, in RAM, CPU
and latency, measured on the same machine and the same library. The tables
below are kept current: **after each substantial change** (a milestone, a
change made for speed or memory, a new pinned version of the originals),
run the comparison again and update this file in the same branch.

## How it is measured

`scripts/compare-originals.py`, through `make compare-originals`:

    make ui                                  # the originals, pinned in upstream/<app>.pin
    make compare-originals                   # the real library, about an hour
    make scale-fixture
    make compare-originals LIBRARY=scaled    # 950 series and 2,123 movies
    make compare-originals REPEAT=3          # three runs per side, about three hours
    make compare-originals APPS=lidarr       # Lidarr alone, on its fixture
    make compare-originals APPS=lidarr LIBRARY=scaled   # 180 artists

- **The applications.** `APPS` (`--apps`) names them: `sonarr,radarr` by
  default, `lidarr` for Lidarr. A Lidarr change measures Lidarr alone
  (CLAUDE.md), in a folder of its own, and leaves the Sonarr and Radarr
  tables alone. Any set of the three can be given; the description below
  is of the default one, and holds for the others. Lidarr's reads are
  those its UI and clients make: the artists, every album as the API
  serves them, a page of
  history, of wanted (missing and cutoff unmet) and of the queue as the
  UI asks them, a year of the calendar (a month holds at most one release in
  the fixture), twenty times each; then the artist page of twenty artists
  (nine on the fixture): their albums, tracks and track files. About 170
  requests on the fixture, 200 on the scaled library.
- **The sides.** The originals are the official Sonarr and Radarr from
  their release tarballs, two processes. Unarr is `unarrd` with both
  personalities in one process; the script has cargo build it from the
  checkout first (nothing to do when it is current), takes the binary
  cargo reports, wherever `CARGO_TARGET_DIR` puts it, and copies it into
  `--out` before the run: a rebuild during the hours of a run cannot
  change what runs. The report names the commit and the hash of that
  copy. A prebuilt binary given with `--unarrd` is named by its path and
  hash. The two sides run one at a time, each on a fresh copy of the
  library.
- **The two starts.** Each side starts once and runs five minutes, not
  measured: migrations, Unarr's import, the overdue scheduled tasks. Then
  it starts again and is measured:
  - the time to the first answer on both ports, each polled every 5 ms in
    a thread of its own;
  - fifteen idle minutes, sampled every five seconds;
  - the same reads over both APIs: about 220 requests, the list of each
    app, history, wanted, calendar, queue and twenty series' episodes,
    after unmeasured passes over them: the first call of a route on a
    fresh .NET process pays its JIT compilation, and a route called often
    is compiled again a pass or two later, which a running install pays
    once. The same number of passes on both sides (`--warmup`, default 5:
    the originals' CPU per pass settles by the fourth or fifth), so the
    heaps compared afterwards have served the same requests; the report
    says when a side's last two passes still differ by more than 10 %, and
    `results.json` keeps each pass's CPU (`warmup_cpu`);
  - five more idle minutes.
- **No network.** The script runs itself again in a network namespace of
  its own (`unshare -rn`, no privilege needed) where only the loopback is
  up, so neither side reaches the network, whatever the machine can: RSS
  sync, metadata refreshes and update checks fail at once on both.
  Lidarr's metadata server (`api.lidarr.audio`) is out of reach the same
  way, on both sides; the mock that `make lidarr` puts in its place is
  not started, as no mock stands in for Sonarr's and Radarr's. Where
  user namespaces are off, the script stops. `--network` measures with
  the network; the report then says the figures are not comparable.
- **Latency** is measured by the script's own client, Python's `urllib`,
  with a new connection for each request, the same for both sides.
- **Environment.** The caller's proxy variables, `RUST_LOG`, the
  `UNARR_*` settings, the originals' own `SONARR__*`, `RADARR__*` and `LIDARR__*`
  settings (a log level, a key, a port) and the `DOTNET_*` and `COMPlus_*`
  knobs are not passed to the processes measured, except `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT`, which passes
  on as the caller set it, and which the script sets itself where libicu
  is missing, as the fixture scripts do, since .NET does not start
  otherwise. The script's own requests ignore
  the caller's proxy. The originals are found where `make ui` put them,
  under `UNARR_CACHE` when it is set. The report gives the versions the
  applications themselves report, and marks one that differs from the
  version pinned in `upstream/<app>.pin`: `make ui` keeps a binary it
  already has, so after a new pin remove the folder it extracted the
  original into first (`.cache/sonarr/Sonarr` or `.cache/radarr/Radarr`,
  under `UNARR_CACHE` when it is set), as the report says.
- **RAM** is the RSS and the anonymous memory (the heaps) of
  `/proc/<pid>/smaps_rollup`, summed over a side's processes.
- **CPU** is `utime + stime` from `/proc/<pid>/stat`, plus the children
  a process has waited for: Unarr's `ffprobe` runs count. Their memory
  does not: it is sampled on the side's own processes only. Idle CPU is
  counted from the fifth minute of the window, once the start-up work is
  done, to the end of the window: the tasks both sides run on a one-minute
  interval (the monitored downloads, every 90 s in practice: a run ends
  just after the scheduler tick that pushed it, so it is not yet due on
  the tick a minute later) and on a five-minute one (the import list
  sync, the messaging clean-up). The fixtures' download clients point at
  hosts that do not exist: once the fifteen minutes of grace after a start
  are over, which is when the idle window ends, both sides back them off
  (five minutes, then fifteen) and stop asking them, so the tail idles on
  less work than the window. The RSS sync, every 60 minutes for Sonarr and
  100 for Radarr in these libraries, runs during the first start and falls
  in neither side's window; with no network it would fail at once anyway.
  Idle CPU in the tail is counted from its first minute, past the
  clean-up right after the reads. With `--idle` under six minutes, or a
  tail under two, the report gives n/a.
- **Log level.** Each copy of the library is set to `LogLevel` `info`.
  The originals default to `debug`, and the maintainer's install, where
  the fixtures come from, runs at `debug` too; at that level the originals
  write a line for every API request and Unarr writes none, so the reads
  would compare logging rather than work. An install left at `debug`
  therefore saves more than these figures say.
- **Stopping.** A run stopped by Ctrl-C, SIGTERM or SIGHUP, or by a
  read that fails, stops the side it was measuring and exits; under
  `nohup` SIGHUP stays ignored and the run goes on. The sides also get
  SIGTERM if the script dies by SIGKILL. A side process that dies during
  the measurement stops the run. The script refuses to start while
  another comparison runs, or while a process of the originals, of
  `target/release/unarrd` or of the binary it is about to run (or its copy
  under `--out`) is alive,
  even one whose file has since been replaced, or the copy of Unarr any
  earlier run left under its `--out` (a side left over in an earlier run's
  namespace); with `--network` it also refuses when
  anything listens on 8989 or 7878.
- **Heap limit.** The originals run with `DOTNET_GCHeapHardLimit` at
  768 MiB: that is what .NET takes from a 1 GiB container such as the
  homelab's.
- **The libraries.**
  - `real` is the anonymised fixtures, the maintainer's own library: 38
    series, 193 movies.
  - `scaled` is `make scale-fixture`: 950 series, 25,300 episodes, 2,123
    movies, 50,000 history rows each.
  - For Lidarr, `real` is the fixture in the tree, a trimmed copy of the
    maintainer's library: 9 artists, 36 albums, 3,199 tracks, 311 files,
    120 history rows. `scaled` is the fixture grown twenty times: 180
    artists, 720 albums, 63,980 tracks, 6,220 files, 50,000 history rows,
    past the maintainer's 96 artists and 4,726 files.
- **Repetitions.** `--repeat N` (`REPEAT=N`) measures each side N times.
  The order alternates between runs, originals first in odd runs and Unarr
  first in even ones, so a drift of the machine favours neither side. A
  cell then reads median (lowest–highest), and *Less* compares the
  medians; where Unarr takes more, it reads "N % more", and a later first
  answer reads "N× slower". For latency, the cell is the median of the runs' p50s, with
  the highest single call after the slash. One run is enough for a
  routine update; numbers meant for a paper or a release note want three
  or more.
- **Output.** `--out` must be a new or empty folder, or one an earlier
  run marked (`.compare-originals`): the script deletes and rewrites names
  inside it, so it refuses any other. The default folder under `.cache`,
  which only the script writes, is taken unmarked too when it holds
  nothing but what a run writes. `.cache/compare/<library>/report.md`
  holds the tables below (`.cache/compare/<library>-lidarr/` for
  Lidarr),
  `results.json` every sample. A run first removes the previous series'
  two files; `results.json` is written after each side of each run, so an
  interrupted series keeps what it measured, and `report.md` only at the
  end. A run where the originals had no libicu says so in the report: they
  take less memory without ICU data.

## Results

Each library has the tables of its latest `report.md`, as the script
writes them. Measured on 2026-11-21 in the cloud session (x86-64, four
cores, 16 GB), one run per library, at `49e41d3`
(`core/schema-catalogue-per-kind`, on `core/parser-twin-automata` at
`f545ea8`): each kind of the recorded schemas (indexers, download
clients, notifications, import lists, metadata, custom formats,
auto-tagging) parsed on its own when first asked for, where the start
parsed all seven at once since `6d110ee` to insert the metadata
consumers a database lacks, and kept them. `main` has since had the
review of the twins (`0ec63d6`, `d92e361`: the classes asked of the
engine, no twin for a release profile's term, a twin let go while its
pattern's own form is compiled), which the reads do not reach: every
name of both libraries is within the twins' code points. The tables
measure a `cargo build`, with glibc's allocator; the image's static musl
build, with jemalloc, is measured apart (The image's allocator, below).

At rest Unarr holds 30 MiB on the real library and 35 on the scaled one,
11 and 15 of it anonymous: what it held in the `bcd11fb` runs (30 and
34), from the 38 and 46 of the `88313e7` runs below. The binaries of
`main` at `4600d61` and of the change on it, before it was stacked on
the twins (the code of `49e41d3` without them), built by `cargo build
--release` and alternated in this container (main, change, change, main;
Unarr alone on the comparison's protocol: a first start of 60 s, then a
measured one idle for 420 s, five warm-up passes and the reads, a 30 s
tail), the median of the two processes, MiB:

| | Real: `main` | the change | Scaled: `main` | the change |
|---|--:|--:|--:|--:|
| At the end of the idle window: RSS / anonymous | 38.5 / 17.4 | 30.8 / 10.3 | 43.8 / 22.2 | 36.1 / 15.2 |
| Peak anonymous during the reads | 53.3 | 46.2 | 144.7 | 136.0 |
| At the end of the tail: RSS / anonymous | 67.6 / 45.5 | 60.0 / 38.6 | 71.5 / 49.1 | 63.0 / 41.1 |
| The reads: time, s | 1.1 | 1.1 | 7.1 | 7.0 |

The same 7 MiB less everywhere, from the first seconds on: what the
seven documents (1.3 MB of JSON for the two applications) weigh parsed.
A request that shows a provider's or a custom format's fields still
parses that kind and keeps it; on the homelab Prowlarr's sync of the
indexers asks for them within hours, the custom formats when the
settings are opened or Recyclarr syncs.

Against the `88313e7` runs, the routes, queues aside, took from 23 %
less to as much time for the originals on the real library and from 16 %
less to 10 % more for Unarr; on the scaled library from 4 to 34 % more
for the originals and from 10 to 48 % more for Unarr, whose warm-up is
flagged (Sonarr's `/series` 62.0 ms against 41.9). The machine: in the
alternation above the reads take 7.0 s with the change and 7.1 without,
and the change touches no route of the reads.

The runs before these, the same session on 2026-11-20, one per library,
were at `88313e7` (`core/parser-twin-automata`, on `main` at `4600d61`):
the title parsers' patterns with Unicode classes matched by twins cut to
the code points release names are made of (`docs/DESIGN.md`, section 9).
Since the `bcd11fb` runs, `main` has also had Radarr's defaults on a
blank start, the metadata consumers a database lacks inserted at every
start, the default profiles' rule for the profile schema in both
applications, and a posted backup made a manual one in Sonarr too.

Against the `bcd11fb` runs the originals' routes, queues aside, took
from 11 % less to 38 % more time on the real library (Radarr's
`/calendar` the 38 %) and from 6 to 30 % less on the scaled one; Unarr's
from 17 % less to 33 % more on the real library (Sonarr's `/episode`,
2.4 to 3.2 ms, the 33 %) and from 10 to 27 % less on the scaled one. The
machine, then: the twins do not change the routes (below).

At rest Unarr holds 8 MiB more than in the `bcd11fb` runs on the real
library (38 against 30) and 12 more on the scaled one (46 against 34),
most of it anonymous memory (18 against 10, 25 against 15). The twins
hold none of it. The binaries of `bcd11fb`, of three merges into `main`
since (`3ca7fac`, `438b33c`, `6d110ee`), of `main` and of `88313e7`,
built by `cargo build --release` and run on the comparison's protocol on
the real library (Unarr alone, each on a fresh copy: a first start of 60
s, then a measured one, idle, the five warm-up passes and the reads, a
tail), anonymous memory in MiB:

| | `bcd11fb` | `3ca7fac` | `438b33c` | `6d110ee` | `4600d61` | `88313e7` |
|---|--:|--:|--:|--:|--:|--:|
| Once each: at the end of 420 s idle | 10.1 | 10.2 | 10.2 | 17.4 | 17.4 | |
| Twice each, alternated: at the end of 600 s idle | 10.4 | | | | 17.7 | 17.8 |
| The same: peak during the reads | 46.5 | | | | 53.3 | 48.0 |
| The same: at the end of a 120 s tail | 38.7 | | | | 45.7 | 40.4 |

The 7 MiB come with `6d110ee` (`core/metadata-consumers-at-start`) and
are there five seconds after the start. To insert the metadata consumers
a database lacks, the start asks for the metadata schemas, and the
schema catalogue parsed all seven recorded documents of the application
at once (indexers, download clients, notifications, import lists,
metadata, custom formats, auto-tagging: 1.3 MB of JSON for the two
applications) and kept them. Before, the first request that showed a
provider's or a custom format's fields parsed them: the comparison's
reads never make one, the homelab's Prowlarr makes one when it syncs its
indexers. `core/schema-catalogue-per-kind` parses each kind on its own,
when first asked for.

What the twins change: the binaries of `main` (`4600d61`) and `88313e7`,
each built with glibc and as the image builds it (static musl, with
jemalloc), alternated in this container after the runs (in the order A B
C D D C B A), each a fresh process of both personalities on a fresh copy
of the library, left 360 s after the start (long enough for the patterns
the import used to be released), then five warm-up passes of the reads
and a measured one, 4 clients without pause for 60 s and 60 s idle
(`scripts/allocator-probe.py --settle 360`). The cell is the median of
the two processes'. Real library:

| | `main`, glibc | twins, glibc | `main`, jemalloc | twins, jemalloc |
|---|--:|--:|--:|--:|
| Idle after the start: RSS / anonymous, MiB | 47.2 / 22.1 | 45.2 / 21.9 | 45.6 / 23.7 | 46.0 / 23.7 |
| The reads: time, s | 1.01 | 1.01 | 1.31 | 1.31 |
| The reads: peak anonymous, MiB | 55.7 | 52.9 | 68.5 | 60.8 |
| 4 clients: requests per second | 387 | 393 | 426 | 434 |
| 4 clients: peak anonymous, MiB | 90.3 | 82.0 | 102.4 | 93.5 |
| Idle after the load: RSS / anonymous, MiB | 85.3 / 59.9 | 75.7 / 51.8 | 87.0 / 64.5 | 77.5 / 54.8 |

Scaled library:

| | `main`, glibc | twins, glibc | `main`, jemalloc | twins, jemalloc |
|---|--:|--:|--:|--:|
| Idle after the start: RSS / anonymous, MiB | 48.2 / 24.7 | 48.2 / 24.6 | 52.9 / 30.8 | 53.3 / 30.8 |
| The reads: time, s | 6.62 | 6.81 | 8.23 | 8.12 |
| The reads: peak anonymous, MiB | 200.4 | 170.4 | 183.4 | 178.7 |
| 4 clients: requests per second | 61.2 | 60.5 | 63.3 | 63.4 |
| 4 clients: peak anonymous, MiB | 335.9 | 333.7 | 291.9 | 313.2 |
| Idle after the load: RSS / anonymous, MiB | 83.1 / 59.1 | 76.7 / 52.5 | 94.7 / 72.0 | 86.9 / 63.9 |

At rest the two hold the same: the patterns have been released, twins or
not. While the parsers work (a history page parses each row's release
name for its custom formats) the twins hold less: 3 to 8 MiB less at the
reads' peak on the real library, 5 to 30 on the scaled one, and 7 to 10
MiB less anonymous memory after the load on both libraries, with either
allocator. None of the libraries' history names (1,998 and 669 in the
real one, 50,000 each in the scaled one) has a character outside the
twins' code points: the twins matched every one. Under 4 clients on the
scaled library the peak is made by the `/movie` answers, not the
patterns: within 2 MiB with glibc, 21 MiB above with jemalloc (304 and
322 against 300 and 284, the four processes). The routes' medians are
within the noise: from 8 % faster to 15 % slower with glibc on the
scaled library, the 15 % Sonarr's `/calendar`, which parses nothing, and
from 7 % faster to 3 % slower with jemalloc there; within 8 % on the
real library, but for two routes with jemalloc: Sonarr's `/series` 15 %
slower (4.1 and 4.7 ms) and Radarr's `/movie` 10 % faster (26.9 and
24.2). In `examples/parser_memory`, on the fixtures' 1,744 history
names, the two parsers hold 23.3 MB after a first pass, against 55.9
without twins (`docs/DESIGN.md`, section 9). With five names in Chinese
and Japanese added, beyond the twins' code points, they hold 47.0 MB
against 56.2: the Unicode forms those names reach are compiled and
match every name until they are idle, their twins let go
(`core/twin-yields-to-unicode-form`; 62.2 MB when both were held). Neither library has such a
name, so the runs above do not see it.

The runs before these, the same day and in the same session, one per
library, were at `bcd11fb` (`core/audit-http-low-rows`, the last of the
branches waiting to be merged into `main` at `bc038a4`). It holds the
code the runs of 2026-11-18 measured at `4bba6eb`: the scheduler on the
originals' cadence, Sonarr's wanted lists and calendar reading only the
series they show, Radarr's answers reading only the translations of the
movies they show, a queue answer with nothing to embed reading no
reference data in either app, Sonarr's cutoff list sorting light rows
before it reads the page, Sonarr's series list built off the async
workers, the parser's and the custom formats' regexes built with seek,
the custom formats' conditions decoded once per request, and Radarr's
history read in one database call, its `/history/since` streamed. Since
then: the unwinding on a panic (issue #14, below), the routes, events,
settings and server behaviour the audit had left open
(`docs/audit/7-triage.md`), and the daily ping to plex.tv.

The same day, in another container, the libraries were also measured at
`376a687`, with the server outside the API as the originals' pipeline
(cache headers, Brotli, content negotiation, the request log, the answer
while starting) but before the routes, events and settings of the audit;
its rows are in the History. The script's client sends no
`Accept-Encoding`, so neither side compresses the reads, and the request
log writes nothing at `info`, the level the script sets on both sides.
There too every route answered sooner than the original's.

The machine is noisy from one run to the next. Against the `4bba6eb`
runs (in the History), the originals' routes, queues aside, took from
22 % less to 1 % more time on the scaled library, and from 29 % less to
17 % more on the real one. Unarr's took from 29 % less to 20 % more on
the real library, and from 2 % less to 29 % more on the scaled one:
Radarr's `/history` and `/wanted/missing` 27 % more, Sonarr's
`/episode` 29 % more. The warm-ups are flagged: the originals' on the
real library (last pass 11 % below the one before), Unarr's on the
scaled one (12 % above).

The two binaries alternated in this container after the runs do not
repeat those 27-29 %: `4bba6eb`, `bcd11fb`, `bcd11fb`, `4bba6eb`, each a
fresh process of both personalities settled for a minute, five warm-up
passes of the reads and a measured one, then 4 clients without pause
for 60 s (`scripts/allocator-probe.py`; both built by `cargo build
--release`, with the web interface). The cell is the median of the two
processes'.

| | Scaled: `4bba6eb` | `bcd11fb` | Real: `4bba6eb` | `bcd11fb` |
|---|--:|--:|--:|--:|
| Idle after the start: RSS / anonymous, MiB | 53.8 / 31.1 | 57.9 / 31.8 | 38.3 / 16.0 | 42.3 / 16.4 |
| The reads: time, s | 7.64 | 7.73 | 1.21 | 1.21 |
| The reads: peak anonymous, MiB | 137 | 140 | 47 | 48 |
| 4 clients: requests per second | 55.8 | 57.3 | 337 | 322 |
| 4 clients: p50 / p95, ms | 29.1 / 364 | 29.0 / 349 | 6.2 / 42.9 | 6.5 / 45.1 |
| Radarr `/history`, p50 ms | 12.9 | 11.6 | 7.6 | 8.1 |
| Radarr `/wanted/missing`, p50 ms | 6.9 | 6.2 | 3.6 | 3.8 |
| Sonarr `/episode`, p50 ms | 3.0 | 3.0 | 2.7 | 2.6 |
| Sonarr `/wanted/missing`, p50 ms | 11.3 | 13.3 | 2.8 | 3.0 |

On the scaled library the medians of the routes, queues aside, are from
10 % lower to 18 % higher at `bcd11fb`, and the 18 % (Sonarr's
`/wanted/missing`) is one process: 15.3 and 11.4 ms, against 11.2 and
11.5. On the real library, where the routes take a few milliseconds,
`bcd11fb` is 3 to 12 % slower on seven of the nine and gets 4 % fewer
requests per second under 4 clients, in both its processes (320 and
324, against 335 and 338); not looked into. At rest it holds 4 MiB more
on both libraries, nearly all of it not anonymous: the binary is 38.0 MB
against 32.3, the unwinding and the code since.

Since the `4bba6eb` runs the release profile unwinds on a panic instead of
aborting, and a panic is caught where a request or a command starts
(`core/survive-a-panic`, issue #14). What that costs was measured on
2026-11-17 against `main` at `d6c61de`, before the seek change, in one
container, one run each on the real library:

| | `d6c61de`, aborting | `57ca42c`, unwinding |
|---|--:|--:|
| Binary, stripped | 30.7 MiB | 34.9 MiB |
| The same under `gzip -9` | 12.3 MiB | 14.4 MiB |
| Idle RSS, at the end of the idle window | 28 MiB | 30 MiB |
| Same, anonymous memory | 10 MiB | 11 MiB |
| Peak anonymous memory during the reads | 43 MiB | 44 MiB |
| Anonymous memory at the end of the tail | 36 MiB | 37 MiB |

The times of those two runs are not compared: the `d6c61de` run shared
the machine with builds. The two binaries alternated in that container
on the real library (before, after, after, before, then after, before,
before, after; each a fresh process, five warm-up passes, 200 calls a
route) answer within 14 % of each other, in both directions, on every
route that takes more than a millisecond: `/series` 3.7 and 3.8 ms,
`/movie` 21.5 and 19.6, Radarr's `/history` 23.1 and 19.9, its
`/wanted/missing` 4.1 and 4.2 (`d6c61de` first). The catch around a
request costs nothing that shows.

The tables below are with the unwinding. The real library was first
measured with it on 2026-11-18 at `a402d7c`, that branch merged with
`main` at `e1f238e` (the code of the `c53a302` run with the unwinding);
its row is in the History. At rest Unarr holds 30 MiB on the real
library and 34 on the scaled one, where it held 27 and 32 at `4bba6eb`,
without it: about what the table above gives for the unwinding (28 to
30).

### Real library (38 series, 193 movies)

Library `real`; Unarr `3178c87, sha256 f888af8991c3`; Sonarr 4.0.20.3014, Radarr 7.1.2.11103; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 5 warm-up passes; 2026-12-21.

| | Sonarr + Radarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on both ports | 1.11 s | 0.04 s | 25.3× sooner |
| Idle, at the end of the idle window: RSS | 425 MiB | 48 MiB | 89 % |
| Same, anonymous memory | 190 MiB | 19 MiB | 90 % |
| Idle CPU, from minute 5 of the window | 11.3 s/h | 0.8 s/h | 93 % |
| The reads: CPU | 2.12 s | 0.23 s | 89 % |
| The reads: time | 1.26 s | 0.27 s | 78 % |
| Peak anonymous memory during the reads | 259 MiB | 42 MiB | 84 % |
| Anonymous memory at the end of the tail | 256 MiB | 39 MiB | 85 % |
| Idle CPU in the tail, from its first minute | 5.2 s/h | 0.3 s/h | 94 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Sonarr /api/v3/series | 5.4 / 9.0 | 1.4 / 1.7 |
| Sonarr /api/v3/history | 16.3 / 24.6 | 1.7 / 2.4 |
| Sonarr /api/v3/wanted/missing | 3.7 / 5.7 | 1.2 / 1.3 |
| Sonarr /api/v3/calendar | 3.0 / 5.4 | 0.8 / 0.8 |
| Sonarr /api/v3/queue | 0.8 / 1.2 | 0.2 / 0.3 |
| Radarr /api/v3/movie | 9.0 / 11.7 | 0.3 / 0.4 |
| Radarr /api/v3/history | 9.3 / 12.6 | 4.0 / 5.5 |
| Radarr /api/v3/wanted/missing | 7.1 / 9.2 | 1.5 / 1.8 |
| Radarr /api/v3/calendar | 2.5 / 4.2 | 1.0 / 1.1 |
| Radarr /api/v3/queue | 0.5 / 1.4 | 0.2 / 0.3 |
| Sonarr /api/v3/episode | 1.1 / 1.6 | 0.8 / 1.2 |

### Scaled library (950 series, 2,123 movies)

Library `scaled`; Unarr `244fcb0, sha256 94c37c29eeaa`; Sonarr 4.0.20.3014, Radarr 7.0.3.10918; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 5 warm-up passes; 2026-12-15.

| | Sonarr + Radarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on both ports | 2.12 s | 0.35 s | 6.0× sooner |
| Idle, at the end of the idle window: RSS | 560 MiB | 59 MiB | 89 % |
| Same, anonymous memory | 339 MiB | 36 MiB | 89 % |
| Idle CPU, from minute 5 of the window | 31.9 s/h | 2.6 s/h | 92 % |
| The reads: CPU | 16.35 s | 2.60 s | 84 % |
| The reads: time | 15.27 s | 3.02 s | 80 % |
| Peak anonymous memory during the reads | 601 MiB | 137 MiB | 77 % |
| Anonymous memory at the end of the tail | 530 MiB | 50 MiB | 91 % |
| Idle CPU in the tail, from its first minute | 10.0 s/h | 1.2 s/h | 88 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Sonarr /api/v3/series | 187.4 / 230.6 | 53.9 / 59.6 |
| Sonarr /api/v3/history | 61.9 / 74.1 | 24.4 / 27.1 |
| Sonarr /api/v3/wanted/missing | 22.0 / 25.7 | 13.4 / 15.7 |
| Sonarr /api/v3/calendar | 75.4 / 127.5 | 7.1 / 9.5 |
| Sonarr /api/v3/queue | 1.6 / 2.5 | 1.1 / 3.9 |
| Radarr /api/v3/movie | 229.0 / 286.6 | 13.4 / 15.0 |
| Radarr /api/v3/history | 31.3 / 77.4 | 11.3 / 13.8 |
| Radarr /api/v3/wanted/missing | 24.0 / 36.2 | 6.7 / 11.0 |
| Radarr /api/v3/calendar | 92.2 / 123.7 | 10.3 / 12.2 |
| Radarr /api/v3/queue | 1.6 / 5.1 | 0.5 / 1.1 |
| Sonarr /api/v3/episode | 7.8 / 44.8 | 2.7 / 5.5 |

### Real library, Sonarr alone (issue #143)

The change of issue #143 is Sonarr's alone (its decisions and its
schema), so it is measured with `--apps sonarr`: the original Sonarr
beside Unarr's Sonarr, Radarr not started on either side. Its tables do
not replace the two above, which measure Sonarr and Radarr together.
The first run was flagged (the original's warm-up not settled) and is
not written; this one has ten warm-up passes.

Library `real`; Unarr `8db86c9, sha256 f6662db25902`; Sonarr 4.0.20.3014; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 10 warm-up passes; 2026-12-12.

| | Sonarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on its port | 1.50 s | 0.16 s | 9.6× sooner |
| Idle, at the end of the idle window: RSS | 220 MiB | 32 MiB | 86 % |
| Same, anonymous memory | 142 MiB | 11 MiB | 92 % |
| Idle CPU, from minute 5 of the window | 7.0 s/h | 0.4 s/h | 94 % |
| The reads: CPU | 1.08 s | 0.21 s | 81 % |
| The reads: time | 1.03 s | 0.26 s | 75 % |
| Peak anonymous memory during the reads | 203 MiB | 20 MiB | 90 % |
| Anonymous memory at the end of the tail | 204 MiB | 19 MiB | 91 % |
| Idle CPU in the tail, from its first minute | 4.0 s/h | 0.3 s/h | 93 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Sonarr /api/v3/series | 7.4 / 9.3 | 2.7 / 5.5 |
| Sonarr /api/v3/history | 27.3 / 31.6 | 3.3 / 4.0 |
| Sonarr /api/v3/wanted/missing | 3.7 / 5.1 | 2.1 / 2.3 |
| Sonarr /api/v3/calendar | 3.5 / 4.8 | 1.4 / 1.6 |
| Sonarr /api/v3/queue | 1.2 / 1.3 | 0.4 / 1.9 |
| Sonarr /api/v3/episode | 4.2 / 32.0 | 2.0 / 4.0 |

### Scaled library, Sonarr alone (issue #143)

The same, on the scaled library. The run names `83f2275-dirty`: the
documentation changed since `8db86c9`, the binary is the same (its
SHA-256 is that of the real library's run).

Library `scaled`; Unarr `83f2275-dirty, sha256 f6662db25902`; Sonarr 4.0.20.3014; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 10 warm-up passes; 2026-12-12.

| | Sonarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on its port | 1.24 s | 0.16 s | 7.9× sooner |
| Idle, at the end of the idle window: RSS | 247 MiB | 34 MiB | 86 % |
| Same, anonymous memory | 170 MiB | 13 MiB | 92 % |
| Idle CPU, from minute 5 of the window | 6.2 s/h | 0.4 s/h | 93 % |
| The reads: CPU | 7.52 s | 1.54 s | 80 % |
| The reads: time | 7.13 s | 1.62 s | 77 % |
| Peak anonymous memory during the reads | 313 MiB | 28 MiB | 91 % |
| Anonymous memory at the end of the tail | 297 MiB | 21 MiB | 93 % |
| Idle CPU in the tail, from its first minute | 3.3 s/h | 0.4 s/h | 86 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Sonarr /api/v3/series | 186.1 / 235.4 | 39.4 / 46.9 |
| Sonarr /api/v3/history | 51.6 / 66.3 | 19.3 / 21.2 |
| Sonarr /api/v3/wanted/missing | 15.4 / 33.1 | 9.3 / 10.5 |
| Sonarr /api/v3/calendar | 72.2 / 100.9 | 5.6 / 8.0 |
| Sonarr /api/v3/queue | 1.4 / 2.6 | 0.4 / 0.7 |
| Sonarr /api/v3/episode | 4.9 / 36.9 | 2.1 / 3.9 |

Where Unarr is slower than the original, in these tables (whoever updates
the tables updates this list from them, as CLAUDE.md says):

Prowlarr's forced sync into Sonarr and Radarr (milestone 5e, the section
"Prowlarr, Sonarr and Radarr at work" below): 50.5 s against 44.7, the
time of the applications' tests of the new indexers through Prowlarr,
both sides paced by its rate limit. A single run, not repeated. With
Lidarr beside them (the section "The four personalities in one process"
below), 50.59 s against 44.87, the same way; 50.59 against 44.81 without
it, on the same machine that day.

Lidarr's `/album` on the fixture (the section "Lidarr" below, the
`4d97a76` run): 5.8 ms at p50 against 5.5, 6.4 at the maximum against
9.0; the `b28b557` run had it the other way round (4.9 against 6.5 at
p50, 9.2 against 7.8 at the maximum), within what one run tells apart.
On the scaled library (the `4d48f19` run) `/album` too: 88.7 ms at p50
against 84.7, 103.8 at the maximum against 130.7; 85.5 against 88.4 in
the `b28b557` run. #140 does not touch the route.

Lidarr's `/queue` at work (milestone 6b, the section "Lidarr at work"
below): 5 ms against 4 on the fixture, six items, a single run by hand.

Lidarr's requests while `Housekeeping` runs on a library of the
maintainer's size (milestone 6d, the section "Lidarr's homelab clients
and housekeeping" below): the slowest waits 0.09 to 0.16 s, against 0.008
to 0.12 for the original, whose pool of connections reads on while its
housekeepers delete; Unarr's single database thread runs them in turn.
Its `VACUUM`, up to 0.9 s of waiting before, no longer holds the
reads. A write still waits for it, as on the original (up to 1.04 s
against 1.33 on the whole backup), and Unarr's reads queued behind that
write wait with it (up to 0.79 s; the original's go on). Three runs by
hand on each library.

Sonarr alone (the sections "Real library, Sonarr alone" and "Scaled
library, Sonarr alone" above, the `8db86c9` runs of #143): on the real
library `/queue`, 1.9 ms at the maximum against 1.3, a single request,
0.4 ms at p50 against 1.2; on the scaled library no route is slower, at
p50 or at the maximum.

On the real library, none, at p50 or at the maximum: Sonarr's `/episode`
comes closest, 0.8 ms at p50 against 1.1.

On the scaled library, in the `244fcb0` run (#10, section 4, Radarr's
`/movie` and `/collection` kept ready), Sonarr's `/queue` at the maximum:
3.9 ms against 2.5, a single request, 1.1 at p50 against 1.6. Radarr's
`/movie`, slower in the `6d6c2d3` and `2af4641` runs, is 13.4 ms at p50
against 229.0. A single run, not repeated.

The binaries before (`main`) and after the change of the `4bba6eb` runs,
alternated in this container after the runs (before, after, after,
before, each a fresh process with five warm-up passes of the reads and
five measured ones), p50 in ms:

| Route | Real: before | after | Scaled: before | after |
|---|--:|--:|--:|--:|
| Radarr `/movie` | 19.9 | 21.0 | 224.8 | 225.1 |
| Radarr `/history` | 7.8 | 7.7 | 10.7 | 10.8 |
| Radarr `/wanted/missing` | 3.8 | 3.7 | 6.0 | 6.0 |
| Radarr `/calendar` | 3.6 | 3.6 | 10.6 | 10.2 |

Radarr's `/history` and `/blocklist` read a page, its movies and the
movie context in three calls to the database, each waiting for its turn
on the database thread; they now read them in one, as Sonarr's
`/history` does. One request at a time this saves nothing measurable;
what it saves is the waits behind other requests' calls, not measured
here. `/history/since`, which answers every history row since a date,
built the whole list in memory before sending it, as the original does;
it now reads the rows' ids, then reads and encodes them in pages of
1,000 while the answer is sent, as Sonarr's does. The first page is
read before the answer starts, so an error there is still an error
status. On the scaled library, Radarr alone, the binaries before and
after alternated (before, after, after, before, each a fresh process
settled for a minute), `/history/since` from 1900 with its movies, all
50,000 rows: two unmeasured calls, then three, each with the process's
anonymous memory sampled every 20 ms; the cell is the median of the
two processes'.

| Radarr, scaled library | Before | After |
|---|--:|--:|
| `/history`, a page of 20 with movies: p50 | 10.1 ms | 10.1 ms |
| `/history/since`, 50,000 rows with movies: time | 9.77 s | 9.70 s |
| Same: peak anonymous memory above the process's rest | 142 MiB | 6 MiB |

The original Radarr, with the 768 MiB heap limit of the tables, does not
answer that call: it fails with an `OutOfMemoryException` and status
500.

Radarr's `/history` was slower than the original on the real library in
the runs of 2026-11-17 (18.3 ms against 14.2, then 20.1 against 16.4),
and took about as long on the scaled library: most of its time did not
grow with the library. Timed inside the route, on a page of 20 rows with
their movies on the real library, it spent 2.2 ms reading the database,
5.3 ms parsing the rows' release names again, 8.4 ms matching them
against the library's custom formats (62 formats, 503 conditions, 439 of
them regexes) and under a millisecond on the movies and the encoding.
The parser and the conditions spent their time in `fancy-regex`'s
backtracking VM, which runs the patterns with lookarounds (a tenth of
the conditions, most of the parser's) and tries them at every position
of a name; and each row read the conditions' JSON again.

Since `core/faster-title-and-format-matching` both build their regexes
with the engine's seek pre-filter, which first asks a regular
approximation of the pattern, never stricter than the pattern, where a
match can start, and the conditions are decoded once per request (a
`FormatSet`, held by the decision engine's catalog, Radarr's movie
context and Sonarr's route catalog). On the fixtures' release names, a
movie name parses in about 140 µs instead of 260 and the conditions'
regexes take 23 µs instead of 211; the parser's compiled patterns weigh
55.7 MB instead of 51.5 while they are kept (they are let go after five
minutes unused, as before). The engine marks seek experimental: with and
without it, the fixtures' 2,402 distinct release names parse the same
with the movie and the series parser, and their 397 distinct conditions
match the same on the 5,777 names, simplified names and release groups;
`crates/unarr-core/tests/regex_seek.rs` repeats the second check on the
history's names. The binaries before (`main`) and after,
alternated before the `c53a302` runs (before, after, after, before, each
a fresh process with five warm-up passes of the reads and five measured
ones), p50 in ms:

| Route | Real: before | after | Scaled: before | after |
|---|--:|--:|--:|--:|
| Radarr `/history` | 19.1 | 7.5 | 23.9 | 10.9 |
| Radarr `/calendar` | 5.1 | 3.4 | 29.1 | 10.8 |
| Sonarr `/history` | 6.2 | 3.8 | 26.0 | 24.0 |
| Sonarr `/episode` | 2.8 | 2.2 | 3.3 | 2.8 |

Radarr's calendar shows each movie's file with its custom formats. The
other routes of the reads move by less than 10 % either way, queues
aside (under 0.7 ms). Searches, release decisions and imports, which
parse names and match formats too, are not in the reads.

Sonarr's `/wanted/missing`, slower than the original on the scaled
library before `sonarr/scoped-series-reads` (29.6 ms against 20.8), now
reads only the page's series: 11.1 ms against 11.5 in the tables
above.

Sonarr's `/wanted/cutoff` is not in the reads. Until
`sonarr/wanted-cutoff-light-rows` it read every episode with a file in
full (overview, images, ratings) to filter and sort them, and on the
scaled library its unmonitored list was slower than the original's. It
now sorts light rows (the file's quality, the series' profile and the
sort keys) and reads in full only the page it returns; the cutoff search
command reads its candidates the same way. Measured on its own on
2026-11-17, in the container of the `54ecf53` run: the original (one
process, the same heap limit, settled for two minutes), then the `main`
binary before the change and the branch's, alternately (before, after,
after, before), each a fresh process settled for a minute; then 30
unmeasured rounds of the four queries and 30 measured ones, pages of 20
with their series. The cell is the p50 in ms, the median of the two
processes' for the binaries. All three give the same totals: 2,075
monitored and 2,100 unmonitored episodes below the cutoff on the scaled
library, 83 and 84 on the real one.

| `/wanted/cutoff`, p50 ms | Scaled: original | before | after | Real: original | before | after |
|---|--:|--:|--:|--:|--:|--:|
| Monitored, by air date | 75.6 | 72.7 | 10.5 | 10.2 | 3.8 | 2.4 |
| Monitored, by series title | 74.5 | 73.7 | 10.3 | 9.3 | 3.8 | 2.2 |
| Unmonitored, by air date | 65.6 | 72.1 | 9.4 | 9.7 | 3.8 | 2.4 |
| Monitored, page 5 | 77.4 | 72.8 | 10.7 | 9.3 | 3.6 | 2.0 |

Sonarr's `/series` builds the whole library's list, about a megabyte of
JSON on the scaled library. Until `sonarr/series-list-off-async` it
built it on the async workers, which serve every other request
meanwhile; it now builds it on the blocking pool, as Radarr's `/movie`
does. One request at a time it costs the same; under load the list is
served faster and the other requests wait less. Measured on 2026-11-17,
in the container of the `a6e0cc0` run, on the scaled library: the
binaries before and after the change alternately (before, after, after,
before), each a fresh Sonarr-only process settled for a minute, ten
unmeasured rounds, 30 lists one at a time, then four clients asking for
`/series` without pause for 30 s while a fifth asks for `/system/status`
every 50 ms. The cell is the median of the two processes'.

| `/series`, scaled library | Before | After |
|---|--:|--:|
| One at a time: p50 | 47.2 ms | 45.7 ms |
| 4 clients: lists per second | 23.9 | 28.6 |
| 4 clients: p50 of a list | 168.1 ms | 138.0 ms |
| Meanwhile `/system/status`: p50 / p95 / max | 117.4 / 143.8 / 174.5 ms | 88.0 / 114.8 / 137.3 ms |

`/system/status` still waits: it reads a setting from the database,
which answers one call at a time, behind the lists' reads, and the
list's encoding into bytes still runs on the async workers, as Radarr's
`/movie`'s does.

Sonarr's `/queue` read the series catalog (quality profiles, custom
formats) for every answer, even an empty page. Since
`sonarr/empty-queue-catalog` it reads it only for an answer that embeds
an episode (`includeEpisode`, and an item that has one), as Radarr's
queue does. On the empty queue of both fixtures, with the binaries
before and after the change run alternately in the container of the
`f57dd02` run, it went from 1.42 ms to 0.57 on the real library and from
1.59 to 0.39 on the scaled one (the originals, in that run: 1.5 and
1.3).

Radarr's `/calendar` and `/wanted/missing`, slower than the original
before `radarr/calendar-date-range-query`, now ask SQLite for the movies
they show. Since `radarr/movie-context-translations` the routes that show
a page of movies (queue, history, blocklist, wanted, calendar, one movie
and its files) read only those movies' translations, not the whole
library's: on the scaled library `/queue` went from 15.8 ms to 2.2,
`/history` from 40.2 to 27.0 (the original: 32.2), `/wanted/missing`
from 20.1 to 5.8 (21.7) and `/calendar` from 43.1 to 28.8 (102.6).
`/movie` still reads and encodes the whole library, as the original does.
Since `radarr/empty-queue-context` a queue page with no movie, such as
the empty queue of both fixtures, reads no movie context at all (root
folders, quality profiles, custom formats, two settings): `/queue` went
from 2.2 ms to 0.3 on the scaled library (the original: 1.4) and from
2.1 to 0.3 on the real one (1.5).

Unarr's peak anonymous memory during the reads on the scaled library
goes from about 140 MiB to about 260 from one run to the next (140, 196,
257, 261, 205, 196, 202, 249 and 195 in the last nine), and the code is not
what decides it.
glibc gives a thread that allocates under contention an arena of its
own, so a large answer (Radarr's `/movie`, 2,123 movies) built on a
thread whose arena has not served one since the last trim makes that
arena grow too; the scheduler's trim, every 30 s, gives the pages back;
the more arenas have grown, the higher the peak. One process of the
`f251780` binary, whose run gave 257, gave 195, 142, 146, 145, 140 and
206 MiB in six passes. The idle and tail rows are not affected: a trim
has run by then.

Capping the arenas would fix the swing, but it costs far more than it
saves, so `unarrd` leaves glibc's default (8 per core): the maintainer's
decision, with the options weighed, is `docs/DESIGN.md` section 21.2. Measured on
2026-11-16, in another 4-core x86-64 container than the tables above,
with the `749a330` binary on the scaled library: three fresh processes
per setting; per process three cycles of 5 warm-up passes and a measured
pass of the reads (memory sampled every 0.2 s), then 4 and 8 parallel
clients for 60 s each over the ten routes of the reads, as the web
interface sends several requests at once.

| `MALLOC_ARENA_MAX` | unset | 4 | 2 | 1 |
|---|--:|--:|--:|--:|
| Peak during a pass, min / median / max | 137 / 193 / 200 MiB | 133 / 143 / 192 MiB | 131 / 140 / 190 MiB | 124 / 127 / 129 MiB |
| 4 clients: requests per second | 57.4 | 47.2 (−18 %) | 30.5 (−47 %) | 13.7 (−76 %) |
| 4 clients: p50 / p95, all routes | 36 / 301 ms | 43 / 358 ms | 48 / 644 ms | 71 / 1,790 ms |
| 4 clients: peak anonymous memory | 357-418 MiB | 349-373 MiB | 295-336 MiB | 230-251 MiB |
| 8 clients: requests per second | 61.2 | 38.2 (−38 %) | 27.7 (−55 %) | 14.0 (−77 %) |
| 8 clients: p50 / p95, all routes | 76 / 440 ms | 94 / 818 ms | 125 / 1,138 ms | 241 / 2,713 ms |
| 8 clients: peak anonymous memory | 422-532 MiB | 408-459 MiB | 335-426 MiB | 268-288 MiB |
| Idle after the load, anonymous / RSS | 61 / 80 MiB | 58 / 76 MiB | 59 / 78 MiB | 68 / 87 MiB |

One request at a time, the latency is the same in every setting (Radarr
`/movie` 215-224 ms at p50). Under concurrent requests the threads queue
on the arena locks: even 4 arenas cost a fifth to two fifths of the
throughput, and only one arena makes the sequential peak stable, at a
quarter of the throughput. Two and four arenas still reach 190 MiB in
some passes.

Four or eight clients that never pause are more than Unarr meets: it has
one user, whose browser sends a burst of requests when a page opens and
nothing until the next click. The same binary, setup and container,
loaded that way: bursts of 4 to 6 parallel requests, the app's main list
(`/series` or `/movie`) and some of queue, history, wanted, calendar and
`system/status`, then a pause of 2 to 5 s, for 5 minutes; three fresh
processes per setting, the same seeded bursts for each, 246-247 bursts
in all. A page load is the time to the last answer of its burst.

| `MALLOC_ARENA_MAX` | unset | 4 | 2 | 1 |
|---|--:|--:|--:|--:|
| Sonarr page load, p50 / p95 | 76 / 100 ms | 78 / 108 ms | 81 / 106 ms | 88 / 131 ms |
| Radarr page load, p50 / p95 | 252 / 311 ms | 260 / 315 ms | 280 / 347 ms | 294 / 346 ms |
| Peak anonymous memory, per process | 205-207 MiB | 217-265 MiB | 186-192 MiB | 131 MiB |
| Median anonymous memory, per process | 140-144 MiB | 143-158 MiB | 136-141 MiB | 127-130 MiB |

For one user the cost is smaller, and so is the saving: one arena makes a
page load 16-17 % slower at p50 (40 ms on Radarr's movie index) to keep
the peak 75 MiB lower for the seconds before the next trim; four arenas
cost 3 % and save nothing. On the NAS's 16 GB neither is worth a cap.
The largest peaks come from concurrent requests, and what would lower
them is answers that allocate less (`/movie` and `/series` built whole
before they are sent), not fewer arenas. Not measured: the ARM64 NAS.

All of this is about glibc, the allocator of a `cargo build` on Linux
and of these tables. Who runs a glibc build and prefers the lower peak can
set `MALLOC_ARENA_MAX=1` in the environment, without a change to the code.
The Docker image holds a static musl build, whose allocator is jemalloc:
the next section.

### Prowlarr (milestone 5a, read-only)

`scripts/compare-originals.py` does not cover Prowlarr yet: it starts the
original Sonarr and Radarr and Unarr with those two personalities, and
its reads are theirs. Until it takes Prowlarr (its search and sync are
milestones 5b and 5e, and its reads should include them), Prowlarr was
measured by hand on 2026-12-02 in the cloud session, on the anonymised
fixture (20 indexers, 21,185 history rows): Unarr's release build at
`prowlarr/phase-5a-readonly`, glibc's allocator, against the original
3.1.0.5799 run by `make prowlarr` (the mock its only way out, as when it
records). Each side started, idle three minutes, then four reads twice
(`/indexer`, `/indexer/schema`, a page of history, `/indexerstats`), RSS
and anonymous memory from `/proc/<pid>/smaps_rollup`, MiB:

| | Prowlarr 3.1.0 | Unarr, Prowlarr alone | Unarr, the three in one process | Unarr, Sonarr and Radarr |
|---|--:|--:|--:|--:|
| Idle, after three minutes: RSS / anonymous | 303 / 172 | 24 / 7 | 63 / 34 | 59 / 30 |
| After the reads: RSS / anonymous | 365 / 226 | 32 / 10 | 62 / 36 | |

| Second call, s | Prowlarr 3.1.0 | Unarr |
|---|--:|--:|
| `/indexer` | 0.021 | 0.020 |
| `/indexer/schema` (583 definitions, 8.5 MB) | 0.630 | 0.391 |
| `/history?page=1&pageSize=50` | 0.006 | 0.002 |
| `/indexerstats` | 0.319 | 0.156 |

Prowlarr adds 4 MiB at rest to the process that serves Sonarr and
Radarr. Not measured yet: CPU, start times, the scaled library (there is
no scaled Prowlarr fixture), and anything Prowlarr does at work (search,
the served feeds, the sync), which it does not do until 5b.

### Prowlarr at work (milestone 5b)

Measured by hand again on 2026-12-02 in the cloud session, the same way:
the original 3.1.0.5799 from `make prowlarr` with the mock as its proxy
(`SHELL_VIA_MOCK=1`), Unarr's release build at
`prowlarr/phase-5b-search` running Prowlarr alone, glibc's allocator, the
mock as its HTTP proxy (Settings > General) and the fixture's download
clients at the mock (`golden/setup.sql`). Each idle three minutes, then
the same eight requests twice, the second timed: the served `t=caps`, the
RSS and the searches Sonarr and Radarr send, a Torznab search, a download
by redirect and one through Prowlarr, and Prowlarr's own search across
its eleven Usenet indexers. MiB, from `/proc/<pid>/smaps_rollup`:

| | Prowlarr 3.1.0 | Unarr, Prowlarr alone |
|---|--:|--:|
| Idle, after three minutes: RSS / anonymous | 307 / 171 | 24 / 9 |
| After the requests: RSS / anonymous | 344 / 194 | 31 / 14 |

| Second call, s | Prowlarr 3.1.0 | Unarr |
|---|--:|--:|
| `/1/api?t=caps` | 0.006 | 0.002 |
| Sonarr's RSS, `/1/api?t=tvsearch` | 1.964 | 1.927 |
| Sonarr's search by TVDB id | 1.988 | 1.993 |
| A Torznab search by TVDB id | 0.024 | 0.006 |
| Radarr's search by IMDb and TMDB id | 1.949 | 1.981 |
| `/{id}/download`, Usenet (a redirect) | 0.007 | 0.002 |
| `/{id}/download`, a torrent through Prowlarr | 0.011 | 0.004 |
| `/api/v1/search`, eleven Usenet indexers | 1.964 | 1.975 |

The searches of about two seconds are the original's rate limit, two
seconds between two requests to one indexer, which Unarr keeps (DESIGN.md
section 24): the timed call is the second to that indexer. Not measured:
CPU, the scaled library (there is no scaled Prowlarr fixture), the sync
(5e).

### Prowlarr at work (milestone 5c)

Measured by hand on 2026-12-03 in the cloud session, as for 5b: the
original 3.1.0.5799 from `make prowlarr` with the mock as its proxy
(`SHELL_VIA_MOCK=1`), Unarr's release build at `6087468` running Prowlarr
alone on a copy of the same fixture, glibc's allocator, the mock as its
HTTP proxy (Settings > General, certificate validation off for the
mock's certificate). Unarr ran while the original was idle beside it,
the mock serving both. Each idle three minutes, then the same seven
requests twice, the second timed: the served `t=caps` of a Cardigann
indexer, LimeTorrents' RSS (an HTML definition), a search on The Pirate
Bay (a JSON definition), on Knaben (the native indexer), on Il Corsaro
Blu (a login, made-up credentials, through FlareSolverr), Sonarr's
search on EZTV (through FlareSolverr), and Prowlarr's own search across
the eight. The two answered the same number of releases. MiB, from
`/proc/<pid>/smaps_rollup`:

| | Prowlarr 3.1.0 | Unarr, Prowlarr alone |
|---|--:|--:|
| Idle, after three minutes: RSS / anonymous | 417 / 282 | 28 / 9 |
| After the requests: RSS / anonymous | 455 / 303 | 37 / 17 |

| Second call, s | Prowlarr 3.1.0 | Unarr |
|---|--:|--:|
| `/22/api?t=caps` (Cardigann) | 0.003 | 0.001 |
| LimeTorrents' RSS (HTML) | 0.023 | 0.007 |
| The Pirate Bay, a search (JSON) | 0.014 | 0.009 |
| Knaben, a search | 0.010 | 0.004 |
| Il Corsaro Blu, a search (login, FlareSolverr) | 0.018 | 0.017 |
| EZTV, Sonarr's search (FlareSolverr) | 1.836 | 1.939 |
| `/api/v1/search`, eight indexers | 2.001 | 2.002 |

The calls of about two seconds wait for the indexer's rate limit, as in
5b: the timed call is the second to that indexer. The original's idle
memory is 110 MiB above 5b's: with the Definitions folder filled and
Cardigann indexers enabled it holds the parsed definitions; Unarr parses
a definition when an indexer needs it and keeps it. Not measured: CPU,
the scaled library (there is no scaled Prowlarr fixture), the sync (5e).

### Prowlarr, Sonarr and Radarr at work (milestone 5e)

Measured on 2026-12-21 in the cloud session by `scripts/compare-prowlarr.py`
(`make compare-prowlarr`), one side at a time on the same machine: the
original Prowlarr 3.2.1.5871, Sonarr 4.0.20.3014 and Radarr 7.0.3.10918,
three processes (`GOLDEN_APPS=1 scripts/prowlarr-fixture.sh shell` with
the sync suite's setup), against Unarr's release build at `ebba302`,
glibc's allocator, the three personalities in one process. Prowlarr's
fixture (20 indexers, 21,185 history rows), Sonarr's and Radarr's real
libraries; the mock the only way out of both
sides, the applications reached through it as `sonarr.test` and
`radarr.test`, Lidarr the mock's. Each side idle three minutes, then a
forced `ApplicationIndexerSync` timed to its end, then a search with no
indexer named (all twenty) twice, the second timed. The two sides left
the same indexers in the applications (Sonarr 21, Radarr 11) and returned
the same 17 releases. RSS and anonymous memory summed over the side's
processes, from `/proc/<pid>/smaps_rollup`:

| | The originals (three processes) | Unarr (one process) |
|---|--:|--:|
| Idle, after 180 s: RSS / anonymous, MiB | 910 / 549 | 52 / 22 |
| Idle CPU, s/h | 121.6 | 2.0 |
| A forced sync (`ApplicationIndexerSync`), s | 44.73 | 50.53 |
| CPU of the sync, s | 21.05 | 1.09 |
| After the sync: RSS / anonymous, MiB | 1093 / 690 | 80 / 47 |
| A search fanned out to every indexer, second call, s | 1.98 | 2.00 |
| Releases it returned | 17 | 17 |
| CPU of the two searches, s | 1.32 | 0.08 |
| After the searches: RSS / anonymous, MiB | 1098 / 693 | 81 / 47 |

The sync's time is the applications': each new indexer is tested by the
application that receives it, through Prowlarr, and Prowlarr's rate limit
of two seconds per indexer paces those tests on both sides. Unarr's is
5.8 s longer, in the list of what is slower above; its CPU is 19 times
lower. The search of about two seconds is the rate limit too, as in 5b:
the timed call is the second to each indexer. The originals' idle CPU
includes the three .NET runtimes' start-up work in the first minutes. A
single run, not repeated. The run of 2026-12-03, with Prowlarr 3.1.0.5799
(in the History table), measured 914 / 560 MiB against 50 / 20 at rest,
and the sync 43.95 s against 50.40.

### Lidarr

`make compare-originals APPS=lidarr`, Lidarr 3.1.6.5079 alone against
Unarr with `--personalities lidarr`, by the method above. The fixture
measured on 2026-12-12 in the cloud session at `4d97a76`, the scaled
library at `4d48f19` (the same binary), both on
`lidarr/interactive-search-speed` (#140), with 12 warm-up passes (the
fixture's run with 5 did not settle). The fixture: 9 artists, 3,199 tracks, 311 files. The scaled
library: 180 artists, 63,980 tracks, 6,220 files, 50,000 history rows.

#### Lidarr's fixture (9 artists)

Library `real`; Unarr `4d97a76, sha256 711fbef9b740`; Lidarr 3.1.6.5079; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 12 warm-up passes; 2026-12-12.

| | Lidarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on its port | 1.17 s | 0.20 s | 5.8× sooner |
| Idle, at the end of the idle window: RSS | 252 MiB | 29 MiB | 88 % |
| Same, anonymous memory | 116 MiB | 10 MiB | 91 % |
| Idle CPU, from minute 5 of the window | 8.3 s/h | 0.4 s/h | 95 % |
| The reads: CPU | 1.87 s | 0.44 s | 76 % |
| The reads: time | 1.87 s | 0.50 s | 73 % |
| Peak anonymous memory during the reads | 162 MiB | 17 MiB | 89 % |
| Anonymous memory at the end of the tail | 160 MiB | 12 MiB | 92 % |
| Idle CPU in the tail, from its first minute | 3.3 s/h | 0.3 s/h | 91 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Lidarr /api/v1/artist | 6.9 / 8.5 | 2.6 / 3.7 |
| Lidarr /api/v1/album | 5.5 / 9.0 | 5.8 / 6.4 |
| Lidarr /api/v1/history | 34.5 / 58.7 | 5.7 / 7.6 |
| Lidarr /api/v1/wanted/missing | 6.8 / 8.2 | 2.6 / 3.4 |
| Lidarr /api/v1/wanted/cutoff | 10.1 / 12.6 | 3.6 / 5.6 |
| Lidarr /api/v1/calendar | 3.4 / 4.1 | 1.5 / 1.8 |
| Lidarr /api/v1/queue | 1.2 / 1.5 | 0.4 / 0.7 |
| Lidarr /api/v1/album?artistId= | 3.4 / 7.6 | 1.6 / 2.7 |
| Lidarr /api/v1/track?artistId= | 20.8 / 182.5 | 1.0 / 2.1 |
| Lidarr /api/v1/trackfile?artistId= | 3.9 / 7.2 | 1.2 / 1.7 |

#### Lidarr's scaled library (180 artists)

Library `scaled`; Unarr `4d48f19, sha256 711fbef9b740`; Lidarr 3.1.6.5079; first start 300 s, idle 900 s, tail 300 s; .NET heap limit 768 MiB; 12 warm-up passes; 2026-12-12.

| | Lidarr | Unarr | Less |
|---|--:|--:|--:|
| First answer on its port | 1.24 s | 0.14 s | 8.6× sooner |
| Idle, at the end of the idle window: RSS | 258 MiB | 36 MiB | 86 % |
| Same, anonymous memory | 122 MiB | 15 MiB | 88 % |
| Idle CPU, from minute 5 of the window | 8.6 s/h | 0.4 s/h | 95 % |
| The reads: CPU | 8.75 s | 3.50 s | 60 % |
| The reads: time | 8.05 s | 3.67 s | 54 % |
| Peak anonymous memory during the reads | 271 MiB | 69 MiB | 74 % |
| Anonymous memory at the end of the tail | 217 MiB | 15 MiB | 93 % |
| Idle CPU in the tail, from its first minute | 4.3 s/h | 0.3 s/h | 93 % |

| p50 / max, ms | Originals | Unarr |
|---|--:|--:|
| Lidarr /api/v1/artist | 88.4 / 152.9 | 33.6 / 40.8 |
| Lidarr /api/v1/album | 84.7 / 130.7 | 88.7 / 103.8 |
| Lidarr /api/v1/history | 51.2 / 62.0 | 15.4 / 17.7 |
| Lidarr /api/v1/wanted/missing | 21.6 / 27.4 | 13.3 / 15.5 |
| Lidarr /api/v1/wanted/cutoff | 53.7 / 55.7 | 15.6 / 19.1 |
| Lidarr /api/v1/calendar | 29.7 / 48.6 | 9.2 / 10.0 |
| Lidarr /api/v1/queue | 1.3 / 1.8 | 0.6 / 0.8 |
| Lidarr /api/v1/album?artistId= | 3.6 / 8.8 | 1.5 / 2.8 |
| Lidarr /api/v1/track?artistId= | 20.9 / 139.1 | 0.9 / 2.2 |
| Lidarr /api/v1/trackfile?artistId= | 6.6 / 10.2 | 1.5 / 2.2 |

On both libraries Lidarr's idle cost is half Sonarr's and Radarr's
together, and Unarr's Lidarr holds about 30 MiB at rest. `/track` of an
artist, the original's slowest read in 6a, stays the widest gap: 20.9 ms
at p50 against 0.9 on the scaled library, 139.1 at the maximum. `/album`,
every album with its releases and statistics, is the narrowest, and
slower at p50: 88.7 ms against 84.7 on the scaled library.

### Lidarr by hand (milestone 6a, read-only)

Before the script covered Lidarr, it was measured by hand on 2026-12-08
in the cloud session. The original 3.1.6.5079, run by `make lidarr` with the mock
its only way out, against Unarr's release build at `d74c33d`
(`lidarr/phase-6a-read-only`), glibc's allocator, Lidarr alone. Two
libraries:

- the fixture in the tree: 9 artists, 36 albums, 3,199 tracks, 311 files;
- the maintainer's whole backup, anonymised, which stays under `.cache`:
  96 artists, 1,520 albums, 251,915 tracks, 4,726 files.

Each side started, idled three minutes, then made ten reads twice; the
second call is timed. RSS and anonymous memory come from
`/proc/<pid>/smaps_rollup`, in MiB:

| | Lidarr 3.1.6, fixture | Unarr, fixture | Lidarr 3.1.6, whole backup | Unarr, whole backup |
|---|--:|--:|--:|--:|
| Idle, after three minutes: RSS / anonymous | 274 / 135 | 30 / 10 | 281 / 142 | 30 / 10 |
| Just after the reads: RSS / anonymous | 327 / 183 | 37 / 17 | 484 / 338 | 100 / 79 |

| Second call, s | Lidarr, fixture | Unarr, fixture | Lidarr, whole backup | Unarr, whole backup |
|---|--:|--:|--:|--:|
| `/artist` | 0.013 | 0.004 | 0.108 | 0.052 |
| `/album` (all of them) | 0.015 | 0.008 | 0.568 | 0.217 |
| `/artist/{id}` | 0.006 | 0.002 | 0.009 | 0.005 |
| `/track?artistId=` (the artist with the most tracks) | 0.341 | 0.003 | 4.972 | 0.044 |
| `/trackfile?artistId=` | 0.011 | 0.003 | 0.011 | 0.003 |
| `/wanted/missing`, a page by release date | 0.019 | 0.004 | 0.019 | 0.007 |
| `/wanted/cutoff`, a page | 0.018 | 0.006 | 0.036 | 0.008 |
| `/calendar`, thirty years | 0.043 | 0.006 | 0.093 | 0.015 |
| `/history`, a page with artist and album | 0.051 | 0.011 | 0.053 | 0.012 |
| `/qualityprofile` | 0.003 | 0.001 | 0.003 | 0.001 |

On the whole backup, `/album` answers 1,520 albums with their releases
and statistics. Unarr streams that answer, and the peak it leaves is
handed back to the system by Lidarr's trim timer, every 30 seconds. The
row "just after the reads" is taken before that timer runs.

Importing the whole backup takes 2.3 to 2.7 s, with a 30 MiB peak.
Importing the fixture takes about 15 ms.

Idle memory of one process (`unarrd`), three minutes after start, on the
fixtures in the tree:

| `--personalities` | RSS / anonymous, MiB |
|---|--:|
| `sonarr,radarr,prowlarr` | 68 / 37 |
| `sonarr,radarr,prowlarr,lidarr` | 74 / 42 |
| `lidarr` alone | 30 / 10 |

Lidarr adds 6 MiB at rest (5 of it anonymous) to the process that serves
the other three. The original Lidarr alone takes 274 MiB on the same
fixture.

CPU, start times and the scaled fixture were not measured by hand: the
section "Lidarr" above has them, from the script. The whole backup stays
a hand measure: it is not in the tree.

### Lidarr at work (milestone 6b, acquisition)

Measured by hand on 2026-12-08 in the cloud session, as 6a's reads: the
original 3.1.6.5079 by `make lidarr`, then Unarr's release build at
`2d2936c` (`lidarr/phase-6b-acquisition`) with `--personalities lidarr`,
each on the fixture in the tree with `scripts/mock-servarr.py` on 18989.
On each side, the requests of `golden-acquisition` created the mock's
music indexers (Newznab and Torznab) and download clients (NZBGet and
qBittorrent); the side idled two minutes; then an RSS sync, an album
search (LateNightTales, 1342) and an artist search (Nothing But Thieves,
51) ran as commands, each timed from its `POST` to its completion, and
four reads were made twice, the second timed. CPU is the process's user
and system time over that work. Memory from `/proc/<pid>/smaps_rollup`,
in MiB:

| | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| Idle, after two minutes: RSS / anonymous | 302 / 155 | 41 / 15 |
| After the commands and the reads: RSS / anonymous | 368 / 208 | 47 / 22 |
| CPU over the commands and the reads, s | 6.06 | 0.17 |

| Seconds | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| `RssSync`, 7 reports | 6.53 | 0.05 |
| `AlbumSearch`, one grab | 2.32 | 0.05 |
| `ArtistSearch`, no grab | 3.89 | 0.05 |
| `/release?albumId=470` (interactive search) | 1.970 | 0.014 |
| `/release?artistId=27` | 4.108 | 0.023 |
| `/queue`, a page with artist and album | 0.004 | 0.005 |
| `/history`, a page with artist and album | 0.037 | 0.012 |

The original ran with its scheduled tasks frozen, so its timed RSS sync
grabbed the three reports (Always Ascending, Remixes, Typhoons). Unarr's
scheduled RSS sync ran at its start and grabbed the same three, in 91 ms;
the timed one found them in the queue and grabbed none. The fixture's
sixteen indexers point at `.invalid` hosts on both sides and fail at
once.

`/queue` is the one read where Unarr is not faster: 5 ms against 4, six
items, within what one run tells apart.

Not measured: the scaled library and a run repeated (`REPEAT`). The
script's reads (the section "Lidarr" above) do not include the commands.

### Lidarr's search on a large library (#140)

An interactive search took 16 s on the maintainer's library (251,915
tracks, 4,726 files), every indexer answered from Prowlarr's cache, and
held every other request meanwhile. Reproduced on 2026-12-12 in the cloud
session with fake data, the library and releases of
`crates/unarr-core/tests/lidarr_search_scale.rs` with 160 tracks per
release in place of 10: 40 artists with four aliases each, one of them
with 200 albums, 3 releases an album, 245,760 tracks, 3,000 track files;
310 releases as sixteen mock indexers would list them (the searched
album, the artist's other albums, its name misspelt, discographies, other
artists by name and by alias, artists not in the library, titles that do
not parse). The decisions were made in the release test binary, three
times each, at `9453259` (before) and on `lidarr/interactive-search-speed`
(after), with a probe asking the database `SELECT 1` every millisecond
meanwhile. Not compared with the original Lidarr: the fake library is
Unarr's own.

| 310 releases, 245,760 tracks | Before | After |
|---|--:|--:|
| The decisions, s (three runs) | 18.75 / 18.34 / 19.11 | 0.24 / 0.20 / 0.21 |
| The longest a request waited for the database, s | 18.75 / 18.34 / 19.11 | 0.062 / 0.046 / 0.045 |
| Statements run (the test's library, 10 tracks a release) | about 6,700 | 165 |

Before, the lookup was called 6,300 times (3,298 track files, 1,871
missing tracks, 733 histories, 212 blocklists, 182 discographies of
three statements each), whence the 6,700. 1,871 of the statements asked whether an album has a track
without a file, each through the index of every track without a file of
the library: 0.6 ms each with 15,600 tracks, about 10 ms with 246,000,
and all of it on the database thread. After, the search reads the
library in one call, then one per other artist its releases map to
(about 8 statements each, whatever the number of releases), and decides
between the calls; the last table row is the bound
`a_search_reads_the_library_a_bounded_number_of_times` holds. The RSS
sync, the album and artist searches and pushed releases decide the same
way. The decisions are the same as before on the reproduction (the test's
golden).

### Lidarr's tag reading (milestone 6c, first half)

Measured by hand on 2026-12-08 in the cloud session: the original
3.1.6.5079 by `scripts/lidarr-fixture.sh shell`, then Unarr's release
build at `32a2a4c` (`lidarr/phase-6c-import-identification`) with
`--personalities lidarr`, each on the fixture in the tree. One clip
(`tests/fixtures/music/tagged`, track 1) was put at the path of track file
207, so that `trackfile/207` reads real tags on both sides; its
`audioTags` are equal. The route was asked 21 times after a first request,
the median kept. Memory from `/proc/<pid>/smaps_rollup`, in MiB, after
about two minutes idle:

| | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| Idle: RSS / anonymous | 268 / 128 | 37 / 14 |
| `/trackfile/207`, tags read from the file, median, ms | 3.7 | 0.95 |

Not measured: identification and fingerprinting at work, which need the
import pipeline of the second half.

### Lidarr's import at work (milestone 6c, second half)

Measured by hand on 2026-12-09 in the cloud session: the original
3.1.6.5079 by `scripts/lidarr-fixture.sh shell`, then Unarr's release
build at `398b693` (`lidarr/phase-6c-import-rename`) with
`--personalities lidarr`, `UNARR_METADATA_UPSTREAM` and the original's own
`fpcalc`, each on the fixture in the tree with `scripts/mock-servarr.py`
on 18989 and `/music` and `/downloads` emptied. On each side the process
idled two minutes, then the requests of `golden-import` were replayed
(`scripts/record-golden.py`): the tagged download imported, the upgrade
and the untagged download refused, the manual import, the rename and
retag previews, the disk scan, the notifications; both ended with the
same track files. CPU is the process's user and system time over the
replay, whose 100 s are mostly its pauses. Memory from
`/proc/<pid>/smaps_rollup`, in MiB:

| | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| Idle, after two minutes: RSS / anonymous | 255 / 120 | 37 / 13 |
| After the replay: RSS / anonymous | 371 / 208 | 47 / 20 |
| CPU over the replay, s | 7.47 | 0.34 |

| Command, seconds as the command reports them | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| `RefreshMonitoredDownloads`, four tagged tracks imported | 0.029 | 0.005 |
| `RefreshMonitoredDownloads`, the upgrade refused | 0.013 | 0.003 |
| `RefreshMonitoredDownloads`, the untagged clips fingerprinted and refused | 0.014 | 0.004 |
| `ManualImport`, four tracks | 0.049 | 0.004 |
| `RescanFolders`, one artist | 0.394 | 0.021 |

Not measured: a run repeated, and a library larger than the fixture.

### Lidarr's library at work (milestone 6d, first half)

Measured by hand on 2026-12-09 in the cloud session: the original
3.1.6.5079 by `scripts/lidarr-fixture.sh shell`, then Unarr's release
build at `f828a71` (`lidarr/phase-6d-library`) with
`--personalities lidarr` and `UNARR_METADATA_UPSTREAM`, each on the
fixture in the tree with `golden-retag/setup.sh` run on it, with
`scripts/mock-servarr.py` on 18989 (the original's proxy, Unarr's
metadata server) and `/music` emptied. On each side the process idled two
minutes, then the requests of `golden-library` and `golden-retag` were
replayed (`scripts/record-golden.py`), 89 of them: lookups, an artist and
an album added, refreshes, edits, a move, the editors, deletions, then the
retag previews and two `RetagFiles`. Both answered every request with the
same status, and the FLAC and MP3 files Unarr wrote are those the
original wrote. CPU is the process's user and system time over the
replay, whose 100 s are mostly its pauses. Memory from
`/proc/<pid>/smaps_rollup`, in MiB:

| | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| Idle, after two minutes: RSS / anonymous | 262 / 122 | 35 / 11 |
| After the replay: RSS / anonymous | 378 / 213 | 44 / 16 |
| CPU over the replay, s | 13.4 | 0.95 |

| Command, seconds as the command reports them | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| `RefreshArtist`, The Glove (an artist of the fixture) | 0.361 | 0.192 |
| `RefreshAlbum`, one album | 0.070 | 0.009 |
| `RetagFiles`, nine files (Unarr writes the six FLAC and MP3 ones, leaves M4A, WMA and WavPack) | 0.169 | 0.027 |
| `RetagFiles` with scrubbing, two files | 0.071 | 0.009 |

Not measured: a run repeated, a library larger than the fixture, the
settings writes (`golden-settings`), each of which is a single request.

### Lidarr's homelab clients and housekeeping (milestone 6d, second half)

Measured by hand on 2026-12-09 in the cloud session: the original
3.1.6.5079 by `scripts/lidarr-fixture.sh shell`, then Unarr's release
build at `9824802` (`lidarr/phase-6d-homelab`) with
`--personalities lidarr`, `UNARR_METADATA_UPSTREAM` and the original's own
`fpcalc`, each on the fixture in the tree with `scripts/mock-servarr.py`
on 18989 and `/music` and `/downloads` emptied. On each side the process
idled two minutes, then the requests of `golden-clients` were replayed
(`scripts/record-golden.py`): what Unpackerr, its import hook,
`check-downloads` and Cleanuparr ask, a grab and its import refused then
imported by hand, a stalled download removed and searched again, `parse`,
Mark as failed, the track file editor. Both answered every request with
the same status (re-run after the hook's requests were put in its own
order). CPU is the process's user and system time over the
replay, whose 67 s are mostly its pauses. Memory from
`/proc/<pid>/smaps_rollup`, in MiB:

| | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| Idle, after two minutes: RSS / anonymous | 256 / 120 | 39 / 15 |
| After the replay: RSS / anonymous | 435 / 272 | 82 / 51 |
| CPU over the replay, s | 6.71 | 0.30 |

| Command, seconds as the command reports them | Lidarr 3.1.6 | Unarr |
|---|--:|--:|
| `RefreshMonitoredDownloads`, the untagged clips refused | 0.032 | 0.004 |
| `ManualImport` of the hook, four files imported | 0.176 | 0.009 |
| `AlbumSearch` of Cleanuparr, the fixture's indexers unreachable | 0.358 | 0.210 |

Housekeeping on a library of the maintainer's size: the Lidarr fixture
grown 80 times (`scripts/scale-fixture.py --app lidarr --factor 80`: 720
artists, 2,880 albums, 255,920 tracks, 24,880 files, 50,000 history rows;
210 MB for the original, 190 MB once Unarr imported it, against the
backup's 284 MB and 251,915 tracks). A `Housekeeping` command posted, and
`GET /api/v1/tag` asked every 50 ms while it ran; the slowest of those
answers is what a request waits behind the command:

| Grown fixture (255,920 tracks) | Lidarr 3.1.6 | Unarr before | Unarr after |
|---|--:|--:|--:|
| `Housekeeping`, s | 1.12 | 0.89 | 0.96 to 1.08 |
| The slowest request meanwhile, s | 0.009 | 0.865 | 0.094 to 0.152 |

The maintainer's whole backup, anonymised (`.cache/lidarr/full`, 251,915
tracks; 295 MB for the original, 276 MB once Unarr imported it), three
runs each, after the fix; Unarr's `VACUUM` alone on it, what every request
waited behind before, takes 0.87 to 0.92 s:

| Whole backup | Lidarr 3.1.6 | Unarr after |
|---|--:|--:|
| `Housekeeping`, s | 1.22 to 1.36 | 1.22 to 1.28 |
| The slowest request meanwhile, s | 0.008 to 0.120 | 0.129 to 0.162 |

The same, with writes in the mix: besides the `GET /api/v1/tag` every
50 ms, a tag created and deleted every 50 ms (`POST` then `DELETE
/api/v1/tag`); three runs of the original, five of Unarr over two starts:

| Whole backup, reads and writes | Lidarr 3.1.6 | Unarr after |
|---|--:|--:|
| `Housekeeping`, s | 1.13 to 1.37 | 0.99 to 1.15 |
| The slowest write meanwhile, s | 1.23 to 1.33 | 0.64 to 1.04 |
| The slowest read meanwhile, s | 0.004 to 0.134 | 0.58 to 0.79 |

A write waits for the `VACUUM` on both, which holds SQLite's write lock
for its whole run: on the original, for the whole housekeeping. Unarr's
waits on its database thread (the busy timeout is 60 s, as long as a
`VACUUM` may last on a NAS; before, 5 s, and a transaction that had read
first failed at once), so the reads queued behind that write wait with
it; the original's reads go on through its pool of connections. One
first run on Unarr, not repeated in the five others, lasted 11.8 s, its
slowest read 7.2 s and its slowest write 11.7 s; it is left out above.

Unarr's `VACUUM` ran on its one database thread, so every request queued
behind it; the original's reads go on through its pool of connections. It now runs on a connection of its own, and in WAL
mode the reads go on (`Db::vacuum_aside`) unless a write comes, as
above; what is left otherwise is the housekeepers' own deletes. On the
NAS's Cortex-A72 both columns are some times longer.

Idle memory of one process (`unarrd`), three minutes after start, on the
fixtures in the tree: `--personalities sonarr,radarr,prowlarr,lidarr`
69 / 37 MiB (RSS / anonymous; 74 / 42 at 6a).

Not measured: a run repeated, and the clients' replay on the scaled
library.

### The four personalities in one process

Measured on 2026-12-18 in the cloud session by `scripts/compare-prowlarr.py
--lidarr` (`make compare-prowlarr LIDARR=1`), as in milestone 5e above,
with Lidarr added on both sides: the original Prowlarr 3.1.0.5799, Sonarr
4.0.20.3014, Radarr 7.0.3.10918 and Lidarr 3.1.6.5079, four processes
(Lidarr from `scripts/lidarr-fixture.sh shell`, its own mock its only way
out), against Unarr's release build of `main` at `4ff044b` (this branch
changes only the script), glibc's allocator, `--personalities
sonarr,radarr,prowlarr,lidarr` in one process. Prowlarr's fixture (20
indexers), Sonarr's and Radarr's real libraries, Lidarr's fixture (9
artists). Lidarr only idles beside the others: Prowlarr's sync still goes
to the mock's `lidarr.test` on both sides. The two sides left the same
indexers in the applications (Sonarr 21, Radarr 11) and returned the same
17 releases. RSS and anonymous memory summed over the side's processes,
from `/proc/<pid>/smaps_rollup`:

| | The originals (four processes) | Unarr (one process) | Less |
|---|--:|--:|--:|
| Idle, after 180 s: RSS, MiB | 960 | 57 | 94 % |
| Same, anonymous memory, MiB | 475 | 24 | 95 % |
| Idle CPU, s/h | 107.6 | 2.6 | 98 % |
| A forced sync (`ApplicationIndexerSync`), s | 44.87 | 50.59 | 13 % more |
| CPU of the sync, s | 22.12 | 1.11 | 95 % |
| After the sync: RSS / anonymous, MiB | 1233 / 700 | 85 / 50 | 93 % / 93 % |
| A search fanned out to every indexer, second call, s | 1.97 | 1.99 | 1 % more |
| Releases it returned | 17 | 17 | |
| CPU of the two searches, s | 1.33 | 0.10 | 92 % |
| After the searches: RSS / anonymous, MiB | 1257 / 722 | 87 / 52 | 93 % / 93 % |

The table is the second of two runs that day, both of the same code; the
first measured 977 / 479 MiB against 56 / 24 at rest. Right before it, on
the same machine, the script without `--lidarr` measured the three: 693 /
344 MiB against Unarr's 52 / 20 (idle CPU 81.0 s/h against 2.4; the sync
44.81 s against 50.59). The 914 / 560 of the milestone 5e run of
2026-12-03 was another machine. Each original's share at the idle point, RSS / anonymous
memory in MiB, read from `/proc/<pid>/smaps_rollup` every ten seconds
beside the four-app run: Sonarr 242 / 163, Radarr 263 / 120, Prowlarr
184 / 61, Lidarr 268 / 128, 957 MiB in all; beside the three-app run
Sonarr 245 / 166, Radarr 259 / 116, Prowlarr 187 / 60, 691 MiB.

The sync and the search wait on the rate limit, as in 5e. The script has
no warm-up passes, so it flags no run as not settled; its idle point is
180 s after the start, before any request, on both sides. A single run,
not repeated.

### Memory peaks of a sync and a search

`make memory-peak` (#87): one `unarrd` with the three personalities
against the mock, the peak RSS of a Sonarr RSS sync of about 1,100
releases and of a Radarr interactive search of about 1,500, and of the
same requests sent straight to Prowlarr; median of 3 runs, a fresh
process each, MiB. The originals are not measured. In this container on
2026-12-07, `main` at `e1666f3` before, `2af4641` after the decisions of
a search shared their movie and the formats' specifications.

Before:

| Scenario | Releases | Time, s | RSS before | Peak RSS | Rise | RSS 1 s after | 5 s after | 30 s after | Kept after 30 s | Anonymous before | Anonymous kept |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| `rss` | 1106 | 8.29 | 46.0 | 99.4 | 53.4 | 91.4 | 86.9 | 85.1 | 39.1 | 21.5 | 34.4 |
| `rss-prowlarr` | 1106 | 4.09 | 46.0 | 74.5 | 28.5 | 61.6 | 61.1 | 58.9 | 12.8 | 21.6 | 9.4 |
| `search` | 1486 | 4.99 | 46.4 | 204.3 | 157.9 | 128.7 | 124.3 | 122.9 | 76.5 | 21.9 | 72.0 |
| `search-prowlarr` | 1486 | 6.07 | 45.9 | 74.9 | 28.9 | 66.4 | 61.0 | 58.6 | 12.7 | 21.5 | 9.4 |

- `rss`: Prowlarr (fetch, parse, serve the feeds) 28.5 MiB of the 53.4 MiB rise; Sonarr (fetch the feeds, parse, decide) 25.0 MiB on top.
- `search`: Prowlarr (fetch, parse, serve the feeds) 28.9 MiB of the 157.9 MiB rise; Radarr (fetch the feeds, parse, decide) 129.0 MiB on top.

After:

| Scenario | Releases | Time, s | RSS before | Peak RSS | Rise | RSS 1 s after | 5 s after | 30 s after | Kept after 30 s | Anonymous before | Anonymous kept |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| `rss` | 1106 | 8.29 | 46.3 | 95.3 | 49.0 | 87.2 | 86.2 | 85.1 | 38.7 | 21.8 | 33.8 |
| `rss-prowlarr` | 1106 | 4.04 | 46.1 | 73.3 | 27.2 | 60.9 | 60.2 | 58.8 | 12.7 | 21.6 | 9.3 |
| `search` | 1486 | 4.69 | 46.3 | 105.5 | 59.2 | 88.4 | 81.4 | 79.9 | 33.6 | 21.7 | 29.0 |
| `search-prowlarr` | 1486 | 6.04 | 46.1 | 80.5 | 34.5 | 63.8 | 61.1 | 58.6 | 12.6 | 21.5 | 9.4 |

- `rss`: Prowlarr (fetch, parse, serve the feeds) 27.2 MiB of the 49.3 MiB rise; Sonarr (fetch the feeds, parse, decide) 22.2 MiB on top.
- `search`: Prowlarr (fetch, parse, serve the feeds) 34.8 MiB of the 59.2 MiB rise; Radarr (fetch the feeds, parse, decide) 24.4 MiB on top.

The search rises 59.2 MiB instead of 157.9, Radarr's share 24.4 instead
of 129.0, and keeps 33.6 MiB after 30 s instead of 76.5: what stays is the
interactive-search release cache, half an hour, each release now without
its own copy of the movie. The RSS sync, Sonarr's engine, is not changed.

#### Sonarr's engine

The same measure with a third pair of scenarios, Sonarr's interactive
search of one episode (`GET /api/v3/release?episodeId=`, 3,337 releases)
and its requests sent straight to Prowlarr. In this container on
2026-12-07, `main` at `02d2f61` before, `7675415` after the decisions of
a batch shared their series and their lists of episodes.

Before:

| Scenario | Releases | Time, s | RSS before | Peak RSS | Rise | RSS 1 s after | 5 s after | 30 s after | Kept after 30 s | Anonymous before | Anonymous kept |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| `rss` | 1106 | 8.72 | 46.0 | 94.2 | 48.2 | 91.0 | 86.9 | 85.1 | 39.1 | 21.4 | 34.0 |
| `rss-prowlarr` | 1106 | 4.06 | 46.1 | 76.2 | 30.1 | 61.8 | 60.8 | 59.1 | 13.0 | 21.4 | 9.7 |
| `search` | 1486 | 4.70 | 46.3 | 103.1 | 56.8 | 90.2 | 81.1 | 79.6 | 33.3 | 21.6 | 28.9 |
| `search-prowlarr` | 1486 | 6.08 | 46.3 | 77.4 | 31.1 | 62.9 | 60.7 | 58.5 | 12.2 | 21.6 | 8.9 |
| `episode-search` | 3337 | 19.66 | 45.8 | 472.7 | 426.9 | 246.7 | 243.3 | 243.3 | 197.5 | 21.7 | 193.9 |
| `episode-search-prowlarr` | 3342 | 12.07 | 46.1 | 105.7 | 59.7 | 67.1 | 65.1 | 62.8 | 16.8 | 21.4 | 13.2 |
- `rss`: Prowlarr (fetch, parse, serve the feeds) 30.1 MiB of the 48.2 MiB rise; Sonarr (fetch the feeds, parse, decide) 18.1 MiB on top.
- `search`: Prowlarr (fetch, parse, serve the feeds) 31.3 MiB of the 56.7 MiB rise; Radarr (fetch the feeds, parse, decide) 25.3 MiB on top.
- `episode-search`: Prowlarr (fetch, parse, serve the feeds) 59.8 MiB of the 428.5 MiB rise; Sonarr (fetch the feeds, parse, decide) 368.8 MiB on top.

After:

| Scenario | Releases | Time, s | RSS before | Peak RSS | Rise | RSS 1 s after | 5 s after | 30 s after | Kept after 30 s | Anonymous before | Anonymous kept |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| `rss` | 1106 | 8.61 | 46.4 | 90.9 | 44.5 | 86.8 | 85.7 | 84.3 | 37.9 | 21.6 | 33.2 |
| `rss-prowlarr` | 1106 | 4.07 | 46.5 | 74.6 | 28.1 | 61.6 | 60.7 | 58.7 | 12.2 | 21.7 | 9.4 |
| `search` | 1486 | 4.67 | 46.5 | 104.7 | 58.2 | 90.4 | 81.9 | 79.9 | 33.4 | 21.8 | 29.0 |
| `search-prowlarr` | 1486 | 6.08 | 46.1 | 73.8 | 27.6 | 64.2 | 61.5 | 58.4 | 12.3 | 21.4 | 9.6 |
| `episode-search` | 3337 | 18.03 | 46.1 | 157.1 | 111.0 | 99.3 | 94.9 | 94.9 | 48.7 | 21.3 | 45.3 |
| `episode-search-prowlarr` | 3342 | 12.10 | 46.3 | 102.8 | 56.5 | 64.3 | 64.0 | 61.5 | 15.3 | 21.5 | 12.3 |
- `rss`: Prowlarr (fetch, parse, serve the feeds) 28.0 MiB of the 44.6 MiB rise; Sonarr (fetch the feeds, parse, decide) 16.6 MiB on top.
- `search`: Prowlarr (fetch, parse, serve the feeds) 27.6 MiB of the 58.2 MiB rise; Radarr (fetch the feeds, parse, decide) 30.6 MiB on top.
- `episode-search`: Prowlarr (fetch, parse, serve the feeds) 56.5 MiB of the 111.0 MiB rise; Sonarr (fetch the feeds, parse, decide) 54.4 MiB on top.

Sonarr's interactive search rises 111.0 MiB instead of 426.9, Sonarr's
share 54.4 instead of 368.8, and keeps 45.3 MiB of anonymous memory after
30 s instead of 193.9: each of the 3,337 releases held its own copy of the
series, and the interactive-search release cache kept them for half an
hour. The series alone (`b053193`) brought the rise to 117.0 and the
anonymous memory kept to 49.6; the shared lists of episodes the rest. The
RSS sync is within noise (48.2 and 44.5 MiB): a quarter of its releases
are of a series in the library. The Radarr rows are the same binary's
Radarr, unchanged.

### Sonarr's searches (issue #143)

Sonarr's interactive search of a season took 86 s on a homelab library,
an episode 31 s, with every indexer answer in Prowlarr's cache; Radarr's
took 282 ms. On the reproduction below the requests of a season search
(14 indexers, the id tier, the title tier with its two titles, the
second pages) all go out within 65 ms, in the original's tiers and
pages, and the time goes to the decisions: each release looked up its
scene mappings by the title the parser found, and
`scene_mappings.parse_term` had no index, so each lookup read the whole
table (16,064 rows on the fixture), several times a release. Radarr's
search maps its releases to the movie it searches for and has no such
lookup. The fix indexes the scene mappings by `parse_term` and the
blocklist by series (Sonarr's migration 11), and parses each title once
a batch: the indexers of a search list the same releases again and
again. What the homelab's search spent its first 62 s on, before its
last indexer was asked, is not established: the search sends to every
indexer at once and decides once all have answered, and Prowlarr's
history dates a request when it arrives, not when its answer leaves.

The reproduction, `crates/unarr-api/tests/sonarr_search_speed.rs`: the
Sonarr fixture's library in a database file, its indexers at mock
indexers that answer at once, a season search and an episode search of
Doc (US) (455 releases each) and an RSS sync (90). The same test checks
that the requests and the decisions are those recorded before the change
and bounds the database's work per release. Release build (without LTO),
this container, 2026-12-12, `7844a41` before and `8db86c9` after:

| | Before | After |
|---|--:|--:|
| Season search, the first after the start | 964 ms | 446 ms |
| Episode search | 613 ms | 94 ms |
| RSS sync, deciding | 164 ms | 39 ms |
| SQLite steps of the season search | 22,391,800 | 187,800 |
| Same, per release | 49,212 | 413 |

The first search of a process also compiles the parser's patterns, about
350 ms of the 446. `make memory-peak`'s scenarios (`--only
rss,episode-search,episode-search-prowlarr`, three runs, the
glibc release build of each commit, through Unarr's Prowlarr, which
caches nothing there), seconds:

| Scenario | Releases | Before | After |
|---|--:|--:|--:|
| `rss` | 1106 | 6.44 | 4.82 |
| `episode-search` | 3337 | 13.18 | 9.61 |
| `episode-search-prowlarr` | 3342 | 14.06 | 14.06 |

The episode search waits 4.0 s for Prowlarr before its first decision
in both; the rest is Sonarr's, 3.6 s less. Memory is within noise (the
rise 95.8 and 94.8 MiB).

After the review (`sonarr/interactive-search-speed` at its head), a
batch is decided off the database thread, as Lidarr's since #140: the
catalog in one call, then each question in a call of its own, asked
once a batch (the scene mappings of a parsed title, the episodes of a
season, the blocklist of a series), so that other requests are served
while a search decides. The reproduction now holds 3,000 blocklisted
releases of the series searched, which the Blocklist check read again
for every release, the blocklist indexed or not. Release build (without
LTO), the same container:

| | `21e2d9b` | After |
|---|--:|--:|
| Season search, the first after the start | 3,734 ms | 504 ms |
| Episode search | 3,761 ms | 147 ms |
| RSS sync, deciding | 809 ms | 43 ms |
| SQLite steps of the season search | 30,217,800 | 70,400 |

`21e2d9b` is the branch before the review, on the same reproduction;
its decisions are the recorded ones too. Most of the episode search's
147 ms is the Blocklist check's comparison of each release with the
3,000 titles, as before; the original asks the database for the titles
that match instead. `make memory-peak` and the comparison's tables above
were not measured again: the reads of the comparison decide no release.

### The image's allocator

The image holds a static musl build. musl's own allocator takes one lock
for every allocation, on which the threads that serve requests at the
same time queue, and it has no `malloc_trim` (`release_memory` does
nothing there). Since 20 November 2026 the musl build uses jemalloc
instead, with three settings of its own, compiled in
(`crates/unarrd/src/main.rs`, overridden by `_RJEM_MALLOC_CONF` when it
is set): a background thread that returns freed pages, 4 arenas instead of
4 per core, and freed pages returned after a second instead of ten. The
choice is the maintainer's, among the options below, with its reasons in
`docs/DESIGN.md` section 21.6. A glibc build keeps glibc's allocator.

Measured with `scripts/allocator-probe.py` in a 4-core x86-64 container,
on the scaled library, Unarr alone. Each build runs in fresh processes,
alternated A B B A (A B C C B A for three builds) so that a drift of the
machine falls on each alike; per process: 60 s idle after the start, the
comparison's reads (5 warm-up passes and one measured, memory sampled
every 0.2 s), 60 s of 4 clients without pause over the routes of the
reads, 60 s idle after the load. Each cell is the median of two
processes. The image's binary against musl's own, on 20 November:

| Scaled library | musl's own allocator | jemalloc, as the image builds it |
|---|--:|--:|
| Idle after the start: RSS / anonymous | 37.7 / 16.8 MiB | 45.9 / 22.8 MiB |
| The reads: time / CPU | 10.94 / 10.42 s | 8.76 / 8.44 s |
| The reads: peak anonymous | 124 MiB | 208 MiB |
| 4 clients: requests per second | 13.3 | 59.2 |
| 4 clients: p50 / p95 | 68 / 1,882 ms | 28 / 308 ms |
| 4 clients: peak anonymous | 220 MiB | 295 MiB |
| Idle after the load: RSS / anonymous | 78.1 / 56.4 MiB | 90.0 / 66.3 MiB |
| Sonarr `/series`, p50 | 81 ms | 70 ms |
| Radarr `/movie`, p50 | 361 ms | 275 ms |

The musl binary is `bc038a4`, the jemalloc one `e73c586` (the same code
with the allocator, and the branches merged before it). Every build that
was weighed, in six runs on 19 and 20 November, the settings of runs 3 to
5 given in the environment; between runs the figures of one build moved
by up to 6 %:

| Build | Run | Idle: RSS / anon, MiB | The reads | 4 clients: req/s | p95 | Peak, MiB | After the load: RSS / anon, MiB |
|---|--:|--:|--:|--:|--:|--:|--:|
| glibc, default arenas | 1 | 56.5 / 31.2 | 7.22 s | 59.1 | 345 ms | 308 | 75.2 / 49.6 |
| musl's own | 1 | 39.9 / 17.6 | 11.34 s | 13.0 | 1,954 ms | 228 | 80.5 / 57.5 |
| musl's own | 2 | 39.0 / 16.7 | 11.65 s | 13.2 | 1,925 ms | 221 | 79.1 / 56.1 |
| mimalloc 3, its defaults | 2 | 90.3 / 67.7 | 9.05 s | 57.9 | 329 ms | 440 | 234.3 / 211.3 |
| mimalloc 3, `MIMALLOC_PURGE_DELAY=0` | 3 | 77.0 / 54.4 | 10.13 s | 47.6 | 411 ms | 297 | 181.5 / 158.4 |
| mimalloc 2, its defaults | 3 | 406.2 / 383.6 | 9.80 s | 54.6 | 336 ms | 649 | 387.3 / 364.3 |
| jemalloc, its defaults | 3 | 52.4 / 29.5 | 9.04 s | 58.6 | 308 ms | 552 | 122.6 / 99.0 |
| jemalloc, background thread | 3 | 50.1 / 27.3 | 8.78 s | 59.8 | 299 ms | 570 | 99.3 / 75.8 |
| jemalloc, background thread | 4 | 50.3 / 27.5 | 8.90 s | 60.0 | 304 ms | 559 | 99.1 / 75.6 |
| jemalloc, background thread, 1 s decay | 4 | 47.6 / 24.8 | 9.18 s | 58.8 | 320 ms | 381 | 97.6 / 74.1 |
| jemalloc, background thread, 4 arenas | 4 | 48.5 / 25.7 | 8.71 s | 60.9 | 301 ms | 406 | 91.2 / 67.6 |
| jemalloc, background thread, 4 arenas | 5 | 48.0 / 25.2 | 8.64 s | 61.8 | 295 ms | 442 | 91.7 / 68.2 |
| jemalloc, all three | 5 | 45.7 / 22.9 | 8.54 s | 60.0 | 306 ms | 326 | 90.9 / 67.3 |
| jemalloc, all three, compiled in | 6 | 45.9 / 22.8 | 8.76 s | 59.2 | 308 ms | 295 | 90.0 / 66.3 |
| musl's own | 6 | 37.7 / 16.8 | 10.94 s | 13.3 | 1,882 ms | 220 | 78.1 / 56.4 |

Under concurrent requests musl's own allocator serves 22 % of what glibc's
or jemalloc serve, with a p95 six times as long. One
request at a time it is slower too: Radarr's `/movie` at 361 ms against
275 ms with jemalloc and 232 ms with glibc (run 1). Every other allocator
brings the speed back; they differ in what they keep. mimalloc keeps what
it took (234 MiB after the load), even told to purge at once, and its
version 2 starts at 406 MiB. jemalloc's defaults keep 123 MiB; its
background thread brings that to 99 MiB, four arenas to 91 MiB, and the
shorter decay lowers the peak of the reads from 440 to about 230 MiB. All
three together cost, against musl's own, 8 MiB at rest after the start,
12 MiB after the load and 75 MiB at the peak under four clients, for
4.4 times the requests. One request at a time the reads take 18 to 21 %
longer than with glibc (8.54-8.76 s against 7.22 s in run 1, a run of its
own).
The binary grows by 611,200 bytes. Not measured: the ARM64 NAS, and one
user's bursts of page loads, which the glibc arenas were also measured
with (above).

### In production, before the switch

The homelab NAS (QNAP TS-435XeU, ARM64, 16 GB) measured the originals in
their 1 GiB containers before Unarr replaced them:

- **2026-09-27, cgroup counters over 7.6 hours.** Radarr: 59 MiB RSS plus
  90 MiB of swap, CPU 0.7 % of one core on average. Sonarr had just been
  restarted: 160 MiB after 0.2 hours.
- **2026-10-01, `docker stats`** (cache excluded), two hours after the
  power-on: Sonarr 214 MiB, Radarr 260 MiB.

Those 474 MiB for both are the same order as the 486 MiB of RSS the real
library gives the originals here. The saving on the NAS is about 450 MiB
of RAM.

## History

One row per run, newest first: the library, the Unarr commit, idle RSS and
idle CPU of each side.

| Date | Library | Unarr | Runs | Originals: idle RSS / CPU | Unarr: idle RSS / CPU | Note |
|---|---|---|--:|--:|--:|---|
| 2026-12-21 | real | `3178c87` | 1 | 425 MiB / 11.3 s/h | 48 MiB / 0.8 s/h | measured by the upstream-checks workflow on #192, Radarr 7.1.2.11103 pinned; no route slower than the original's, at p50 or at the maximum |
| 2026-12-21 | Prowlarr fixture | `ebba302` | 1 | 910 MiB / 121.6 s/h, the three originals | 52 MiB / 2.0 s/h, the three personalities | Prowlarr 3.2.1.5871 pinned (#193), `scripts/compare-prowlarr.py`: the sync 50.5 s against 44.7, the search as before; not measured with Lidarr beside them |
| 2026-12-18 | Prowlarr fixture, real library, Lidarr fixture | `5d0fc27` | 1 | 960 MiB / 107.6 s/h, the four originals | 57 MiB / 2.6 s/h, the four personalities | `scripts/compare-prowlarr.py --lidarr` again, after the three-app run below on the same machine: each original's share at rest in the section "The four personalities in one process"; the sync 50.6 s against 44.9 |
| 2026-12-18 | Prowlarr fixture | `5d0fc27` | 1 | 693 MiB / 81.0 s/h, the three originals | 52 MiB / 2.4 s/h, the three personalities | `scripts/compare-prowlarr.py` without `--lidarr`, beside the four-app runs; 914 MiB on 2026-12-03 was another machine; the sync 50.6 s against 44.8 |
| 2026-12-18 | Prowlarr fixture, real library, Lidarr fixture | `4ff044b` | 1 | 977 MiB / 113.0 s/h, the four originals | 56 MiB / 3.2 s/h, the four personalities | `scripts/compare-prowlarr.py --lidarr`: the four in one process against four processes, Lidarr idle beside the others; the sync 50.7 s against 45.2 (section "The four personalities in one process") |
| 2026-12-15 | real | `e0b3494` | 1 | 523 MiB / 20.9 s/h | 42 MiB / 1.4 s/h | #10, section 4 (`radarr/movie-collection-routes`): Radarr's `/movie` and `/collection` kept ready, let go after five idle minutes; twenty warm-up passes (the runs with five and ten, at `244fcb0`, flagged as not settled and not written); `/movie` 0.9 ms at p50 against the original's 28.3; idle 2 MiB above the `6d6c2d3` run, not separated from the machine; no route slower than the original's, at p50 or at the maximum |
| 2026-12-15 | scaled | `244fcb0` | 1 | 560 MiB / 31.9 s/h | 59 MiB / 2.6 s/h | #10, section 4 (`radarr/movie-collection-routes`): Radarr's `/movie` and `/collection` kept ready, each movie's JSON built again when its rows are written, the collections whole; `/movie` 13.4 ms at p50 against the original's 229.0 (235.1 in the `6d6c2d3` run), the reads 3.0 s from 7.5; idle 3 MiB above the `6d6c2d3` run, before any read, nothing kept yet: not separated from the machine; 50 MiB of anonymous memory at the end of the tail, from 44, the answers kept (let go after five idle minutes since `8160e5e`, after the tail ends); Sonarr's `/queue` slower than the original's at the maximum, one request (above) |
| 2026-12-12 | scaled, Sonarr alone | `8db86c9` (named `83f2275-dirty`, the same binary) | 1 | 247 MiB / 6.2 s/h | 34 MiB / 0.4 s/h | the same, ten warm-up passes; no route slower than the original's |
| 2026-12-12 | real, Sonarr alone | `8db86c9` | 1 | 220 MiB / 7.0 s/h | 32 MiB / 0.4 s/h | #143 (`sonarr/interactive-search-speed`): the scene mappings indexed by `parse_term` and the blocklist by series, each title parsed once a batch; the first run with `--apps sonarr`, ten warm-up passes (a run with five flagged the original's warm-up and is not written); `/queue` 1.9 ms at the maximum against 1.3, one request; the searches, not in the reads, in the section "Sonarr's searches" |
| 2026-12-12 | Lidarr scaled | `4d48f19` | 1 | 258 MiB / 8.6 s/h | 36 MiB / 0.4 s/h | #140, the same binary as the fixture's `4d97a76` run; 12 warm-up passes; `/album` 88.7 ms at p50 against 84.7, 85.5 against 88.4 in the `b28b557` run, a route #140 does not touch (above) |
| 2026-12-12 | Lidarr fixture | `4d97a76` | 1 | 252 MiB / 8.3 s/h | 29 MiB / 0.4 s/h | #140 (`lidarr/interactive-search-speed`): searches decided off the database thread on a batch read of the library, the missing tracks read by release; the reads do not include `/release` (section "Lidarr's search on a large library": 18.7 s to 0.2 s); 12 warm-up passes, the run with 5 not settled; `/album` 5.8 ms at p50 against 5.5 (above) |
| 2026-12-10 | Lidarr scaled | `b28b557` | 1 | 289 MiB / 11.4 s/h | 30 MiB / 0.4 s/h | the first run of `make compare-originals APPS=lidarr`: 180 artists, Lidarr alone; no route slower than the original's (section "Lidarr") |
| 2026-12-10 | Lidarr fixture | `b28b557` | 1 | 262 MiB / 8.5 s/h | 29 MiB / 0.3 s/h | the first run of `make compare-originals APPS=lidarr` (the run names `2530fab-dirty`, the same binary); `/album` 9.2 ms at the maximum against 7.8, one request (section "Lidarr") |
| 2026-12-09 | Lidarr fixture, the fixture grown 80 times, the whole backup | `9824802` | 1 | 258 MiB / not measured | 38 MiB alone, 69 MiB with the four personalities / not measured | milestone 6d, second half, by hand: the homelab clients' replay, 6.43 s of CPU against 0.28, every command faster; housekeeping on the backup no longer holds the API (up to 0.9 s before, 0.16 at most after; the original 0.12) (section "Lidarr's homelab clients and housekeeping") |
| 2026-12-09 | Lidarr fixture, the whole backup | `849f751` | 1 | 256 MiB / not measured | 39 MiB / not measured | milestone 6d, second half, after the review, by hand: the clients' replay again with the hook in its own order (6.71 s of CPU against 0.30, its `ManualImport` 0.176 s against 0.009); housekeeping with writes in the mix: a write waits for the `VACUUM` on both (1.33 s at most against 1.04), Unarr's reads behind it up to 0.79 s (the original's 0.13) (section "Lidarr's homelab clients and housekeeping") |
| 2026-12-09 | Lidarr fixture | `f828a71` | 1 | 262 MiB / not measured | 35 MiB / not measured | milestone 6d, first half, by hand: the library and retag replay, 13.4 s of CPU against 0.95, every command faster (section "Lidarr's library at work") |
| 2026-12-09 | Lidarr fixture | `398b693` | 1 | 255 MiB / not measured | 37 MiB / not measured | milestone 6c, second half, by hand: the import replay, 7.47 s of CPU against 0.34, every command faster (section "Lidarr's import at work") |
| 2026-12-08 | Lidarr fixture | `32a2a4c` | 1 | 268 MiB / not measured | 37 MiB / not measured | milestone 6c, first half, by hand: `trackfile/{id}` reads tags on both sides, 3.7 ms against 0.95 at the median (section "Lidarr's tag reading") |
| 2026-12-08 | Lidarr fixture | `2d2936c` | 1 | 302 MiB / not measured | 41 MiB / not measured | milestone 6b, by hand: Lidarr 3.1.6.5079 against Unarr's Lidarr at work, an RSS sync, an album and an artist search, 6.06 s of CPU against 0.17; `/queue` 5 ms against 4 (section "Lidarr at work") |
| 2026-12-08 | Lidarr fixture and whole backup | `d74c33d` | 1 | 274 MiB, 281 on the backup / not measured | 30 MiB alone, 74 MiB with the four personalities (68 with three) / not measured | milestone 6a, by hand (the script does not cover Lidarr): Lidarr 3.1.6.5079 against Unarr's read-only Lidarr; the section above |
| 2026-12-07 | scaled | `6d6c2d3` | 1 | 541 MiB / 19.0 s/h | 56 MiB / 2.3 s/h | the same; the reads' peak 154 MiB, from 274 in the `2af4641` run; idle 9 MiB above it, not separated from the machine (another container); Radarr's `/movie` slower than the original's, 235.1 ms at p50 against 219.0 and at the maximum (above) |
| 2026-12-07 | real | `6d6c2d3` | 1 | 522 MiB / 19.9 s/h | 40 MiB / 1.2 s/h | #87, Sonarr's step (`sonarr/decision-memory-peak`): a batch's decisions share one `Series` and one episode list per episode set, `prioritize()` moves them, the release cache and `process_decisions` take them without a copy; `make memory-peak`: an interactive search of an episode, 3,337 releases, rises 111.0 MiB, from 426.9, and keeps 45.3 MiB of anonymous memory after 30 s, from 193.9 (section "Sonarr's engine"); no route slower than the original's |
| 2026-12-07 | scaled | `2af4641` | 1 | 540 MiB / 17.3 s/h | 47 MiB / 1.6 s/h | the same; the first scaled run since Radarr 7 was pinned; the originals' warm-up flagged; Radarr's `/movie` slower than the original's at p50, 264.1 ms against 227.7 (above) |
| 2026-12-07 | real | `2af4641` | 1 | 518 MiB / 17.5 s/h | 40 MiB / 1.3 s/h | #87 step 2 (`radarr/decision-memory-peak`): a search's decisions share one `Movie` and the formats' specifications, `prioritize()` moves them, the release cache takes them without a copy; `make memory-peak`: an interactive search of 1,486 releases rises 59.2 MiB, from 157.9, and keeps 33.6 after 30 s, from 76.5 (section "Memory peaks of a sync and a search"); both warm-ups flagged; Radarr's `/movie` slower than the original's, 25.5 ms at p50 against 15.5 (above) |
| 2026-12-03 | real | `ed16a60` | 1 | 510 MiB / 14.7 s/h | 41 MiB / 1.2 s/h | milestone 5e (Prowlarr's applications and writes), Sonarr and Radarr measured as before: not run with two personalities; the originals' warm-up flagged; the scaled library not measured again (no change to Sonarr's or Radarr's routes); Radarr's `/movie` slower than the original's, 17.2 ms at p50 against 13.8, and `/queue` at the maximum (above) |
| 2026-12-03 | Prowlarr fixture | `9c0939c` and this branch | 1 | 914 MiB / 122.4 s/h, the three originals | 50 MiB / 1.6 s/h, the three personalities | milestone 5e, `scripts/compare-prowlarr.py`: a sync and a search fanned out to every indexer; the sync 50.4 s against 44.0 (above) |
| 2026-12-03 | real | `d9c712e` | 1 | 522 MiB / 15.9 s/h | 39 MiB / 1.2 s/h | milestone 5d (Prowlarr's native indexers), Sonarr and Radarr measured as before: the native classes in the binary, not run with two personalities; the originals' warm-up flagged; the scaled library not measured again (no change to Sonarr's or Radarr's routes); Radarr's `/movie` slower than the original's at p50, 13.9 ms against 12.3 (above) |
| 2026-12-03 | real | `6087468` | 1 | 522 MiB / 17.7 s/h | 39 MiB / 1.1 s/h | milestone 5c (Prowlarr's definitions engine), Sonarr and Radarr measured as before: the Cardigann engine's code in the binary, not run with two personalities; the originals' warm-up flagged; the scaled library not measured again (no change to Sonarr's or Radarr's routes); Radarr's `/movie` slower than the original's, 16.3 ms at p50 against 13.0 (above) |
| 2026-12-03 | Prowlarr fixture | `6087468` | 1 | 417 MiB / not measured | 28 MiB alone, 37 MiB after the searches / not measured | milestone 5c, by hand: Prowlarr at work on Cardigann and Knaben indexers, FlareSolverr and a login, through the mock; the section above |
| 2026-12-02 | real | `10485d2` | 1 | 523 MiB / 21.8 s/h | 38 MiB / 1.6 s/h | milestone 5b (Prowlarr search and served protocol), Sonarr and Radarr measured as before: Prowlarr's code in the binary, not run with two personalities; Unarr's idle 1 MiB above the `7ea7105` run, not separated from the machine; the scaled library not measured again (no change to Sonarr's or Radarr's routes); no route slower than the original's, at p50 or at the maximum |
| 2026-12-02 | Prowlarr fixture | `prowlarr/phase-5b-search` | 1 | 307 MiB / not measured | 24 MiB alone, 31 MiB after the searches and downloads / not measured | milestone 5b, by hand: Prowlarr at work, the served searches and downloads through the mock; the section above |
| 2026-12-02 | Prowlarr fixture | `prowlarr/phase-5a-readonly` | 1 | 303 MiB / not measured | 24 MiB alone, +4 MiB beside Sonarr and Radarr / not measured | milestone 5a, by hand (the script does not cover Prowlarr): Prowlarr 3.1.0.5799 against Unarr's read-only Prowlarr; the section above |
| 2026-12-02 | real | `7ea7105` | 1 | 510 MiB / 19.3 s/h | 37 MiB / 1.3 s/h | milestone 5a (Prowlarr read-only), Sonarr and Radarr measured as before: Prowlarr's definitions built into the binary (47 MiB, from about 35) and its code, not run with two personalities; Unarr's idle 6 MiB above the `ff4c366` run, 5 of it anonymous, not separated from the machine (another container); the scaled library not measured again; two routes slower than the original's at the maximum, one request each (above) |
| 2026-11-24 | real | `ff4c366` | 1 | 527 MiB / 22.0 s/h | 31 MiB / 1.1 s/h | Radarr 7.0.3.10918 pinned (#28); the originals 49 MiB and 4.2 s/h above the `49e41d3` run (Radarr 7 runs on .NET 10, Radarr 6 on .NET 8; not separated from the machine's noise); Unarr as before; the scaled library not measured again; warm-up flagged on both sides; no route slower than the original's, at p50 or at the maximum |
| 2026-11-21 | scaled | `49e41d3` | 1 | 534 MiB / 15.2 s/h | 35 MiB / 1.1 s/h | the schema catalogue parsed kind by kind; idle 11 MiB below the `88313e7` run, back to the `bcd11fb` one; the routes of both sides slower than in the `88313e7` run, Unarr's 10-48 % and its warm-up flagged, noise: the reads 7.0 s with the change, 7.1 without, alternated |
| 2026-11-21 | real | `49e41d3` | 1 | 478 MiB / 17.8 s/h | 30 MiB / 1.1 s/h | the same; idle 8 MiB below the `88313e7` run; no route slower than the original's, at p50 or at the maximum |
| 2026-11-20 | scaled | `88313e7` | 1 | 539 MiB / 14.7 s/h | 46 MiB / 1.3 s/h | the parsers' twins, on `main` at `4600d61`; the routes of both sides 6-30 % faster than in the `bcd11fb` run, the machine; idle 12 MiB above it, 10 of it anonymous: 7 the schema catalogue parsed at every start since `6d110ee`, none the twins (alternated) |
| 2026-11-20 | real | `88313e7` | 1 | 482 MiB / 18.4 s/h | 38 MiB / 1.1 s/h | the same; idle 8 MiB above the `bcd11fb` run: the 7 MiB of the schema catalogue, none of the twins (each merge since `bcd11fb`, and the binaries alternated) |
| 2026-11-20 | scaled | `bcd11fb` | 1 | 542 MiB / 16.5 s/h | 34 MiB / 1.2 s/h | the audit's routes, events, settings and server behaviour, the plex.tv ping, the unwinding of #14; the originals' routes up to 22 % faster than in the `4bba6eb` run; Unarr's warm-up flagged (last pass 12 % above the one before) and its routes up to 29 % slower, noise: the binaries alternated are from 10 % faster to 18 % slower, the 18 % one process |
| 2026-11-20 | real | `bcd11fb` | 1 | 488 MiB / 17.7 s/h | 30 MiB / 1.1 s/h | the same; the originals' warm-up flagged (last pass 11 % below the one before), noise; the binaries alternated: `bcd11fb` 3-12 % slower on seven routes of nine, 4 % fewer requests per second under 4 clients |
| 2026-11-20 | scaled | `376a687` | 1 | 541 MiB / 14.9 s/h | 34 MiB / 1.0 s/h | another container than the `bcd11fb` runs; the server outside the API as the originals' pipeline (the low rows of the HTTP audit), before the routes, events and settings of the audit; the reads not compressed on either side; no route slower than the original's |
| 2026-11-20 | real | `376a687` | 1 | 483 MiB / 17.6 s/h | 30 MiB / 1.0 s/h | the same; Radarr's `/movie` 23.0 ms against 29.9 |
| 2026-11-18 | scaled | `4bba6eb` | 1 | 541 MiB / 17.0 s/h | 32 MiB / 1.2 s/h | Radarr's history read in one database call, its `/history/since` (not in the reads) streamed; the originals' routes 12-63 % slower than in the `c53a302` run; Unarr's warm-up flagged (last pass 11 % above the one before), noise |
| 2026-11-18 | real | `4bba6eb` | 1 | 486 MiB / 18.5 s/h | 27 MiB / 1.1 s/h | Radarr's history read in one database call, its `/history/since` (not in the reads) streamed; Unarr's warm-up flagged (last pass 10 % above the one before) and its Radarr routes 12-46 % slower than in the `c53a302` run, noise: the binaries alternated are within 7 % |
| 2026-11-18 | real | `a402d7c` | 1 | 481 MiB / 14.4 s/h | 30 MiB / 1.1 s/h | the unwinding of #14 merged with the seek change; the binary 34.8 MiB; a faster container than the `c53a302` run; Unarr's warm-up flagged (last pass 14 % below the one before); the scaled library not measured |
| 2026-11-18 | scaled | `c53a302` | 1 | 533 MiB / 15.3 s/h | 32 MiB / 1.1 s/h | regexes built with seek, custom format conditions decoded once per request; a container slower for the originals; Unarr's warm-up flagged (last pass 11 % above the one before), noise |
| 2026-11-18 | real | `c53a302` | 1 | 485 MiB / 17.9 s/h | 27 MiB / 1.0 s/h | regexes built with seek, custom format conditions decoded once per request; a container slower for the originals |
| 2026-11-17 | real | `57ca42c` | 1 | 478 MiB / 16.6 s/h | 30 MiB / 1.1 s/h | the release profile unwinds and a panic is caught per request and per command (#14), before the seek change: against `d6c61de` in the same container, the binary 30.7 to 34.9 MiB, idle RSS 28 to 30 MiB; times within noise with the two binaries alternated; its tables are not kept above |
| 2026-11-17 | scaled | `a6e0cc0` | 1 | 530 MiB / 14.1 s/h | 32 MiB / 1.0 s/h | Sonarr's series list built off the async workers; Unarr's warm-up flagged (last pass 11 % above the one before) and its routes up to 64 % slower than in the run before, noise: the binaries alternated are within 4 % |
| 2026-11-17 | real | `a6e0cc0` | 1 | 495 MiB / 16.5 s/h | 27 MiB / 0.9 s/h | Sonarr's series list built off the async workers |
| 2026-11-17 | scaled | `54ecf53` | 1 | 552 MiB / 18.6 s/h | 33 MiB / 0.8 s/h | Sonarr's cutoff list sorts light rows (not in the reads); a faster container than the run before |
| 2026-11-17 | real | `54ecf53` | 1 | 479 MiB / 16.2 s/h | 27 MiB / 0.8 s/h | Sonarr's cutoff list sorts light rows (not in the reads); a faster container than the run before |
| 2026-11-17 | scaled | `f57dd02` | 1 | 538 MiB / 16.2 s/h | 32 MiB / 1.1 s/h | a Sonarr queue answer with no episode reads no catalog; a slower container than the run before |
| 2026-11-16 | real | `f57dd02` | 1 | 489 MiB / 19.8 s/h | 27 MiB / 1.1 s/h | a Sonarr queue answer with no episode reads no catalog; a slower container than the run before; the originals' warm-up flagged (last pass 12 % below the one before), noise |
| 2026-11-16 | scaled | `f251780` | 1 | 540 MiB / 14.4 s/h | 32 MiB / 0.9 s/h | a Radarr queue page with no movie reads no movie context; both warm-ups flagged (last pass 15-18 % above the one before), noise |
| 2026-11-16 | real | `f251780` | 1 | 479 MiB / 16.8 s/h | 28 MiB / 1.0 s/h | a Radarr queue page with no movie reads no movie context |
| 2026-11-15 | scaled | `efd0320` | 1 | 546 MiB / 23.9 s/h | 32 MiB / 1.1 s/h | Radarr reads only the shown movies' translations, on top of the cadence and the Sonarr reads |
| 2026-11-15 | real | `efd0320` | 1 | 476 MiB / 17.1 s/h | 28 MiB / 1.1 s/h | Radarr reads only the shown movies' translations, on top of the cadence and the Sonarr reads |
| 2026-11-15 | scaled | `d772fd6` | 1 | 535 MiB / 15.9 s/h | 44 MiB / 2.5 s/h | Radarr reads only the shown movies' translations; before the Sonarr reads and the cadence |
| 2026-11-15 | real | `d772fd6` | 1 | 484 MiB / 18.4 s/h | 28 MiB / 1.6 s/h | Radarr reads only the shown movies' translations; before the Sonarr reads and the cadence |
| 2026-11-15 | scaled | `51fbc56` | 1 | 538 MiB / 16.3 s/h | 43 MiB / 2.5 s/h | Sonarr reads only the series it shows |
| 2026-11-15 | real | `51fbc56` | 1 | 479 MiB / 18.5 s/h | 27 MiB / 1.3 s/h | Sonarr reads only the series it shows |
| 2026-11-15 | real | `3e81473` | 1 | 479 MiB / 18.1 s/h | 28 MiB / 1.1 s/h | the download monitor every 90 s, as the originals' |
| 2026-11-15 | scaled | `3e51a78` | 1 | 532 MiB / 17.9 s/h | 43 MiB / 2.6 s/h | calendar and wanted lists read in SQL |
| 2026-11-15 | real | `3e51a78` | 1 | 483 MiB / 19.2 s/h | 28 MiB / 1.6 s/h | calendar and wanted lists read in SQL; Unarr's warm-up flagged, noise |
| 2026-11-14 | real | `ae1283b` | 1 | 496 MiB / 18.4 s/h | 28 MiB / 1.6 s/h | prototype; debug logs |
| 2026-11-14 | scaled | `ae1283b` | 1 | 849 MiB / 28.5 s/h | 45 MiB / 1.8 s/h | prototype; debug logs, no heap limit |
