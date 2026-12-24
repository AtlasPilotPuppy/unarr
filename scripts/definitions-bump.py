#!/usr/bin/env python3
"""Move the pin of Prowlarr's indexer definitions after a triage that passed.

The definitions' pin, ``upstream/prowlarr-definitions.pin``, is their cursor
(phase 5, decision 6C). ``scripts/definitions-triage.py`` runs the changes
since it against the mocks every week; when no run fails, this script moves
the pin to the triage's target as a person did by hand: the new ``commit``
and ``date``, the copy fetched as ``make ui`` does, the tests, and the
goldens that change recorded again by the pinned original reading the new
copy. The workflow ``upstream`` then opens the draft PR from
``prowlarr/definitions-<commit>``. It is the release chain of
``scripts/pin-bump.py`` and ``scripts/upstream-workflow.py``, reused::

    scripts/definitions-bump.py plan --report .cache/upstream-definitions/report.json --out DIR
    scripts/definitions-bump.py bump                               # every step, locally
    scripts/definitions-bump.py bump --steps fetch                 # the job with the network
    scripts/definitions-bump.py bump --steps record                # the job without one
    scripts/definitions-bump.py bump --steps apply,test,summary
    scripts/definitions-bump.py pr --work DIR

``plan``
    What the run does, from the triage's ``report.json``: ``failed`` (a run
    failed: the issue is opened by ``definitions-triage.py issue`` and the
    pin does not move), ``untested`` (the tests were not run), ``none``
    (no definition changed), ``open`` (a pull request from a
    ``prowlarr/definitions-*`` branch is open: one at a time, the newer
    commit comes after it), ``branch`` (such a branch exists with no pull
    request, as the publish job leaves it without ``UPSTREAM_TOKEN``:
    nothing pushed), or ``bump``.

The steps of ``bump``, in order; each reads what the earlier ones left in
the work directory, ``<UNARR_CACHE or .cache>/bump/prowlarr-definitions``,
so that they run in different jobs, as the release's do:

``fetch``
    The plan again from the report (``bump`` only), then what the record
    step needs without a network: the pinned original's tarball, checked
    against ``upstream/prowlarr.pin``, and the definitions at the target
    and at the pin (``scripts/prowlarr-fixture.sh fetch-definitions``, git
    checks them by the commit). Writes ``bump.json``, and the report as
    ``triage.json`` and ``triage.md``, which ``upstream-workflow.py
    assemble`` takes as the trusted files.
``record``
    The pinned original, the same binary as the goldens', records the
    request lists of ``pin-bump.py`` twice: reading the copy at the target,
    then the pinned copy (the baseline). Not the native indexers' lists
    (``natives-*``), which read no definition, nor those it cannot record
    with no network (``BY_HAND``: ``sync`` needs the real Sonarr and Radarr
    beside it). Writes only the work directory.
``apply``
    The recordings compared with HEAD's (``pin-bump.py``, the work directory
    read as untrusted); the definitions at the target fetched where the
    tests read them (``prowlarr-fixture.sh definitions``); then the writes:
    the pin's ``commit`` and ``date``, and only the recordings and schemas
    the new copy changed: changed beyond the instants with it, and not with
    the pinned copy. A recording of the same original changes from one run
    to the next (elapsed times, ids, the links' tokens: 43 of the 229 files
    of ``golden`` on 4 December 2026); a file that changes with both copies
    is not written, nor the original's own log lines (``RUNS_OWN``), and
    the summary names them.
``test``
    ``pin-bump.py``'s: ``cargo test --workspace`` and the scripts' tests.
``summary``
    ``summary.md`` and ``summary.json``: the definitions, the goldens
    recorded again, the tests, and what is left to check by hand.

``pr`` commits what ``apply`` wrote (only the pin, the goldens and the
schemas), pushes ``prowlarr/definitions-<commit 12>`` and, with
``UPSTREAM_TOKEN``, opens the draft PR with the summary as its first
comment (``upstream-workflow.py``'s ``push_branch`` and ``open_draft``).

No tracker or indexer is contacted: the original records against the
mocks with no network. Upstream text is data: no commit subject reaches
the PR; definition names are printed in code spans.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shutil
import sys
import time
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
UPSTREAM = REPO / "upstream"
PIN = UPSTREAM / "prowlarr-definitions.pin"
KEY = "prowlarr-definitions"
BRANCH_PREFIX = "prowlarr/definitions-"
STEPS = ("fetch", "record", "apply", "test", "summary")
ACTIONS = ("failed", "untested", "none", "open", "branch", "bump")
DATE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(Z|[+-]\d{2}:\d{2})$")
# The request lists the record step leaves to a person, and why.
BY_HAND = {
    "sync": "it records the original syncing into the real Sonarr and Radarr, which the job without a network "
            "does not have: `make golden-prowlarr-sync`, then `cargo test -p unarr-api --test prowlarr_sync`",
}
# The suite whose lists read no definition: the native indexers are code of
# the original, not Cardigann definitions (tests/fixtures/prowlarr/natives).
UNTIED = "natives"
# Recordings that are the run's own, whatever the definitions: the
# original's log lines (the contract tests compare their shape only), which
# a line logged a moment earlier or later changes. Named, never written.
RUNS_OWN = ("tests/fixtures/prowlarr/golden/log.json",)
# What a recording becomes in the tree: written when it changed beyond the
# instants with the new copy, and stayed QUIET with the pinned one.
WRITTEN = ("values", "shape", "status", "new")
QUIET = ("same", "time")


def _load(name: str, file: str):
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / file)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


bump = _load("pin_bump", "pin-bump.py")
dt = _load("definitions_triage", "definitions-triage.py")
wf = _load("upstream_workflow", "upstream-workflow.py")
APP = bump.APPS["prowlarr"]


def log(msg: str) -> None:
    print(f"[definitions-bump] {msg}", file=sys.stderr, flush=True)


def die(msg: str) -> None:
    raise SystemExit(f"[definitions-bump] {msg}")


def branch_name(commit: str) -> str:
    if not bump.triage.SHA.match(commit):
        die(f"not a commit: {commit!r}")
    return f"{BRANCH_PREFIX}{commit[:12]}"


# --- plan -------------------------------------------------------------------


def open_definitions(pulls: list, repo: str) -> list[dict]:
    """The open pull requests of this repository from a definitions branch."""
    out = []
    for pr in pulls:
        head = pr.get("head") or {}
        ref = str(head.get("ref", ""))
        if (ref.startswith(BRANCH_PREFIX) and (head.get("repo") or {}).get("full_name") == repo
                and isinstance(pr.get("number"), int)):
            out.append({"number": pr["number"], "branch": ref})
    return sorted(out, key=lambda p: p["number"])


def decide(report: dict, pulls: list, branches: list[str], repo: str) -> dict:
    """What the run does with the pin, from the triage's report."""
    pin, target = report.get("pin") or {}, report.get("target") or {}
    plan: dict = {"action": "", "message": "",
                  "from": {"commit": pin.get("commit"), "date": pin.get("date")},
                  "to": {"commit": target.get("commit"), "date": target.get("date")}}
    if dt.failed(report):
        plan["action"] = "failed"
        plan["message"] = "a run of the triage failed: the issue, and the pin stays"
        return plan
    if not report.get("commits") or target.get("commit") == pin.get("commit"):
        plan["action"] = "none"
        plan["message"] = "no definition changed since the pin: nothing to do"
        return plan
    if not report.get("runs"):
        plan["action"] = "untested"
        plan["message"] = "the triage did not run the tests (RUN=1): the pin stays"
        return plan
    branch = branch_name(str(target.get("commit")))
    plan["branch"] = branch
    found = open_definitions(pulls, repo)
    if found:
        plan["action"] = "open"
        plan["pr"] = found[0]["number"]
        plan["message"] = (f"a move of the definitions is open: #{found[0]['number']} ({found[0]['branch']}); "
                           "the newer commit comes after it, never in a second pull request")
        return plan
    # Any definitions branch left without its pull request, not only this
    # target's: without UPSTREAM_TOKEN the publish job pushes a branch and
    # opens nothing, and next week's target would push another one.
    left = sorted(b for b in branches if b.startswith(BRANCH_PREFIX))
    if left:
        same = branch if branch in left else left[0]
        plan["action"] = "branch"
        plan["message"] = (f"the branch {same} exists with no open pull request: nothing pushed, the pin moves "
                           "again once its pull request is opened and merged, or the branch deleted")
        return plan
    plan["action"] = "bump"
    plan["message"] = (f"the definitions {str(pin.get('commit'))[:12]} -> {str(target.get('commit'))[:12]}: "
                       f"the pin moves, then the draft pull request from {branch}")
    return plan


def check_report(report) -> dict:
    """The triage's report: the values the plan acts on, checked."""
    ok = isinstance(report, dict) and all(isinstance(report.get(k), dict) for k in ("pin", "target"))
    ok = ok and bool(bump.triage.SHA.match(str(report["pin"].get("commit"))))
    ok = ok and bool(bump.triage.SHA.match(str(report["target"].get("commit"))))
    ok = ok and bool(DATE.match(str(report["target"].get("date"))))
    ok = ok and isinstance(report.get("commits"), list) and isinstance(report.get("changed", []), list)
    if not ok:
        die("the report is not a triage's")
    return report


def branches_of(gh) -> list[str]:
    refs = gh.call("GET", f"/git/matching-refs/heads/{BRANCH_PREFIX}") or []
    return [str(r["ref"]).removeprefix("refs/heads/") for r in refs
            if isinstance(r, dict) and str(r.get("ref", "")).startswith("refs/heads/")]


def plan_from(report_path: Path, pulls_file: str | None = None, branches_file: str | None = None,
              ask: bool = True) -> dict:
    """The plan from the report; GitHub asked for the open pull requests
    and the branches unless `ask` is false (the fetch step, which may run
    by hand: the plan step asked before it, and `pr` asks again)."""
    report = check_report(json.loads(report_path.read_text(encoding="utf-8")))
    pulls: list = []
    branches: list[str] = []
    repo = os.environ.get("GITHUB_REPOSITORY", "")
    quick = decide(report, [], [], repo)
    if quick["action"] == "bump" and ask:
        if pulls_file is not None:
            pulls = json.loads(Path(pulls_file).read_text())
            branches = json.loads(Path(branches_file).read_text()) if branches_file else []
        else:
            gh = wf.github_from_env()
            repo = gh.repo
            pulls, branches = gh.open_pulls(), branches_of(gh)
    plan = decide(report, pulls, branches, repo)
    plan.update({"commits": len(report["commits"]), "changed": len(report.get("changed", [])),
                 "listed": [c["name"] for c in report.get("changed", [])
                            if isinstance(c, dict) and c.get("on_list") and bump.NAME.match(str(c.get("name")))]})
    return plan


def cmd_plan(args) -> int:
    plan = plan_from(Path(args.report), args.pulls, args.branches)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    bump.write_json(out / "plan.json", plan)
    print(plan["message"])
    wf.write_outputs(args.github_output, {"action": plan["action"], "target": plan["to"]["commit"],
                                          "branch": plan.get("branch", ""), "pr": plan.get("pr", "")})
    wf.append_summary(f"**Prowlarr definitions**: {plan['message']}")
    return 0


# --- the steps --------------------------------------------------------------


def read_bump(ctx) -> dict:
    path = ctx.path("bump.json")
    if not path.exists():
        die(f"no {path}: run the fetch step first")
    data = bump.read_json(path)
    ok = (data.get("app") == KEY and all(bump.triage.SHA.match(str(data.get(s, {}).get("commit")))
                                         for s in ("from", "to"))
          and DATE.match(str(data["to"].get("date"))) and data.get("branch") == branch_name(data["to"]["commit"])
          and bump.SHA256.match(str(data.get("prowlarr", {}).get("sha256")))
          and bump.NAME.match(str(data["prowlarr"].get("asset"))))
    if not ok:
        die(f"{path}: odd values")
    return data


def tarball_of(version: str) -> str:
    lock = bump.triage.read_lock(UPSTREAM / "prowlarr.lock")
    return APP.asset.format(branch=lock.branch, version=version)


def step_fetch(ctx) -> None:
    report_path = ctx.report or bump.cache_dir() / "upstream-definitions" / "report.json"
    if not report_path.exists():
        die(f"no {report_path}: run `make upstream-prowlarr-definitions RUN=1` first")
    plan = plan_from(report_path, ask=False)
    if plan["action"] != "bump":
        log(plan["message"])
        raise SystemExit(0 if plan["action"] in ("none", "open", "branch") else 1)
    pin = bump.read_pin(UPSTREAM / "prowlarr.pin")
    asset = tarball_of(pin["version"])
    src = bump.fixture_cache(APP) / asset
    if not src.is_file() or bump.sha256_file(src) != pin["sha256"]:
        die(f"no {src} with the pinned SHA-256: run `make ui` first (UNARR_NO_ORIGINAL=1 is enough)")
    if ctx.work.exists():
        shutil.rmtree(ctx.work)
    original = ctx.path("original")
    original.mkdir(parents=True)
    for cache, side in ((original, "to"), (ctx.path("original", "baseline"), "from")):
        cache.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, cache / asset)
        commit = plan[side]["commit"]
        code = bump.run(["bash", str(APP.fixture_script), "fetch-definitions"], ctx.path("logs", "definitions.log"),
                        dict(os.environ, UNARR_CACHE=str(cache), PROWLARR_DEFINITIONS_COMMIT=commit))
        if code != 0:
            die(f"the definitions at {commit[:12]} were not fetched (exit {code}), "
                f"see {ctx.path('logs', 'definitions.log')}")
    data = {"app": KEY, "from": plan["from"], "to": plan["to"], "branch": plan["branch"],
            "commits": plan["commits"], "changed": plan["changed"], "listed": plan["listed"],
            "prowlarr": {"version": pin["version"], "sha256": pin["sha256"], "asset": asset},
            "fetched_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}
    bump.write_json(ctx.path("bump.json"), data)
    shutil.copyfile(report_path, ctx.path("triage.json"))
    md = report_path.with_name("report.md")
    ctx.path("triage.md").write_text(md.read_text(encoding="utf-8") if md.exists() else "")
    log(f"fetched: Prowlarr {pin['version']} and the definitions at {plan['to']['commit'][:12]} in {original}")


def recordable(ctx) -> list:
    """The lists the record step records: not those left to a person, nor
    the native indexers' and the custom scripts', which read no definition."""
    return [g for g in bump.golden_lists(APP, ctx.lists)
            if g.key not in BY_HAND and not g.key.startswith((f"{UNTIED}-", bump.SCRIPT_LISTS))]


def step_record(ctx) -> None:
    data = read_bump(ctx)
    version, sha = data["prowlarr"]["version"], data["prowlarr"]["sha256"]
    for cache in (ctx.path("original"), ctx.path("original", "baseline")):
        tarball = cache / data["prowlarr"]["asset"]
        if not tarball.is_file() or bump.sha256_file(tarball) != sha:
            die(f"{tarball} is missing or not the pinned one: run the fetch step again")
    started = time.monotonic()
    result = bump.record_with(ctx, version, sha, ctx.path("original"), ctx.path("recorded"), ctx.path("logs"),
                              recordable(ctx), migrate=False,
                              extra_env={"PROWLARR_DEFINITIONS_COMMIT": data["to"]["commit"]})
    result["baseline"] = bump.record_with(ctx, version, sha, ctx.path("original", "baseline"), ctx.path("baseline"),
                                          ctx.path("baseline-logs"), recordable(ctx), migrate=False,
                                          extra_env={"PROWLARR_DEFINITIONS_COMMIT": data["from"]["commit"]})
    result["by_hand"] = sorted(BY_HAND)
    result["seconds"] = round(time.monotonic() - started, 1)
    bump.write_json(ctx.path("record.json"), result)
    failed = [e["list"] for e in result["lists"] if not e["ok"]]
    log(f"recorded in {result['seconds']}s" + (f"; failed: {', '.join(failed)}" if failed else ""))


def read_record(ctx) -> dict:
    """record.json of the job that ran the original: untrusted, its shape
    checked before anything reads it."""
    path = ctx.path("record.json")
    if not path.exists():
        die(f"no {path}: run the record step first")
    record = bump.read_json(path)
    def runs(side) -> bool:
        lists = side.get("lists") if isinstance(side, dict) else None
        return isinstance(lists, list) and all(
            isinstance(e, dict) and isinstance(e.get("list"), str) and bump.NAME.match(e["list"])
            and isinstance(e.get("exit"), int) and bump.is_number(e.get("seconds")) and isinstance(e.get("ok"), bool)
            for e in lists)

    ok = runs(record) and runs(record.get("baseline")) and bump.is_number(record.get("seconds"))
    if not ok:
        die(f"{path}: values the summary will not print")
    return record


def written(changes: dict, schemas: dict, base: dict, base_schemas: dict) -> tuple[list[tuple[str, str]], list[str]]:
    """The recordings and schema files the new copy changed: changed beyond
    the instants with it, and not with the pinned copy (`base`, the
    baseline). The only ones copied into the tree; those that changed with
    both, or that the baseline did not record, are noise or a change hidden
    in it, and are named (the tree's paths)."""
    out, noisy = [], []

    def kind(where: dict, key: str | None, name: str):
        files = where.get(key, {}) if key is not None else where
        return files.get(name, {}).get("kind")

    pairs = [(src, dest, changes["lists"], base["lists"], Path(src).parent.name) for src, dest in changes["copy"]]
    pairs += [(src, dest, schemas["files"], base_schemas["files"], None) for src, dest in schemas["copy"]]
    for src, dest, new, old, key in pairs:
        name = Path(src).name
        if kind(new, key, name) not in WRITTEN:
            continue
        # The baseline must have compared the file and found it unchanged:
        # a list or schema the baseline did not record counts as noise.
        if kind(old, key, name) not in QUIET or str(Path(dest).relative_to(REPO)) in RUNS_OWN:
            noisy.append(str(Path(dest).relative_to(REPO)))
        else:
            out.append((src, dest))
    return out, sorted(noisy)


def step_apply(ctx) -> None:
    data = read_bump(ctx)
    record = read_record(ctx)
    if not any(e["list"] == "golden" and e["ok"] for e in record["lists"]):
        die("the main list (golden) was not recorded: nothing applied")
    started = time.monotonic()
    # The checks: no tracked file changes until they have all passed.
    changes = bump.recorded_changes(ctx, record)
    schemas = bump.schema_changes(ctx)
    base = bump.recorded_changes(ctx, record, "baseline")
    base_schemas = bump.schema_changes(ctx, "baseline")
    copies, noisy = written(changes, schemas, base, base_schemas)
    code = bump.run(["bash", str(APP.fixture_script), "definitions"], ctx.path("logs", "definitions.log"),
                    dict(os.environ, PROWLARR_DEFINITIONS_COMMIT=data["to"]["commit"]))
    if code != 0:
        die(f"the definitions at {data['to']['commit'][:12]} were not copied (exit {code}), "
            f"see {ctx.path('logs', 'definitions.log')}; no tracked file changed")
    # The writes.
    for src, dest in copies:
        Path(dest).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dest)
    text = bump.replace_values(PIN.read_text(), data["to"], ("commit", "date"), str(PIN))
    PIN.write_text(text)
    applied = {"pin": data["to"], "recordings": changes["lists"], "schemas": schemas["files"],
               "written": sorted(str(Path(d).relative_to(REPO)) for _, d in copies), "noisy": noisy,
               "seconds": round(time.monotonic() - started, 1)}
    bump.write_json(ctx.path("apply.json"), applied)
    log(f"pinned the definitions at {data['to']['commit'][:12]}; {len(copies)} recordings and schemas written")


def render_summary(ctx) -> tuple[str, dict]:
    data = read_bump(ctx)
    record = read_record(ctx) if ctx.path("record.json").exists() else {}
    applied = bump.read_json(ctx.path("apply.json")) if ctx.path("apply.json").exists() else {}
    tests = bump.read_json(ctx.path("tests.json")) if ctx.path("tests.json").exists() else {}
    tri = bump.read_json(ctx.path("triage.json")) if ctx.path("triage.json").exists() else {}
    old, new = data["from"], data["to"]
    lines = [f"# Prowlarr definitions `{old['commit'][:12]}` → `{new['commit'][:12]}`", "",
             "## The definitions", ""]
    lines.append(f"- `Prowlarr/Indexers` `{old['commit']}` ({bump.md(old.get('date'), 40)}) → `{new['commit']}` "
                 f"({bump.md(new['date'], 40)}): {data['commits']} commits touch the definitions, "
                 f"{data['changed']} definitions changed"
                 + (", on the list: " + ", ".join(f"`{n}`" for n in data["listed"]) if data["listed"]
                    else ", none on the list") + ". The triage's table is in `triage.md` of the work directory.")
    runs = tri.get("runs") if isinstance(tri.get("runs"), dict) else {}
    if runs:
        lines.append("- The triage's runs against the mocks: " + "; ".join(
            f"`{name}` {r.get('status')}" for name, r in sorted(runs.items())
            if name in dt.RUNS and r.get("status") in ("ok", "skipped", "failed")) + ".")
    lines.append(f"- Recorded with the pinned original, Prowlarr {data['prowlarr']['version']} "
                 "(`upstream/prowlarr.pin`), reading the copy at the target, with no network.")
    lines.append("")
    summary: dict = {"app": KEY, "from": old, "to": new, "branch": data["branch"]}
    if applied:
        lines += ["## Written", ""]
        lines.append(f"- `upstream/prowlarr-definitions.pin`: commit `{new['commit']}`, date `{new['date']}`.")
        lines.append("")
        lines += bump.kinds_table(applied.get("recordings", {}))
        lines.append("")
        files = applied.get("written", [])
        if files:
            lines.append(f"Written, changed beyond the instants ({len(files)}):")
            lines.append("")
            lines += [f"- `{f}`" for f in files[:200]]
            if len(files) > 200:
                lines.append(f"- … {len(files) - 200} more")
        else:
            lines.append("No recording changed beyond the instants: the pin alone moves.")
        lines.append("")
        summary["written"] = len(files)
    if tests:
        cargo, scripts = tests.get("cargo", {}), tests.get("scripts", {})
        lines += ["## Tests", ""]
        lines.append(f"`cargo test --workspace --no-fail-fast`: {cargo.get('passed')} passed, "
                     f"{cargo.get('failed')} failed; `make test-scripts`: exit {scripts.get('exit')}.")
        for f in cargo.get("failures", [])[:40]:
            lines.append(f"- {bump.md(f.get('name'), 100)} ({bump.md(f.get('target'), 60)})"
                         + (" (passed when run again: flaky)" if f.get("rerun") == "passed" else ""))
        for f in scripts.get("failures", [])[:20]:
            lines.append(f"- {bump.md(f.get('name'), 100)} ({bump.md(f.get('target'), 60)})")
        lines.append("")
        summary["tests"] = {"passed": cargo.get("passed"), "failed": cargo.get("failed"),
                            "scripts_exit": scripts.get("exit")}
    lines += ["## Left to check by hand", ""]
    noisy = applied.get("noisy", [])
    if noisy:
        lines.append(f"- {len(noisy)} recordings that change from one recording to the next, so not written: "
                     "a change the new copy made in them is hidden in that noise. A contract test that fails on "
                     "one is recorded again by hand (`make golden-prowlarr*`): "
                     + ", ".join(f"`{n}`" for n in noisy[:60]) + (" …" if len(noisy) > 60 else "") + ".")
    for name, why in sorted(BY_HAND.items()):
        lines.append(f"- The list `{name}`, not recorded: {why}, if a definition of an indexer it syncs changed.")
    failed = [e["list"] for e in record.get("lists", []) if not e["ok"]]
    if failed:
        lines.append("- Lists whose recording failed, so left as they were: " + ", ".join(f"`{n}`" for n in failed)
                     + "; their logs are in the work directory.")
    base_failed = [e["list"] for e in (record.get("baseline") or {}).get("lists", []) if not e["ok"]]
    if base_failed:
        lines.append("- Lists whose baseline recording failed, so nothing of them written: "
                     + ", ".join(f"`{n}`" for n in base_failed) + "; their logs are in `baseline-logs/`.")
    lines.append("- The definitions users get at run time come from the Servarr server, not from this pin "
                 "(phase 5, decision 7): the pin moves what the tests and the image's fallback read.")
    lines.append("")
    summary["failed_lists"] = failed
    return "\n".join(lines), summary


def step_summary(ctx) -> None:
    text, data = render_summary(ctx)
    ctx.path("summary.md").write_text(text)
    bump.write_json(ctx.path("summary.json"), data)
    print(text)


STEP_FUNCTIONS = {"fetch": step_fetch, "record": step_record, "apply": step_apply, "test": bump.step_test,
                  "summary": step_summary}


# --- pr ---------------------------------------------------------------------


def allowed_path(path: str) -> bool:
    """What `apply` writes in the tree: the definitions' pin, and the
    recordings and schemas of a bump of Prowlarr, not its own pin."""
    return path == "upstream/prowlarr-definitions.pin" or (path != "upstream/prowlarr.pin"
                                                            and wf.allowed_path("prowlarr", path))


def render_pr(data: dict, summary: dict, run_url: str) -> tuple[str, str]:
    old, new = data["from"]["commit"], data["to"]["commit"]
    title = f"Prowlarr definitions {old[:12]} → {new[:12]}"
    tests = summary.get("tests") or {}
    lines = ["## Definitions", "",
             f"`upstream/prowlarr-definitions.pin` moves from `Prowlarr/Indexers` `{old[:12]}` to `{new[:12]}` "
             f"({data['commits']} commits, {data['changed']} definitions changed), after the weekly triage "
             "ran them against the mocks and no run failed.", ""]
    parts = [f"{summary.get('written', 0)} recordings and schemas written again by the pinned original reading "
             "the new copy"]
    if wf.as_int(tests.get("passed")) is not None and wf.as_int(tests.get("failed")) is not None:
        parts.append(f"`cargo test --workspace` {tests['passed']} passed, {tests['failed']} failed")
    run = f", in [this run]({run_url})" if run_url else ""
    lines.append(f"- Bump (`make bump-prowlarr-definitions`{run}): " + "; ".join(parts) + ".")
    lines += ["", "The summary is the first comment below, with what is left to check by hand; the work directory "
              "is the artifact `bump-prowlarr-definitions` of the run."]
    return title, "\n".join(lines) + "\n"


def cmd_pr(args) -> int:
    ctx = context(args)
    data = read_bump(ctx)
    summary = json.loads(ctx.path("summary.json").read_text())
    if summary.get("to") != data["to"] or summary.get("app") != KEY:
        die("the summary is not of this bump")
    if dt.read_pin(PIN).commit != data["to"]["commit"]:
        die(f"{PIN.relative_to(REPO)} is not at {data['to']['commit'][:12]}: the bump was not applied")
    paths = wf.changed_paths()
    if not paths:
        die("the bump changed nothing in the tree")
    stray = [p for p in paths if not allowed_path(p)]
    if stray:
        die("files the bump does not write have changed, nothing committed: " + ", ".join(stray[:20]))
    write_token = os.environ.get("UPSTREAM_TOKEN") or None
    gh = wf.github_from_env(("UPSTREAM_TOKEN", "GITHUB_TOKEN"))
    report = {"pin": {"commit": data["from"]["commit"]}, "target": data["to"], "commits": [None], "runs": {"x": {}}}
    again = decide(report, gh.open_pulls(), branches_of(gh), gh.repo)
    outputs = {"pr": "", "branch": "", "app": KEY, "target": data["to"]["commit"], "jump": "", "url": "",
               "opened": "false"}
    if again["action"] != "bump":
        print(again["message"])
        wf.append_summary(f"**Prowlarr definitions**: nothing pushed, {again['message']}")
        wf.write_outputs(args.github_output, dict(outputs, pr=again.get("pr", "")))
        return 0
    branch = data["branch"]
    body = (f"The copy of Prowlarr/Indexers goes from {data['from']['commit'][:12]} to {data['to']['commit'][:12]}, "
            "after the weekly triage ran the changes against the mocks: the pin, and the goldens the pinned "
            "original records differently from the new copy.")
    wf.push_branch(gh, args.remote, branch, paths, f"Move Prowlarr's definitions to {data['to']['commit'][:12]}",
                   body)
    title, pr_body = render_pr(data, summary, wf.run_link(gh)[1])
    comment = wf.render_comment({"app": KEY}, ctx.path("summary.md").read_text(encoding="utf-8"),
                                f"make bump-{KEY}")
    number, url, opened, msg = wf.open_draft(gh, write_token, work=ctx.work, branch=branch, base=args.base,
                                             title=title, body=pr_body, comment=comment, label=None,
                                             artifact=f"bump-{KEY}")
    print(msg)
    wf.append_summary(f"**Prowlarr definitions**: {msg}" + (f": {url}" if opened else ""))
    wf.write_outputs(args.github_output, dict(outputs, pr=number, branch=branch, url=url, opened=str(opened).lower()))
    return 0


# --- main -------------------------------------------------------------------


def context(args):
    work = (Path(args.work) if getattr(args, "work", None) else bump.cache_dir() / "bump" / KEY).resolve()
    ctx = bump.Context(app=APP, work=work, lists=[s for s in (getattr(args, "lists", "") or "").split(",") if s]
                       or None)
    ctx.report = Path(args.report) if getattr(args, "report", None) else None
    return ctx


def cmd_bump(args) -> int:
    ctx = context(args)
    wanted = [s.strip() for s in (args.steps or ",".join(STEPS)).split(",") if s.strip()]
    unknown = [s for s in wanted if s not in STEPS]
    if unknown:
        die(f"unknown step {', '.join(unknown)}: the steps are {', '.join(STEPS)}")
    for step in (s for s in STEPS if s in wanted):
        started = time.monotonic()
        STEP_FUNCTIONS[step](ctx)
        log(f"step {step} done in {time.monotonic() - started:.0f}s")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="command", required=True)
    p = sub.add_parser("plan", help="what the run does with the pin, from the triage's report")
    p.add_argument("--report", required=True)
    p.add_argument("--out", required=True, help="where plan.json goes")
    p.add_argument("--pulls", help="the open pull requests as the API lists them (a file), instead of asking it")
    p.add_argument("--branches", help="the prowlarr/definitions-* branches (a JSON list), with --pulls")
    p.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT"))
    b = sub.add_parser("bump", help="move the pin and record again (the steps)")
    b.add_argument("--steps", help=f"comma-separated, run in the order {','.join(STEPS)} (default: all)")
    b.add_argument("--work", help=f"the work directory (default: <UNARR_CACHE or .cache>/bump/{KEY})")
    b.add_argument("--report", help="the triage's report.json (default: <cache>/upstream-definitions/report.json)")
    b.add_argument("--lists", help="record only these request lists (comma-separated)")
    r = sub.add_parser("pr", help="commit the move, push the branch, open the draft PR")
    r.add_argument("--work")
    r.add_argument("--base", default="main")
    r.add_argument("--remote", default="origin", help="where to push (default: origin)")
    r.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT"))
    args = ap.parse_args(argv)
    try:
        return {"plan": cmd_plan, "bump": cmd_bump, "pr": cmd_pr}[args.command](args)
    except (bump.triage.GitError, ValueError) as err:
        die(str(err))
    return 1


if __name__ == "__main__":
    sys.exit(main())
