#!/usr/bin/env python3
"""The metadata servers' check (issue #9, section 7).

Skyhook, `api.radarr.video` and `api.lidarr.audio` change without a
release, and so do the Servarr services the mock answers for while an
original records (`services.sonarr.tv`, `radarr.servarr.com`,
`lidarr.servarr.com`). Tests never contact them, so
a change shows first on the homelab. This asks each of them for the items
`tests/fixtures/metadata/` holds and compares the shape of the answers
(status, keys, value types) with the recorded ones; values are not
compared, since the data moves every day.

    scripts/metadata-check.py plan                 the requests, one per line
    scripts/metadata-check.py ask --out DIR        ask, compare, write DIR/report.{json,md}
    scripts/metadata-check.py issue --report FILE  open the issue of a difference,
                                                   unless one with its title is open

Every request is the one Unarr sends today (`crates/unarr-core`: the
metadata providers, the health check's ping), with Unarr's headers: the
pinned original's user agent (`docs/DESIGN.md` section 7: the maintainer
keeps it), `Accept: application/json`, gzip. The update check and the
notifications, which only the originals ask, go with the original's query.
Lidarr's `search/fingerprint` is a POST of the recording ids as a JSON
list, as Unarr sends it; its fixture is named by that body.
Hand-made fixtures (XEM, Simkl, the two IMDb lists) and the artwork are
not asked.

A difference is: another status; a key every recorded item had and no
answered item has; a key every answered item has and no recorded item had;
a value of a type the recorded ones never had (null aside). A host that
does not answer, or answers 5xx, is noted, not a difference. `ask` exits 0
whatever it finds: the workflow `metadata-servers` is never blocking; it
writes `differs=true|false` to `$GITHUB_OUTPUT`.

`issue` needs GITHUB_TOKEN and GITHUB_REPOSITORY (the workflow's job token).
"""

from __future__ import annotations

import argparse
import datetime
import gzip
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
FIXTURES = REPO / "tests" / "fixtures" / "metadata"

# The hosts asked, and the personality whose identity Unarr uses there.
HOSTS = {
    "skyhook.sonarr.tv": "sonarr",
    "services.sonarr.tv": "sonarr",
    "api.radarr.video": "radarr",
    "radarr.servarr.com": "radarr",
    "api.lidarr.audio": "lidarr",
    "lidarr.servarr.com": "lidarr",
}
APP_NAMES = {"sonarr": "Sonarr", "radarr": "Radarr", "lidarr": "Lidarr"}
# `crates/unarr-core/src/http.rs`, ORIGINAL_PLATFORM.
PLATFORM = "ubuntu 24.04"
# The .NET runtime the pinned tarball ships with (`<App>.runtimeconfig.json`),
# which the originals report to their update and notification services.
# The services' answer does not depend on it for the mock, which serves one
# recording for every version; a test checks it against a fetched tarball.
RUNTIME = {"sonarr": "6.0.13", "radarr": "10.0.16", "lidarr": "8.0.27"}
# The update branch each original follows by default.
BRANCH = {"sonarr": "main", "radarr": "master", "lidarr": "master"}
# Lidarr's search terms whose slug lost a character (the fixture's name
# keeps the query slugged): the term as it was asked.
SPELLED = {"the-la-s": "the la's"}
# Fixtures nobody recorded: asking the real host would compare a made-up
# answer, or fetch someone's data.
HAND_MADE = {
    "api.radarr.video/v1/list/imdb/ur0000001": "hand-made, with a made-up list id",
    "api.radarr.video/v1/list/imdb/top250": "hand-made, two movies of four fields each where the real list has whole movies",
}

ISSUE_TITLE = "Metadata servers: an answer no longer has the recorded shape"
USER_AGENT_GITHUB = "unarr-metadata-check"
DELAY = 1.0  # seconds between two requests, not to load the hosts
TIMEOUT = 30
MAX_DETAILS = 25  # lines per fixture in the report
MAX_BODY = 60000  # characters of an issue body


def die(msg: str) -> None:
    print(f"metadata-check: {msg}", file=sys.stderr)
    sys.exit(2)


def pin_version(app: str, root: Path = REPO) -> str:
    text = (root / "upstream" / f"{app}.pin").read_text()
    m = re.search(r"^version\s*=\s*(\S+)\s*$", text, re.M)
    if not m:
        die(f"no version in upstream/{app}.pin")
    return m.group(1)


def user_agent(app: str, root: Path = REPO) -> str:
    """`servarr_proxy_user_agent`: the pinned original's."""
    return f"{APP_NAMES[app]}/{pin_version(app, root)} ({PLATFORM})"


# --- Which request each fixture answers ----------------------------------


@dataclass
class Request:
    fixture: str  # <host>/<name>, without .json
    app: str
    url: str
    status: int  # the recorded one
    body: bytes | None = None  # a POST's, as Unarr sends it


def escape_data_string(s: str) -> str:
    """`crates/unarr-core/src/indexers/request.rs`: RFC 3986 unreserved kept."""
    return urllib.parse.quote(s, safe="-_.~")


# Skyhook's id lookups by another id: `tvdb:`, `tmdb:`, `imdb:`, `tvmaze:`.
ID_TERM = re.compile(r"^(tvdb|tmdb|imdb|tvmaze)-([a-z0-9]+)$")
MBID = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
LIDARR_SEARCH = re.compile(r"api/v0\.4/search/type-(all|artist|album)-query-([a-z0-9-]+?)"
                           r"(?:-artist(?:-([a-z0-9-]+?))?-includetracks-1)?")
LIDARR_FINGERPRINT = re.compile(rf"api/v0\.4/search/fingerprint/((?:{MBID}-)*{MBID})")


def body_for(host: str, name: str) -> bytes | None:
    """The body of a POST Unarr sends for the fixture `name` of `host`, or
    None for a GET: Lidarr's `search/fingerprint`, the recording ids as a
    JSON list (`search_by_recording_ids`)."""
    m = LIDARR_FINGERPRINT.fullmatch(name) if host == "api.lidarr.audio" else None
    if not m:
        return None
    ids = re.findall(MBID, m.group(1))
    return json.dumps(ids, separators=(",", ":")).encode()


def query_for(host: str, name: str) -> tuple[str, str] | None:
    """The path and query Unarr asks for the fixture `name` of `host`, or
    None when the fixture has no rule here. The fixture's name keeps the
    query slugged (`scripts/mock-servarr.py`, `metadata_name`), so the
    query is rebuilt from it; a test checks that it names the same file."""
    app = HOSTS[host]
    if host == "skyhook.sonarr.tv":
        if re.fullmatch(r"v1/tvdb/shows/en/\d+", name):
            return "/" + name, ""
        m = re.fullmatch(r"v1/tvdb/search/en/term-([a-z0-9-]+)", name)
        if m:
            slugged = m.group(1)
            idm = ID_TERM.match(slugged)
            term = f"{idm.group(1)}:{idm.group(2)}" if idm else slugged.replace("-", " ")
            return "/v1/tvdb/search/en/", "term=" + escape_data_string(term)
        return None
    if host == "api.radarr.video":
        if re.fullmatch(r"v1/movie/(\d+|imdb/tt\d+|collection/\d+)|v1/list/imdb/[a-z0-9]+", name):
            return "/" + name, ""
        m = re.fullmatch(r"v1/search/q-([a-z0-9-]+?)-year(?:-(\d{4}))?", name)
        if m:
            # The term carries `+` for its spaces (movies/metadata.rs, search).
            q = "+".join(escape_data_string(w) for w in m.group(1).split("-"))
            return "/v1/search", f"q={q}&year={m.group(2) or ''}"
        if name == "v1/movie/changed":
            # One recording whatever the moment; Unarr asks from the last
            # refresh, rounded down to the hour, a quarter of an hour early.
            since = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=1, minutes=15))
            return "/" + name, "since=" + escape_data_string(since.strftime("%Y-%m-%dT%H:00:00"))
        return None
    if host == "api.lidarr.audio":
        if re.fullmatch(rf"api/v0\.4/(artist|album)/{MBID}", name):
            return "/" + name, ""
        if LIDARR_FINGERPRINT.fullmatch(name):
            return "/api/v0.4/search/fingerprint", ""
        m = LIDARR_SEARCH.fullmatch(name)
        if m:
            # As `LidarrMetadata::search` builds it: the term lowered, and
            # for albums the artist and the tracks.
            term = SPELLED.get(m.group(2), m.group(2).replace("-", " "))
            query = [("type", m.group(1)), ("query", term)]
            if name.endswith("-includetracks-1"):
                artist = m.group(3) or ""
                query += [("artist", SPELLED.get(artist, artist.replace("-", " "))), ("includeTracks", "1")]
            return "/api/v0.4/search", urllib.parse.urlencode(query)
        return None
    # The Servarr services. Unarr asks the ping, the daily series and the
    # scene mappings bare; the update check and the notifications are the
    # original's (UpdatePackageProvider, ServerSideNotificationService).
    if name in ("v1/ping", "v1/dailyseries", "v1/scenemapping"):
        if host in ("radarr.servarr.com", "lidarr.servarr.com") and name != "v1/ping":
            return None
        return "/" + name, ""
    common = [("version", pin_version(app)), ("os", "linux"), ("arch", "X64"), ("runtime", "netcore"),
              ("runtimeVer", RUNTIME[app])]
    if name == "v1/notification":
        return "/" + name, urllib.parse.urlencode(common + [("branch", BRANCH[app])])
    if name == f"v1/update/{BRANCH[app]}":
        return "/" + name, urllib.parse.urlencode(common + [("dbType", "sqLite"), ("includeMajorVersion", "true")])
    if name == f"v1/update/{BRANCH[app]}/changes":
        return "/" + name, urllib.parse.urlencode(common)
    return None


def fixtures(root: Path = FIXTURES) -> list[tuple[str, str]]:
    """(host, name) of every recorded answer of the hosts asked."""
    out = []
    for host in sorted(HOSTS):
        base = root / host
        for path in sorted(base.rglob("*.json")):
            out.append((host, path.relative_to(base).as_posix().removesuffix(".json")))
    return out


def plan(root: Path = FIXTURES) -> tuple[list[Request], list[tuple[str, str]]]:
    """The requests, and the fixtures left out with the reason."""
    requests, skipped = [], []
    for host, name in fixtures(root):
        fixture = f"{host}/{name}"
        if fixture in HAND_MADE:
            skipped.append((fixture, HAND_MADE[fixture]))
            continue
        asked = query_for(host, name)
        if asked is None:
            die(f"no request is known for the fixture {fixture}: add its rule to query_for")
        path, query = asked
        status_file = root / host / f"{name}.status"
        status = int(status_file.read_text()) if status_file.is_file() else 200
        url = f"https://{host}{path}" + (f"?{query}" if query else "")
        requests.append(Request(fixture, HOSTS[host], url, status, body_for(host, name)))
    return requests, skipped


# --- Shapes ---------------------------------------------------------------
#
# A shape is a dict from kind to what is known of it: "null", "boolean",
# "number", "string" map to True; "object" to {"keys": {key: shape},
# "required": set of the keys every object had}; "array" to the shape of
# the items, or None when every array was empty.


def kind(value) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, (int, float)):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    return "object"


def shape(value) -> dict:
    k = kind(value)
    if k == "object":
        return {"object": {"keys": {key: shape(v) for key, v in value.items()}, "required": set(value)}}
    if k == "array":
        items = None
        for item in value:
            items = merge(items, shape(item))
        return {"array": items}
    return {k: True}


def merge(a: dict | None, b: dict | None) -> dict | None:
    if a is None:
        return b
    if b is None:
        return a
    out = dict(a)
    for k, v in b.items():
        if k not in out:
            out[k] = v
        elif k == "object":
            keys = dict(out[k]["keys"])
            for key, s in v["keys"].items():
                keys[key] = merge(keys.get(key), s)
            out[k] = {"keys": keys, "required": out[k]["required"] & v["required"]}
        elif k == "array":
            out[k] = merge(out[k], v)
    return out


def compare(recorded: dict | None, answered: dict | None, path: str = "$") -> list[str]:
    """What in `answered` breaks the shape of `recorded`."""
    if recorded is None or answered is None:
        return []
    out = []
    rec_kinds = set(recorded) - {"null"}
    new_kinds = set(answered) - {"null"} - rec_kinds
    if rec_kinds and new_kinds:
        out.append(f"{path}: {' or '.join(sorted(new_kinds))} where it was {' or '.join(sorted(rec_kinds))}")
    if "object" in recorded and "object" in answered:
        rec, ans = recorded["object"], answered["object"]
        for key in sorted(rec["required"] - set(ans["keys"])):
            out.append(f"{path}.{key}: missing")
        for key in sorted(ans["required"] - set(rec["keys"])):
            out.append(f"{path}.{key}: new")
        for key in sorted(set(rec["keys"]) & set(ans["keys"])):
            out += compare(rec["keys"][key], ans["keys"][key], f"{path}.{key}")
    if "array" in recorded and "array" in answered:
        out += compare(recorded["array"], answered["array"], f"{path}[]")
    return out


# --- Asking ---------------------------------------------------------------


@dataclass
class Outcome:
    fixture: str
    url: str
    status: int | None = None
    differences: list[str] = field(default_factory=list)
    unreachable: str | None = None


def fetch(url: str, ua: str, body: bytes | None = None) -> tuple[int, bytes]:
    headers = {"User-Agent": ua, "Accept": "application/json", "Accept-Encoding": "gzip"}
    if body is not None:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(url, data=body, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT) as resp:
            status, body, enc = resp.status, resp.read(), resp.headers.get("Content-Encoding", "")
    except urllib.error.HTTPError as err:
        status, body, enc = err.code, err.read(), err.headers.get("Content-Encoding", "")
    if enc.lower() == "gzip":
        body = gzip.decompress(body)
    return status, body


def check(req: Request, status: int, body: bytes, root: Path = FIXTURES) -> Outcome:
    """Compare one answer with its recording."""
    out = Outcome(req.fixture, req.url, status)
    if status != req.status:
        out.differences.append(f"status {status} where it was {req.status}")
        return out
    recorded_text = (root / f"{req.fixture}.json").read_text()
    try:
        recorded = json.loads(recorded_text)
    except ValueError:
        return out  # not JSON when recorded: the status is all there is to compare
    try:
        answered = json.loads(body)
    except ValueError:
        out.differences.append("the answer is not JSON")
        return out
    out.differences = compare(shape(recorded), shape(answered))
    return out


def ask(requests: list[Request], fetcher=fetch, delay: float = DELAY, root: Path = FIXTURES) -> list[Outcome]:
    outcomes = []
    agents = {app: user_agent(app) for app in APP_NAMES}
    for i, req in enumerate(requests):
        if i and delay:
            time.sleep(delay)
        failure = None
        for attempt in range(2):
            try:
                status, body = (fetcher(req.url, agents[req.app], req.body) if req.body is not None
                                else fetcher(req.url, agents[req.app]))
            except (urllib.error.URLError, OSError, EOFError) as err:
                failure = f"no answer: {err}"
            else:
                if status < 500:
                    outcomes.append(check(req, status, body, root))
                    failure = None
                    break
                failure = f"status {status}"
            if attempt == 0 and delay:
                time.sleep(delay * 5)
        if failure:
            outcomes.append(Outcome(req.fixture, req.url, unreachable=failure))
        print(f"{req.fixture}: " + (failure or (f"{len(outcomes[-1].differences)} difference(s)"
                                                if outcomes[-1].differences else "same shape")), flush=True)
    return outcomes


# --- The report and the issue ----------------------------------------------


def clean(text: str, limit: int = 200) -> str:
    """Upstream text as inert markdown: one line, no backtick, no mention."""
    text = re.sub(r"[\x00-\x1f`]", " ", str(text)).replace("@", "@​")
    return text if len(text) <= limit else text[:limit] + "…"


def report(outcomes: list[Outcome], skipped: list[tuple[str, str]], when: str, run_url: str = "") -> dict:
    differs = [o for o in outcomes if o.differences]
    return {
        "checked_at": when,
        "run": run_url,
        "asked": len(outcomes),
        "differences": [{"fixture": o.fixture, "url": o.url, "status": o.status, "details": o.differences}
                        for o in differs],
        "unreachable": [{"fixture": o.fixture, "url": o.url, "why": o.unreachable}
                        for o in outcomes if o.unreachable],
        "skipped": [{"fixture": f, "why": why} for f, why in skipped],
    }


def render(rep: dict) -> str:
    lines = [f"Checked on {clean(rep.get('checked_at', ''))}: {int(rep.get('asked', 0))} answers asked of the "
             "metadata servers and the Servarr services, compared with `tests/fixtures/metadata/` "
             "(issue #9, section 7)."]
    if rep.get("run"):
        lines.append(f"Run: {clean(rep['run'], 300)}")
    diffs = rep.get("differences") or []
    lines += ["", f"## Differences ({len(diffs)})", ""]
    if not diffs:
        lines.append("None: every answer has the recorded shape.")
    for d in diffs:
        lines.append(f"- `{clean(d.get('fixture'))}`, asked as `{clean(d.get('url'), 300)}`")
        details = d.get("details") or []
        for detail in details[:MAX_DETAILS]:
            lines.append(f"  - `{clean(detail)}`")
        if len(details) > MAX_DETAILS:
            lines.append(f"  - and {len(details) - MAX_DETAILS} more")
    unreachable = rep.get("unreachable") or []
    if unreachable:
        lines += ["", f"## Not answered ({len(unreachable)}), not counted as differences", ""]
        lines += [f"- `{clean(u.get('fixture'))}`: {clean(u.get('why'))}" for u in unreachable]
    if diffs:
        lines += ["", "## What to do", "",
                  "- Check that Unarr still reads the new shape: `crates/unarr-core/src/metadata/` (Skyhook, "
                  "the Servarr services), `crates/unarr-core/src/movies/metadata.rs` (`api.radarr.video`), "
                  "`crates/unarr-core/src/music/metadata.rs` (`api.lidarr.audio`).",
                  "- Record the answers again as `tests/fixtures/metadata/README.md` says (remove the file, "
                  "then `RECORD_METADATA=1 make golden`, `make golden-radarr` or `make golden-lidarr-library`), "
                  "and follow what changes in the "
                  "goldens.",
                  "- The check runs again every day and does not open a second issue while this one is open: "
                  "close it once the fixtures are recorded again."]
    body = "\n".join(lines) + "\n"
    if len(body) > MAX_BODY:
        body = body[:MAX_BODY] + "\n\n(cut: the whole report is the run's artifact)\n"
    return body


def write_output(values: dict) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    if path:
        with open(path, "a", encoding="utf-8") as out:
            out.write("".join(f"{k}={v}\n" for k, v in values.items()))


class GitHub:
    def __init__(self, repo: str, token: str, api: str = "https://api.github.com"):
        if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo or ""):
            die(f"not a repository: {repo!r}")
        if not token:
            die("GITHUB_TOKEN is not set")
        self.repo, self.token, self.api = repo, token, api.rstrip("/")

    def call(self, method: str, path: str, body: dict | None = None):
        headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28",
                   "User-Agent": USER_AGENT_GITHUB, "Authorization": f"Bearer {self.token}"}
        data = None
        if body is not None:
            data, headers["Content-Type"] = json.dumps(body).encode(), "application/json"
        request = urllib.request.Request(f"{self.api}/repos/{self.repo}{path}", data=data, headers=headers,
                                         method=method)
        try:
            with urllib.request.urlopen(request, timeout=60) as resp:
                raw = resp.read()
        except urllib.error.HTTPError as err:
            die(f"{method} {path}: {err.code} {err.read()[:300].decode(errors='replace')}")
        except (urllib.error.URLError, OSError) as err:
            die(f"{method} {path}: {err}")
        return json.loads(raw) if raw else None

    def open_issue_titled(self, title: str) -> int | None:
        for page in range(1, 11):
            issues = self.call("GET", f"/issues?state=open&per_page=100&page={page}")
            if not isinstance(issues, list):
                die("GET /issues: not a list")
            for issue in issues:
                if "pull_request" not in issue and issue.get("title") == title:
                    return issue.get("number")
            if len(issues) < 100:
                break
        return None


def open_issue(rep: dict, gh: GitHub) -> int | None:
    """The issue of the report's differences: none without differences, the
    open one when an issue with the title is open, else a new one."""
    if not rep.get("differences"):
        print("no difference: no issue")
        return None
    found = gh.open_issue_titled(ISSUE_TITLE)
    if found:
        print(f"issue #{found} is open with the same title: no second one")
        return found
    issue = gh.call("POST", "/issues", {"title": ISSUE_TITLE, "body": render(rep)})
    number = issue.get("number") if isinstance(issue, dict) else None
    print(f"opened issue #{number}")
    return number


def main(argv: list[str] | None = None) -> None:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("plan", help="print the requests, asking nothing")
    a = sub.add_parser("ask", help="ask the hosts and compare")
    a.add_argument("--out", type=Path, required=True)
    a.add_argument("--delay", type=float, default=DELAY)
    i = sub.add_parser("issue", help="open the issue of a report's differences")
    i.add_argument("--report", type=Path, required=True)
    args = ap.parse_args(argv)

    if args.cmd == "plan":
        requests, skipped = plan()
        agents = {app: user_agent(app) for app in APP_NAMES}
        for r in requests:
            print(f"{r.status} {r.url}" + (f" POST {r.body.decode()}" if r.body is not None else "") + f"  [{agents[r.app]}]")
        for fixture, why in skipped:
            print(f"skipped {fixture}: {why}")
        return
    if args.cmd == "ask":
        requests, skipped = plan()
        outcomes = ask(requests, delay=args.delay)
        when = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
        run_url = ""
        if os.environ.get("GITHUB_RUN_ID") and os.environ.get("GITHUB_REPOSITORY"):
            run_url = (f"{os.environ.get('GITHUB_SERVER_URL', 'https://github.com')}/"
                       f"{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}")
        rep = report(outcomes, skipped, when, run_url)
        args.out.mkdir(parents=True, exist_ok=True)
        (args.out / "report.json").write_text(json.dumps(rep, indent=1) + "\n")
        (args.out / "report.md").write_text(render(rep))
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a", encoding="utf-8") as out:
                out.write(render(rep))
        differs = bool(rep["differences"])
        write_output({"differs": str(differs).lower()})
        print(f"{len(rep['differences'])} with a difference, {len(rep['unreachable'])} not answered, "
              f"{len(outcomes)} asked; report in {args.out}")
        return
    rep = json.loads(args.report.read_text())
    if not isinstance(rep, dict):
        die("the report is not an object")
    gh = GitHub(os.environ.get("GITHUB_REPOSITORY", ""), os.environ.get("GITHUB_TOKEN", ""),
                os.environ.get("GITHUB_API_URL") or "https://api.github.com")
    open_issue(rep, gh)


if __name__ == "__main__":
    main()
