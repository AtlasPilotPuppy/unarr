# Prowlarr fixture

A `config.xml` and `prowlarr.db` from a real Prowlarr 3.1.0.5799 installation
(the maintainer's, backup of 1 December 2026), anonymised, plus the responses
the real Prowlarr gives on that data. The contract tests import the database
into Unarr and replay the same requests against it.

| File | Origin |
|------|--------|
| `config.xml` | The installation's file passed through `scripts/arr-anonymize.py --app prowlarr`: API key `0123456789abcdef0123456789abcdef`, forms authentication (set to always required afterwards, as the goldens assume the login form), allowed hosts `*`, no trusted networks, telemetry off. |
| `prowlarr.db` | The installation's database (migration 44) passed through the same script, by allowlist (`docs/phase-5-prowlarr.md`, decision 3): one user `unarr` / `fixture`; the Rijndael and HMAC secrets and the download protection key regenerated; in every provider's settings (indexers, applications, download clients, notifications, the indexer proxy) only numbers, booleans, the indexers' capabilities, `apiPath`, `definitionFile`, the definitions' own info texts and select values reviewed one by one, and base URLs whose host is public (a definition's, a native indexer's or a preset's, or one of `REVIEWED_PUBLIC_HOSTS`) are kept, every other string replaced (API keys by hex of the same length, URLs by the implementation's `.invalid` host with the port kept); the indexers' cookies and last RSS releases cleared; commands emptied; in history, the URLs without their query and with tokens in their path pseudonymised, the clients other than the applications renamed `clientN`, every key outside the allowlist replaced. Indexer, application and proxy names, tags, app profiles, custom filters and the 21,185 history rows (one month) are kept. |
| `golden/requests.txt` | The requests replayed, one per line: `name METHOD path [body file]`, as for Sonarr and Radarr; the bodies in `golden/bodies/`. |
| `golden/setup.sql` | Applied to the copy the original records on and to the one the contract test imports: the download clients at the mock. |
| `golden/*.json` | `{"request", "recordedAt", "status", "body"}` as recorded by `scripts/record-golden.py` against the real Prowlarr. |
| `golden-script/` | What a *Custom Script* connection's script receives from the original, event by event (`script-*.json`, a list of runs), and what *Test* answers to a path it refuses. The script is `tests/fixtures/custom-script/record.py`, which writes only the variables named after the application. `setup.sql` is applied to the copy first. The moment of the recording and made-up ids are replaced (`<now ...>`, `<new id>`). Recorded with `make golden-script APP=prowlarr`, replayed by `prowlarrs_scripts_receive_what_the_originals_do`. |
| `golden-script-health/` | The same for the health events, which the original sends only 15 minutes after its start: `make golden-script APP=prowlarr SCRIPT_LIST=golden-script-health`. Replayed by `the_health_reaches_the_scripts_as_the_originals`. |

The installation: 20 indexers (10 Newznab, 2 Torznab, Knaben, 7 Cardigann
definitions of which Il Corsaro Blu logs in), the FlareSolverr proxy
`Byparr` on the `flaresolverr` tag, the applications Sonarr, Radarr and
Lidarr at full sync, the app profiles "Standard" and "Search only", NZBGet
and qBittorrent, a Discord notification; the work order's map has the
details.

## The definitions

A backup holds no `Definitions` folder, and the original fetches its
definitions from `indexers.prowlarr.com`. Neither a recording nor a test
reaches it: the definitions are the copy of `github.com/Prowlarr/Indexers`
pinned in `upstream/prowlarr-definitions.pin`, which `make
prowlarr-definitions` (part of `make ui`) puts in
`crates/unarr-core/definitions/prowlarr` (not tracked) and the recording in
the original's `Definitions` folder. With the server refused by the mock,
the original reads that folder (`IndexerDefinitionUpdateService.All`, its
fallback to the disk), and Unarr reads the same files.

## Recording

`make golden-prowlarr` re-records the responses: it downloads the official
linux-core-x64 release (self-contained, no Docker needed) into
`.cache/prowlarr/`, pinned by SHA-256, starts it on a copy of the fixture
with every scheduled task marked as just run (so it neither syncs the
applications, updates the definitions nor cleans house while recording),
the pinned definitions in its `Definitions` folder, and replays
`requests.txt`. The mock (`scripts/mock-servarr.py`, port 18989) is the
original's only way out: it answers for `prowlarr.servarr.com` (the update
check, the notifications, the clock) from `tests/fixtures/metadata`, and,
from milestone 5b, for the fixture's Newznab and Torznab hosts as its
fixture indexers (`INDEXER_HOSTS`, over TLS with its certificate, which
names them); from milestone 5c, for the Cardigann definitions' and Knaben's trackers,
the FlareSolverr proxy and the engine suite's `engine.test`
(`trackers/routes.json`, see `trackers/README.md`); it refuses every other
host at once, the definitions server included. Before the original
starts, `golden/setup.sql` points the two download clients at the mock,
so a grab from Prowlarr's search reaches one; the contract test applies
it to its copy too. The download links in `requests.txt` are protected
with the fixture's key and a fixed IV (`scripts/prowlarr-link.py`). ICU must be installed, as for the others. `make prowlarr` starts
the real application on a copy of the fixture for manual comparison
(`PROWLARR_PORT` moves it off 9696).

## The engine suite

`engine/` holds the Cardigann features no definition of the list uses,
on hand-made definitions recorded from the original on a copy of their
own: `make golden-prowlarr-engine` (see `engine/README.md`).
