# Audit 10 — Prowlarr: routes, UI calls, settings, commands, events and the server outside the bodies

December 2026, at the end of milestone 5e. Prowlarr tree: tag
`v3.1.0.5799` (`upstream/prowlarr.pin`), checked out outside the
repository and read, never compiled. Unarr: the branch
`prowlarr/phase-5e-applications`.

The method of audit 8, applied to Prowlarr, by machine where it could be:

| Part | How | Examined | Gaps |
|------|-----|----------|------|
| Routes the original declares | `scripts/route-audit.py --app prowlarr` | 130 (method, path) rows | 11, all low: ten id-less `DELETE`s and `GET /search/{id}` (below) |
| Requests the web UI makes | the API paths of `frontend/src`, each asked of both servers (`ui-*` probes of `scripts/http-audit.py --app prowlarr`) | 38 GET paths, and the writes the goldens of 5a to 5e record | none |
| Settings stored but not applied | each key of Prowlarr's `config/host`, `config/ui`, `config/development`, `config/downloadclient` against its readers | 54 settings | 1, low |
| Commands the original has | its `*Command` classes against `CommandBody` | 18 commands | 1 medium, closed; 2 low |
| Event handlers | its `IHandle<T>` and `IHandleAsync<T>`, each event against what Unarr does on it | 31 events handled | none |
| The server outside the API bodies | `make http-audit AUDIT_APP=prowlarr`, both running on one fixture, through the mock | 292 requests | 64 before, 2 after, both low |

## What was found, and what was done

1. **`ClearHistory` was refused.** The History page's Clear button posts
   it; the original purges the table and compacts the database. Medium:
   a button of the UI that failed. Fixed (`CommandBody::ClearHistory`,
   `prowlarr::housekeeping::clear_history`), test
   `store::prowlarr::tests::clear_history_removes_every_row`.
2. **The served feeds' content type** carried `; charset=utf-8` where the
   original writes `application/rss+xml` alone (60 of the 64 differences:
   every `/{id}/api` and `/api/v1/indexer/{id}/newznab` answer). Low: the
   applications read the XML either way. Fixed.
3. **A torrent's `Content-Disposition`** quoted every file name; ASP.NET's
   `File()` quotes one only when it is not a token. Low. Fixed, test
   `a_file_name_is_quoted_only_when_it_is_not_a_token`.
4. **`GET /system/routes`** answered `text/plain; charset=utf-8` where the
   original writes `text/plain`. Low. Fixed.

## Open, and why

- **The id-less forms**: ten `DELETE`s (`/applications`, `/appprofile`,
  `/command`, `/customfilter`, `/downloadclient`, `/indexer`,
  `/indexerproxy`, `/notification`, `/system/backup`, `/tag`). Not a
  difference: `[RestDeleteById]` is `{id:int}`, both answer 405. `PUT` is
  `{id:int?}`: Unarr's `Allow` left it out. Low. Fixed, test
  `allow_names_the_put_without_an_id`.
- **`GET /search/{id}`**: inherited, answered by the original with
  `NotImplementedException`. Harmless.
- **`GET /command/{id}` of a command that does not exist**: the same 404,
  with the headers of a controller's answer (`charset`, `Vary`,
  `X-Application-Version`) where the original's exception middleware
  writes none. Low. Fixed, with tags, custom filters and app profiles, test
  `a_missing_id_of_prowlarrs_is_the_exception_handlers_answer`.
- **`LogIndexerResponse`** (Settings > Development, not in the menu) is
  stored and not applied: Unarr does not write the indexers' pages to its
  trace log. Low: a diagnostic of the original. It is what the homelab
  checklist uses, on the original, to capture the trackers' pages.
- **`ApplicationUpdate`** installs an update, which a container does
  not do. Low. (`ClearExpiredCache`, listed here before, runs since #151.)

## How it was run, and what went wrong first

The two servers ran on copies of the fixture (20 indexers), the original
from `make prowlarr`, Unarr's Prowlarr alone on another port, the mock as
the only way out of both. The first attempt did not confine them: the
original ran from `make prowlarr`, which then let it out unless
`SHELL_VIA_MOCK=1` was given, and Unarr's copy had no proxy in its
settings, which win over `HTTPS_PROXY`, on a machine whose network lets
connections out. The search requests of the golden list then reached the
real Usenet indexers of the fixture (NZBgeek, NzbPlanet, altHUB, Miatrix,
NinjaCentral, NZBFinder, Usenet Crawler) and LimeTorrents, with the
fixture's anonymised keys, which they refused. No real credential exists
in the fixture, and none was sent. The audit was then run again with the
original behind the mock and the mock as the proxy in the copy's own
settings, written before Unarr's first start; the mock's log shows every
request of both servers.

Since then the confinement is what the scripts do, not a step to
remember:

- `make prowlarr` puts the original behind the mock by default;
  `SHELL_DIRECT=1` lets it out, with a warning.
- `scripts/confine-to-mock.py <copy>/prowlarr.db` writes the mock as the
  proxy into a copy's `Config` table (`proxy*`, `certificatevalidation`)
  before Unarr imports it. Unarr's clients carry the proxy of their own
  settings and ignore the environment's, so `HTTPS_PROXY` is no backstop.
- `scripts/http-audit.py --app prowlarr` and `scripts/compare-prowlarr.py`
  read Unarr's `config/host` first and refuse to run unless its proxy is
  on and on this machine.

To run it again:

```sh
make prowlarr &                                   # the original on 9696
mkdir -p copy && cp tests/fixtures/prowlarr/{prowlarr.db,config.xml} copy/
sed -i 's|<Port>9696</Port>|<Port>9697</Port>|' copy/config.xml
python3 -I -c 'import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.executescript(open(sys.argv[2]).read()); c.commit()' \
    copy/prowlarr.db tests/fixtures/prowlarr/golden/setup.sql  # the download clients at the mock, as `make prowlarr`
python3 -I scripts/confine-to-mock.py copy/prowlarr.db
UNARR_PERSONALITIES=prowlarr unarrd --data data --import-from copy &
make http-audit AUDIT_APP=prowlarr ORIGINAL_URL=http://127.0.0.1:9696 \
    PROWLARR_URL=http://127.0.0.1:9697
```

## Again with 3.2.1.5871

On 2026-12-21 the workflow `upstream-checks` ran the HTTP audit on the port
of that release (#193): 292 requests, 4 with a difference, 6 more with a
deliberate one (`/ping`). None came with the release:

- `delete-without-id` and `command-get-missing` were the two that the first
  run had left open. The original's API code is the same in both releases.
  Both are fixed since (#200).
- `download-grab-limit-reached` (301 from the original, 429 from Unarr): the
  original writes a grab to its history after it answers. The golden list
  waits two seconds before the second download; the audit takes only the
  list's `GET` lines, without the pause. After the pause the golden is 429
  too, and the contract test compares it.
- `served-unreachable` (500 from the original, 200 from Unarr): the
  fixture script leaves `torznab.invalid` out of the original's proxy, so
  that its name has no address, while Unarr's confined copy sends every
  host to the mock, which answers for it. With the host unreachable both
  answer 500: the golden, and the contract test.

The audit was made again on 2026-12-22, after #200: 292 requests, 1 with a
difference, `served-unreachable`, for the reason above. The two that #200
fixed are gone, and `download-grab-limit-reached` was 429 from both: the
original had written the first grab in time.
