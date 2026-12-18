#!/usr/bin/env python3
"""Measure the original Prowlarr, Sonarr and Radarr beside Unarr's three.

`scripts/compare-originals.py` measures Sonarr and Radarr on their own
libraries without a network; Prowlarr's work (a sync into the applications,
a search fanned out to its indexers) needs the mock trackers and the
applications reachable, so it is measured here, one side at a time, on the
Prowlarr fixture (20 indexers, 21,185 history rows) and the real library:

- the originals: `scripts/prowlarr-fixture.sh shell` with `GOLDEN_APPS=1`
  and the sync suite's setup (`tests/fixtures/prowlarr/sync/setup.sh`), so
  the real Sonarr and Radarr run beside the real Prowlarr, the mock as the
  only way out of the three: three processes;
- Unarr: `unarrd` (``--unarrd``, a release build by default) with the three
  personalities, imported from copies of the same fixtures, set up alike,
  the same mock as the HTTP proxy of each personality (Settings > General,
  local addresses bypassed, written into the copies before the import):
  one process.

Prowlarr reaches the applications as `sonarr.test` and `radarr.test`, which
the mock passes on to the ports, and Lidarr as the mock's `lidarr.test`; the
applications reach it back as `prowlarr.test`. Each side then: idle
``--idle`` seconds; a forced `ApplicationIndexerSync` timed to its end (and
the applications' indexer lists settled); a search with no indexer named
(all of them), twice, the second timed (the first may pass the rate
limit); RAM (RSS and anonymous, `/proc/<pid>/smaps_rollup`, summed over the
side's processes) and CPU (`utime + stime`) at each point. Unarr is started
once to import and stopped before it is measured; the originals start on
fresh copies with their scheduled tasks marked as just run.

With ``--lidarr`` each side also runs Lidarr on its fixture (9 artists),
idle beside the others: the original Lidarr from `scripts/lidarr-fixture.sh
shell` (its own mock, on port 18990, its only way out), a fourth process,
and Unarr's fourth personality in the same process, confined to the mock
as the others. Prowlarr's sync still goes to the mock's `lidarr.test` on
both sides.

    make ui && cargo build --release -p unarrd
    python3 -I scripts/compare-prowlarr.py [--lidarr]

Writes `.cache/compare/prowlarr/report.md` and `results.json`
(`.cache/compare/prowlarr-lidarr/` with ``--lidarr``).
"""

from __future__ import annotations

import argparse
import datetime
import importlib.util
import json
import os
import shutil
import signal
import sqlite3
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
KEY = "0123456789abcdef0123456789abcdef"
PORTS = {"sonarr": 8989, "radarr": 7878, "prowlarr": 9696, "lidarr": 8686}
API = {"sonarr": "/api/v3", "radarr": "/api/v3", "prowlarr": "/api/v1", "lidarr": "/api/v1"}
# The applications measured: Lidarr joins them with --lidarr (main).
APPS = ["sonarr", "radarr", "prowlarr"]
MOCK_PORT = 18989
LIDARR_MOCK_PORT = 18990
TICK = os.sysconf("SC_CLK_TCK")
MIB = 1 << 20
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
OUT = REPO / ".cache/compare/prowlarr"


def cached(app: str) -> Path:
    """Where `make ui` and the fixture scripts keep an original: UNARR_CACHE
    holds them all side by side (`Sonarr/`, `Radarr/`, `Prowlarr/`, the
    mock's certificate), as in the fixture scripts and compare-originals.py."""
    cache = os.environ.get("UNARR_CACHE")
    return Path(cache) if cache else REPO / ".cache" / app


def confinement():
    """`scripts/confine-to-mock.py`, loaded by path (its name has hyphens)."""
    spec = importlib.util.spec_from_file_location("confine_to_mock", Path(__file__).with_name("confine-to-mock.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module
QUERY = "the pitt"


def log(*a):
    print("[compare-prowlarr]", *a, file=sys.stderr, flush=True)


def call(app: str, path: str, method: str = "GET", body=None, timeout: float = 600):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{PORTS[app]}{API[app]}{path}",
        data=data,
        method=method,
        headers={"X-Api-Key": KEY, "Content-Type": "application/json"},
    )
    with OPENER.open(req, timeout=timeout) as r:
        raw = r.read()
    return json.loads(raw) if raw else None


def up(app: str) -> bool:
    try:
        call(app, "/system/status", timeout=2)
        return True
    except Exception:
        return False


def wait_up(apps, seconds: int = 180):
    end = time.time() + seconds
    while time.time() < end:
        if all(up(a) for a in apps):
            return
        time.sleep(1)
    raise SystemExit(f"not up after {seconds} s: {[a for a in apps if not up(a)]}")


def memory(pid: int) -> dict:
    out = {"rss": 0, "anon": 0}
    try:
        for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            k, _, v = line.partition(":")
            if k == "Rss":
                out["rss"] = int(v.split()[0]) * 1024
            elif k == "Anonymous":
                out["anon"] = int(v.split()[0]) * 1024
    except OSError:
        pass
    return out


def cpu(pid: int) -> float:
    try:
        f = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    except OSError:
        return 0.0
    return (int(f[11]) + int(f[12]) + int(f[13]) + int(f[14])) / TICK


def sample(pids: list[int]) -> dict:
    m = [memory(p) for p in pids]
    return {
        "rss": sum(x["rss"] for x in m) / MIB,
        "anon": sum(x["anon"] for x in m) / MIB,
        "cpu": sum(cpu(p) for p in pids),
    }


def pids_of(binaries: list[Path]) -> list[int]:
    wanted = {str(b.resolve()) for b in binaries}
    found = []
    for entry in Path("/proc").iterdir():
        if entry.name.isdigit():
            try:
                if os.readlink(entry / "exe") in wanted:
                    found.append(int(entry.name))
            except OSError:
                pass
    return found


def indexer_names(app: str) -> list[str]:
    return sorted(i["name"] for i in call(app, "/indexer"))


def sync() -> dict:
    """A forced sync, to the command's end and the applications settled."""
    before = {a: indexer_names(a) for a in ("sonarr", "radarr")}
    t0 = time.monotonic()
    cmd = call("prowlarr", "/command", "POST", {"name": "ApplicationIndexerSync", "forceSync": True})
    while True:
        state = call("prowlarr", f"/command/{cmd['id']}")
        if state["status"] in ("completed", "failed", "aborted", "cancelled", "orphaned"):
            break
        time.sleep(0.05)
    command = time.monotonic() - t0
    # Unarr runs the sync in its command; the original too. The
    # applications' lists are read until two reads a second apart agree.
    last = None
    while True:
        now = {a: indexer_names(a) for a in ("sonarr", "radarr")}
        if now == last:
            break
        last = now
        time.sleep(1)
    return {
        "status": state["status"],
        "seconds": command,
        "before": {a: len(v) for a, v in before.items()},
        "after": {a: len(v) for a, v in last.items()},
    }


def search() -> dict:
    times, counts = [], []
    for _ in range(2):
        t0 = time.monotonic()
        found = call("prowlarr", "/search?" + urllib.parse.urlencode({"query": QUERY, "type": "search", "limit": 100, "offset": 0}))
        times.append(time.monotonic() - t0)
        counts.append(len(found))
    return {"seconds": times, "releases": counts}


def measure(pids_fn, idle: int) -> dict:
    pids = pids_fn()
    log(f"measuring {len(pids)} processes: idle {idle} s")
    start = sample(pids)
    time.sleep(idle)
    idle_s = sample(pids)
    log("sync")
    s = sync()
    after_sync = sample(pids)
    log("search")
    q = search()
    after_search = sample(pids)
    return {
        "processes": len(pids),
        "start": start,
        "idle": idle_s,
        "idle_cpu_per_hour": (idle_s["cpu"] - start["cpu"]) / idle * 3600,
        "sync": s,
        "after_sync": after_sync,
        "search": q,
        "after_search": after_search,
        "versions": {a: call(a, "/system/status").get("version") for a in APPS},
    }


def mark_tasks_run(db: Path):
    c = sqlite3.connect(db)
    c.execute(
        "update ScheduledTasks set LastExecution=?",
        (datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ"),),
    )
    c.commit()
    c.close()


def originals(idle: int, out: Path) -> dict:
    env = dict(os.environ, GOLDEN_APPS="1", GOLDEN_SETUP="tests/fixtures/prowlarr/sync/setup.sh")
    env.pop("SHELL_DIRECT", None)
    procs = []
    with open(out / "originals.log", "w") as fixture_log:
        procs.append(subprocess.Popen(
            ["scripts/prowlarr-fixture.sh", "shell"], cwd=REPO, env=env, start_new_session=True,
            stdout=fixture_log, stderr=subprocess.STDOUT,
        ))
    if "lidarr" in APPS:
        # Its own mock, on a port of its own: the metadata server's answers.
        lidarr_env = dict(os.environ, MOCK_PORT=str(LIDARR_MOCK_PORT))
        lidarr_env.pop("SHELL_DIRECT", None)
        with open(out / "originals-lidarr.log", "w") as fixture_log:
            procs.append(subprocess.Popen(
                ["scripts/lidarr-fixture.sh", "shell"], cwd=REPO, env=lidarr_env, start_new_session=True,
                stdout=fixture_log, stderr=subprocess.STDOUT,
            ))
    try:
        wait_up(APPS, 300)
        binaries = [cached(app) / f"{app.capitalize()}/{app.capitalize()}" for app in APPS]
        return measure(lambda: pids_of(binaries), idle)
    finally:
        for proc in procs:
            os.killpg(proc.pid, signal.SIGTERM)
        for proc in procs:
            proc.wait(timeout=120)


def mock(cert: Path, key: Path, out: Path, fixtures: Path = REPO / "tests/fixtures") -> subprocess.Popen:
    args = [
        sys.executable, "-I", str(REPO / "scripts/mock-servarr.py"), "--listen", f"127.0.0.1:{MOCK_PORT}",
        "--fixtures", str(fixtures), "--log", str(out / "mock.jsonl"),
        "--tls-cert", str(cert), "--tls-key", str(key),
        "--forward", f"sonarr.test=127.0.0.1:{PORTS['sonarr']}", "--forward", f"radarr.test=127.0.0.1:{PORTS['radarr']}",
        "--forward", f"prowlarr.test=127.0.0.1:{PORTS['prowlarr']}", "--forward-quiet", "prowlarr.test",
        "--lidarr", "lidarr.test",
    ]
    p = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    time.sleep(2)
    return p


def refuse_unconfined():
    """Stop unless each personality's proxy is the mock on this machine."""
    for app in APPS:
        problem = confinement().check(call(app, "/config/host"))
        if problem:
            raise SystemExit(f"Unarr's {app} is not confined to the mock: {problem}")


def unarr(unarrd: Path, idle: int, out: Path) -> dict:
    root = out / "unarr"
    shutil.rmtree(root, ignore_errors=True)
    src = root / "import"
    for app in APPS:
        (src / app).mkdir(parents=True)
        shutil.copy(REPO / f"tests/fixtures/{app}/{app}.db", src / app)
        shutil.copy(REPO / f"tests/fixtures/{app}/config.xml", src / app)
        mark_tasks_run(src / app / f"{app}.db")
        confinement().confine(src / app / f"{app}.db", MOCK_PORT)
    db = src / "prowlarr/prowlarr.db"
    c = sqlite3.connect(db)
    c.executescript((REPO / "tests/fixtures/prowlarr/golden/setup.sql").read_text(encoding="utf-8"))
    c.commit()
    c.close()
    subprocess.run(["bash", str(REPO / "tests/fixtures/prowlarr/sync/setup.sh"), str(src / "prowlarr"), "prowlarr.db"], check=True)
    bin_copy = root / "bin/unarrd"
    bin_copy.parent.mkdir(parents=True)
    shutil.copy(unarrd, bin_copy)
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("UNARR_", "RUST_LOG")) and k.lower() not in ("https_proxy", "http_proxy", "all_proxy", "no_proxy")}
    env["UNARR_PERSONALITIES"] = ",".join(APPS)
    # The search cache off: each search reaches the mock, as the original's.
    env["UNARR_SEARCH_CACHE_MINUTES"] = "0"
    # The proxy is the copies' own settings (confine-to-mock.py, above):
    # unarrd's clients carry them, and ignore the environment's proxy.
    cmd = [str(bin_copy), "--data", str(root / "data"), "--import-from", ",".join(str(src / a) for a in APPS)]

    def start():
        return subprocess.Popen(cmd, env=env, stdout=open(root / "unarrd.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)

    cert, key = cached("prowlarr") / "mock-tls.crt", cached("prowlarr") / "mock-tls.key"
    if not cert.is_file():
        raise SystemExit(f"no {cert}: run 'make prowlarr' once, which makes the mock's certificate")
    m = mock(cert, key, out)
    try:
        # The first start imports (the scheduled tasks come marked as just
        # run), and is not measured.
        first = start()
        try:
            wait_up(APPS)
            refuse_unconfined()
            time.sleep(30)
        finally:
            first.send_signal(signal.SIGTERM)
            first.wait(timeout=60)
        proc = start()
        try:
            wait_up(APPS)
            refuse_unconfined()
            return measure(lambda: [proc.pid], idle)
        finally:
            proc.send_signal(signal.SIGTERM)
            proc.wait(timeout=60)
    finally:
        os.killpg(m.pid, signal.SIGTERM)
        m.wait(timeout=30)


def report(res: dict) -> str:
    o, u = res["originals"], res["unarr"]

    def mem(s):
        return f"{s['rss']:.0f} / {s['anon']:.0f}"

    count = {3: "three", 4: "four"}[len(APPS)]
    rows = [
        f"| | The originals ({count} processes) | Unarr (one process) |",
        "|---|--:|--:|",
        f"| Idle, after {res['idle']} s: RSS / anonymous, MiB | {mem(o['idle'])} | {mem(u['idle'])} |",
        f"| Idle CPU, s/h | {o['idle_cpu_per_hour']:.1f} | {u['idle_cpu_per_hour']:.1f} |",
        f"| A forced sync (`ApplicationIndexerSync`), s | {o['sync']['seconds']:.2f} | {u['sync']['seconds']:.2f} |",
        f"| CPU of the sync, s | {o['after_sync']['cpu'] - o['idle']['cpu']:.2f} | {u['after_sync']['cpu'] - u['idle']['cpu']:.2f} |",
        f"| After the sync: RSS / anonymous, MiB | {mem(o['after_sync'])} | {mem(u['after_sync'])} |",
        f"| A search fanned out to every indexer, second call, s | {o['search']['seconds'][1]:.2f} | {u['search']['seconds'][1]:.2f} |",
        f"| Releases it returned | {o['search']['releases'][1]} | {u['search']['releases'][1]} |",
        f"| CPU of the two searches, s | {o['after_search']['cpu'] - o['after_sync']['cpu']:.2f} | {u['after_search']['cpu'] - u['after_sync']['cpu']:.2f} |",
        f"| After the searches: RSS / anonymous, MiB | {mem(o['after_search'])} | {mem(u['after_search'])} |",
    ]
    v = o["versions"]
    head = (
        f"Prowlarr {v['prowlarr']}, Sonarr {v['sonarr']}, Radarr {v['radarr']}"
        + (f", Lidarr {v['lidarr']}" if "lidarr" in v else "")
        + f" against Unarr `{res['unarr_build']}`; "
        f"applications' indexers after the sync: originals {o['sync']['after']}, Unarr {u['sync']['after']}.\n\n"
    )
    return head + "\n".join(rows) + "\n"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--unarrd", type=Path, default=REPO / "target/release/unarrd")
    ap.add_argument("--idle", type=int, default=180)
    ap.add_argument("--out", type=Path, help="default .cache/compare/prowlarr, .cache/compare/prowlarr-lidarr with --lidarr")
    ap.add_argument("--only", choices=("originals", "unarr"))
    ap.add_argument("--lidarr", action="store_true", help="also Lidarr on its fixture, idle beside the others: four originals against four personalities")
    a = ap.parse_args()
    if a.lidarr:
        APPS.append("lidarr")
    a.out = a.out or (OUT.with_name("prowlarr-lidarr") if a.lidarr else OUT)
    if os.environ.get("UNARR_NO_ORIGINAL") and a.only != "unarr":
        raise SystemExit("UNARR_NO_ORIGINAL is set: no original runs here (upstream/PORTING.md, fixed rule 3)")
    a.out.mkdir(parents=True, exist_ok=True)
    results_file = a.out / "results.json"
    res = json.loads(results_file.read_text()) if results_file.is_file() and a.only else {}
    res["idle"] = a.idle
    build = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=REPO, capture_output=True, text=True).stdout.strip()
    dirty = subprocess.run(["git", "status", "--porcelain"], cwd=REPO, capture_output=True, text=True).stdout.strip()
    res["unarr_build"] = build + ("+changes" if dirty else "")
    if a.only != "unarr":
        log("the originals")
        res["originals"] = originals(a.idle, a.out)
    if a.only != "originals":
        log("Unarr")
        res["unarr"] = unarr(a.unarrd.resolve(), a.idle, a.out)
    results_file.write_text(json.dumps(res, indent=1))
    if "originals" in res and "unarr" in res:
        (a.out / "report.md").write_text(report(res))
        print(report(res))


if __name__ == "__main__":
    main()
