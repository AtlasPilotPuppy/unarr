"""Tests of scripts/pin-bump.py (and of what it needs from record-golden.py
and port-vectors.py), on made-up data and the repository's own files: no
network, no original run. Run with `make test-scripts` (part of `make check`)."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent.parent
REPO = SCRIPTS.parent


def load(name: str, file: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / file)
    module = importlib.util.module_from_spec(spec)
    # Registered first: dataclasses look their module up by name.
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


bump = load("pin_bump", "pin-bump.py")
recorder = load("record_golden", "record-golden.py")
vectors = load("port_vectors", "port-vectors.py")

RADARR, SONARR, PROWLARR = bump.APPS["radarr"], bump.APPS["sonarr"], bump.APPS["prowlarr"]
LIDARR = bump.APPS["lidarr"]


class Temp(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="pin-bump-test-"))
        self.addCleanup(shutil.rmtree, self.tmp)


class PinAndCursor(Temp):
    VALUES = {"version": "7.1.0.300", "build_time": "2026-11-16T10:00:00Z", "migration": 243,
              "sha256": "1" * 64}

    def test_the_pin_gets_the_new_values_and_keeps_its_comments(self):
        pin = self.tmp / "radarr.pin"
        shutil.copy(REPO / "upstream" / "radarr.pin", pin)
        before = pin.read_text()
        bump.write_pin(pin, self.VALUES)
        after = pin.read_text()
        self.assertEqual(bump.read_pin(pin), {k: str(v) for k, v in self.VALUES.items()})
        comments = [line for line in before.splitlines() if line.startswith("#")]
        self.assertEqual(comments, [line for line in after.splitlines() if line.startswith("#")])
        self.assertEqual(len(before.splitlines()), len(after.splitlines()))

    def test_odd_values_are_refused_and_nothing_is_written(self):
        pin = self.tmp / "radarr.pin"
        shutil.copy(REPO / "upstream" / "radarr.pin", pin)
        before = pin.read_text()
        for key, value in (("sha256", "abc"), ("build_time", "2026-11-16 10:00"), ("migration", "243"),
                           ("version", "7.0"), ("migration", 0)):
            with self.subTest(key=key, value=value), self.assertRaises(SystemExit):
                bump.write_pin(pin, dict(self.VALUES, **{key: value}))
        self.assertEqual(pin.read_text(), before)

    def test_a_key_written_twice_or_missing_is_refused(self):
        pin = self.tmp / "x.pin"
        pin.write_text("version = 1.0.0.1\nversion = 1.0.0.2\nbuild_time = x\nmigration = 1\nsha256 = y\n")
        with self.assertRaises(SystemExit):
            bump.write_pin(pin, self.VALUES)
        pin.write_text("version = 1.0.0.1\nbuild_time = x\nmigration = 1\n")
        with self.assertRaises(SystemExit):
            bump.write_pin(pin, self.VALUES)

    def test_the_cursor_moves_to_the_release_and_its_commit(self):
        lock = self.tmp / "radarr.lock"
        shutil.copy(REPO / "upstream" / "radarr.lock", lock)
        bump.write_lock(lock, "7.1.0.300", "0123456789abcdef0123456789abcdef01234567")
        read = bump.triage.read_lock(lock)
        self.assertEqual(str(read.release), "7.1.0.300")
        self.assertEqual(read.commit, "0123456789abcdef0123456789abcdef01234567")
        self.assertEqual(read.branch, "master")
        with self.assertRaises(SystemExit):
            bump.write_lock(lock, "7.1.0.300", "af772b0")


class RequestLists(Temp):
    def test_names_recorded_by_a_list(self):
        text = "# header\n\nsystem-status GET /api/v3/system/status\nsleep 5\nmock - POST /control/x\n" \
               "mock mock-sent GET /control/sent\nmovie-add POST /api/v3/movie bodies/movie.json\nscript script-add\n"
        self.assertEqual(bump.parse_requests(text), ["system-status", "mock-sent", "movie-add", "script-add"])
        with self.assertRaises(SystemExit):
            bump.parse_requests("../escape GET /x\n")

    def test_every_list_of_the_repository_is_understood(self):
        for app in (SONARR, RADARR):
            lists = bump.golden_lists(app)
            self.assertEqual(lists[0].key, "golden")
            for g in lists:
                with self.subTest(app=app.key, list=g.key):
                    self.assertTrue(g.names)
                    # What the bump expects a recording to write is what was committed.
                    for name in g.outputs(app):
                        self.assertTrue((g.dir / name).exists(), f"{g.dir / name}")
        hub = next(g for g in bump.golden_lists(SONARR) if g.key == "golden-hub")
        self.assertEqual(hub.env.get("GOLDEN_SIGNALR"), "1")
        self.assertIn("signalr.json", hub.outputs(SONARR))
        main = bump.golden_lists(SONARR)[0]
        self.assertNotIn("signalr.json", main.outputs(SONARR))
        self.assertIn("signalr.json", bump.golden_lists(RADARR)[0].outputs(RADARR))
        legacy = next(g for g in bump.golden_lists(RADARR) if g.key == "golden-legacy-user")
        self.assertIn("config-after.xml", legacy.outputs(RADARR))
        self.assertTrue(legacy.env["GOLDEN_SETUP"].endswith("golden-legacy-user/setup.sh"))

    def test_the_custom_scripts_lists_are_recorded_as_their_make_target_does(self):
        recipe = (REPO / "Makefile").read_text().split("\ngolden-script:", 1)[1].split("\n\n", 1)[0]
        self.assertIn(f"GOLDEN_SETUP={bump.SCRIPT_SETUP}", recipe)
        self.assertTrue((REPO / bump.SCRIPT_SETUP).is_file())
        for app in (SONARR, RADARR, LIDARR, PROWLARR):
            lists = [g for g in bump.golden_lists(app) if g.key.startswith(bump.SCRIPT_LISTS)]
            self.assertEqual([g.key for g in lists], ["golden-script", "golden-script-health"])
            for g in lists:
                with self.subTest(app=app.key, list=g.key):
                    self.assertEqual(g.env, {"GOLDEN_SETUP": bump.SCRIPT_SETUP})
                    self.assertEqual(sorted(g.outputs(app)), sorted(p.name for p in g.dir.glob("*.json")))

    def test_a_header_the_bump_cannot_follow_is_refused(self):
        d = "tests/fixtures/radarr/golden-x"
        good = f"# A list.\n#\n#   GOLDEN_REQUESTS={d}/requests.txt \\\n#       GOLDEN_OUT={d} make golden-radarr\n"
        self.assertEqual(bump.parse_header(good, d), {"GOLDEN_REQUESTS": f"{d}/requests.txt", "GOLDEN_OUT": d})
        for header in (
            f"#   NEW_KNOB=1 GOLDEN_OUT={d} make golden-radarr\n",
            f"#   GOLDEN_OUT=tests/fixtures/radarr/golden make golden-radarr\n",
            f"#   GOLDEN_SETUP=/tmp/setup.sh GOLDEN_OUT={d} make golden-radarr\n",
            f"#   GOLDEN_SETUP={d}/../../../../scripts/x.sh GOLDEN_OUT={d} make golden-radarr\n",
        ):
            with self.subTest(header=header), self.assertRaises(SystemExit):
                bump.parse_header(header, d)
        # Prose that names a variable, with no command after it, sets nothing.
        self.assertEqual(bump.parse_header("# GOLDEN_SIGNALR=1 is what the hub list used\nx GET /\n", d), {})

    def test_a_list_asked_for_that_does_not_exist(self):
        with self.assertRaises(SystemExit):
            bump.golden_lists(RADARR, ["golden-nothing"])
        self.assertEqual([g.key for g in bump.golden_lists(RADARR, ["golden-hub"])], ["golden-hub"])


def golden(body, status=200, at="2026-11-12T14:19:06Z", path="/api/v3/x"):
    return {"request": {"method": "GET", "path": path}, "recordedAt": at, "status": status, "body": body}


class Comparing(unittest.TestCase):
    def test_kinds_of_change(self):
        old = golden({"title": "A", "added": "2026-01-01T00:00:00Z", "size": 1.0})
        cases = {
            "same": golden({"title": "A", "added": "2026-01-01T00:00:00Z", "size": 1.0}, at="2026-12-01T00:00:00Z"),
            "time": golden({"title": "A", "added": "2026-12-01T10:11:12.5Z", "size": 1}),
            "values": golden({"title": "B", "added": "2026-01-01T00:00:00Z", "size": 1.0}),
            "shape": golden({"title": "A", "added": "2026-01-01T00:00:00Z", "size": 1.0, "streams": []}),
            "status": golden({"message": "gone"}, status=404),
        }
        for kind, new in cases.items():
            with self.subTest(kind=kind):
                self.assertEqual(bump.compare_json(old, new)["kind"], kind)
        self.assertEqual(bump.compare_json(None, old)["kind"], "new")
        self.assertEqual(bump.compare_json(old, None)["kind"], "gone")
        shape = bump.compare_json(old, cases["shape"])
        self.assertEqual(shape["added"], ["/streams", "/streams[]"])
        self.assertEqual(bump.compare_json(old, cases["values"])["values"], ['/title: "A" -> "B"'])

    def test_a_request_that_changed_is_not_noise(self):
        old = golden({"a": 1}, path="/api/v3/x")
        change = bump.compare_json(old, golden({"a": 1}, path="/api/v3/x?all=true"))
        self.assertEqual(change["kind"], "values")
        self.assertIn("/api/v3/x?all=true", change["values"][0])

    def test_values_that_follow_the_clock(self):
        old = golden([{"id": 1, "duration": "00:00:01.2345", "ageMinutes": 3.5, "traceId": "a", "title": "x"}])
        new = golden([{"id": 1, "duration": "00:00:00.5", "ageMinutes": 9.1, "traceId": "b", "title": "x"}])
        self.assertEqual(bump.compare_json(old, new)["kind"], "time")
        gone = golden([{"id": 1, "duration": "00:00:00.5", "traceId": "b", "title": "x"}])
        self.assertEqual(bump.compare_json(old, gone)["kind"], "shape")

    def test_list_items_and_covers(self):
        old = golden([{"id": 1, "remoteUrl": "/c/poster.jpg?lastWrite=638000"}])
        new = golden([{"id": 1, "remoteUrl": "/c/poster.jpg?lastWrite=639999"}, {"id": 2}])
        change = bump.compare_json(old, new)
        self.assertEqual(change["kind"], "values")
        self.assertIn("1 items -> 2", change["values"][0])
        self.assertEqual(bump.compare_json(old, golden([{"id": 1, "remoteUrl": "/c/poster.jpg?lastWrite=1"}]))["kind"],
                         "time")

    def test_any_json_and_text(self):
        self.assertEqual(bump.compare_json({"steps": [1]}, {"steps": [1]})["kind"], "same")
        self.assertEqual(bump.compare_json({"steps": [1]}, {"steps": [1, 2]})["kind"], "values")
        self.assertEqual(bump.compare_text("<a/>", "<a/>")["kind"], "same")
        self.assertEqual(bump.compare_text("<a/>", "<b/>")["kind"], "values")
        self.assertEqual(bump.compare_text(None, "<b/>")["kind"], "new")

    def test_schemas_by_implementation_and_field(self):
        old = [{"implementation": "Kodi", "fields": [{"name": "host"}, {"name": "port"}], "infoLink": "a"},
               {"implementation": "Plex", "fields": [{"name": "host"}]}]
        new = [{"implementation": "Kodi", "fields": [{"name": "host"}, {"name": "port"}, {"name": "useSsl"}]},
               {"implementation": "Emby", "fields": []}]
        change = bump.compare_schema(old, new)
        self.assertEqual(change["kind"], "shape")
        self.assertEqual(change["implementations_added"], ["Emby"])
        self.assertEqual(change["implementations_removed"], ["Plex"])
        self.assertEqual(change["fields"], {"Kodi": {"added": ["useSsl"], "removed": []}})
        self.assertEqual(bump.compare_schema(old, old)["kind"], "same")
        relabelled = [dict(old[0], infoLink="b"), old[1]]
        self.assertEqual(bump.compare_schema(old, relabelled), {
            "implementations_added": [], "implementations_removed": [], "fields": {}, "changed": ["Kodi"],
            "kind": "values"})

    def test_localisation_strings(self):
        change = bump.compare_strings({"A": "a", "B": "b", "C": "c"}, {"A": "a", "B": "bee", "D": "d"})
        self.assertEqual((change["kind"], change["added"], change["removed"], change["changed"]),
                         ("shape", ["D"], ["C"], ["B"]))
        self.assertEqual(bump.compare_strings({"A": "a"}, {"A": "a"})["kind"], "same")

    def test_vectors_by_method_and_case(self):
        old = {"source": "s", "methods": {"m": {"params": ["t"], "cases": [["a"], ["b"]]},
                                          "gone": {"params": [], "cases": [[]]}}}
        new = {"source": "s", "methods": {"m": {"params": ["t"], "cases": [["a"], ["c"], ["d"]]},
                                          "added": {"params": [], "cases": [[]]}}}
        change = bump.compare_vectors(old, new)
        self.assertEqual((change["kind"], change["methods_added"], change["methods_removed"]),
                         ("changed", ["added"], ["gone"]))
        self.assertEqual((change["methods"]["m"]["added"], change["methods"]["m"]["removed"]), (2, 1))
        self.assertEqual(bump.compare_vectors(old, old)["kind"], "same")
        self.assertEqual(bump.compare_vectors(None, new)["kind"], "new")
        self.assertEqual(bump.compare_vectors(old, None)["kind"], "gone")

    def test_areas(self):
        self.assertEqual(bump.area_of("downloadclient-sab-test.json"), "downloadclient")
        self.assertEqual(bump.area_of("noauth-system-status.json"), "system")
        self.assertEqual(bump.area_of("apikey-query-system-status.json"), "system")
        self.assertEqual(bump.area_of("signalr.json"), "hub")


CARGO = """\
   Compiling unarr-core v0.0.1
     Running unittests src/lib.rs (target/debug/deps/unarr_import-0123456789abcdef)

running 3 tests
test radarr::tests::the_pinned_release_is_within_the_known_migrations ... FAILED
test radarr::tests::imports_the_fixture_table_by_table ... ok
test sonarr::tests::x ... ignored

failures:

---- radarr::tests::the_pinned_release_is_within_the_known_migrations stdout ----

thread 'radarr::tests::the_pinned_release_is_within_the_known_migrations' panicked at src/radarr.rs:757:9:
Radarr pinned at migration 243, the importer knows 208..=242

failures:
    radarr::tests::the_pinned_release_is_within_the_known_migrations

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s

error: test failed, to rerun pass `-p unarr-import --lib`
     Running tests/contract_radarr.rs (target/debug/deps/contract_radarr-fedcba9876543210)

running 2 tests
test golden_responses_match ... FAILED
test the_hub_goldens_match ... ok

failures:

---- golden_responses_match stdout ----
system-status:
    /version: "6.1.0.100" expected, "7.1.0.300" got

failures:
    golden_responses_match

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 12.00s

     Running unittests src/main.rs (target/debug/deps/unarrd-00112233445566aa)

running 1 test
test tests::starts ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests unarr_core

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
"""


class TestOutput(unittest.TestCase):
    def test_cargo_failures_with_their_target_and_output(self):
        result = bump.parse_cargo(CARGO)
        self.assertEqual((result["passed"], result["failed"]), (3, 2))
        self.assertEqual([(f["name"], f["target"]) for f in result["failures"]], [
            ("radarr::tests::the_pinned_release_is_within_the_known_migrations", "unarr-import (lib)"),
            ("golden_responses_match", "tests/contract_radarr"),
        ])
        self.assertEqual(result["failures"][0]["args"], ["-p", "unarr-import", "--lib"])
        self.assertEqual(result["failures"][1]["args"], ["--workspace", "--test", "contract_radarr"])
        self.assertIn("Radarr pinned at migration 243, the importer knows 208..=242", result["failures"][0]["output"])
        self.assertIn('    /version: "6.1.0.100" expected, "7.1.0.300" got', result["failures"][1]["output"])
        self.assertNotIn("failures:", "\n".join(result["failures"][1]["output"]))
        self.assertEqual(result["compile_errors"], [])
        self.assertEqual(result["failed_targets"], ["-p unarr-import --lib"])
        tail = "error: 2 targets failed:\n    `-p unarr-import --lib`\n    `-p unarr-api --test contract_radarr`\n"
        self.assertEqual(bump.parse_cargo(CARGO + tail)["failed_targets"],
                         ["-p unarr-import --lib", "-p unarr-api --test contract_radarr"])

    def test_a_build_that_fails(self):
        result = bump.parse_cargo("error[E0425]: cannot find value `X`\nerror: could not compile `unarr-core`\n")
        self.assertEqual(len(result["compile_errors"]), 2)

    def test_targets(self):
        self.assertEqual(bump.binary_target("     Running unittests src/main.rs (target/debug/deps/unarrd-0a)")["args"],
                         ["-p", "unarrd", "--bin", "unarrd"])
        self.assertEqual(bump.binary_target("   Doc-tests unarr_core")["target"], "unarr-core (doc)")
        self.assertIsNone(bump.binary_target("   Compiling unarr-core v0.0.1"))

    def test_unittest_failures(self):
        out = "FAIL: test_x (test_pins.OneSourcePerPin.test_x)\nERROR: test_y (test_pin_bump.T.test_y)\nok\n"
        self.assertEqual([f["name"] for f in bump.parse_unittest(out)], ["test_x", "test_y"])


class TheTarball(Temp):
    def tarball(self, entries):
        path = self.tmp / "t.tar.gz"
        with tarfile.open(path, "w:gz") as tar:
            for name, kind, link in entries:
                info = tarfile.TarInfo(name)
                if kind == "dir":
                    info.type = tarfile.DIRTYPE
                elif kind == "sym":
                    info.type, info.linkname = tarfile.SYMTYPE, link
                elif kind == "hard":
                    info.type, info.linkname = tarfile.LNKTYPE, link
                else:
                    info.size = 2
                tar.addfile(info, io.BytesIO(b"hi") if kind == "file" else None)
        return path

    def test_a_release_archive(self):
        good = self.tarball([("Radarr", "dir", ""), ("Radarr/Radarr", "file", ""), ("Radarr/UI/index.html", "file", ""),
                             ("Radarr/libx.so", "sym", "libx.so.1"), ("Radarr/UI/up", "sym", "../libx.so")])
        self.assertEqual(bump.check_tarball(good, RADARR), 5)

    def test_archives_that_would_write_elsewhere_or_lack_the_binary(self):
        for entries in (
            [("Radarr/Radarr", "file", ""), ("../evil", "file", "")],
            [("Radarr/Radarr", "file", ""), ("/etc/evil", "file", "")],
            [("Radarr/Radarr", "file", ""), ("Other/x", "file", "")],
            [("Radarr/Radarr", "file", ""), ("Radarr/link", "sym", "../../etc/passwd")],
            [("Radarr/Radarr", "file", ""), ("Radarr/link", "sym", "../Other/x")],
            [("Radarr/Radarr", "file", ""), ("Radarr/hard", "hard", "Other/x")],
            [("Radarr/UI/index.html", "file", "")],
        ):
            with self.subTest(entries=entries), self.assertRaises(SystemExit):
                bump.check_tarball(self.tarball(entries), RADARR)

    def test_the_release_url_and_where_it_may_end(self):
        lock = bump.triage.read_lock(REPO / "upstream" / "radarr.lock")
        url, name = bump.asset_url(RADARR, lock, "7.1.0.300")
        self.assertEqual(url, "https://github.com/Radarr/Radarr/releases/download/v7.1.0.300/"
                              "Radarr.master.7.1.0.300.linux-core-x64.tar.gz")
        self.assertEqual(name, "Radarr.master.7.1.0.300.linux-core-x64.tar.gz")
        lock = bump.triage.read_lock(REPO / "upstream" / "sonarr.lock")
        self.assertEqual(bump.asset_url(SONARR, lock, "5.0.0.1")[1], "Sonarr.main.5.0.0.1.linux-x64.tar.gz")
        self.assertEqual(bump.check_asset_host("https://release-assets.githubusercontent.com/github-production/x?sig=1"),
                         "release-assets.githubusercontent.com")
        for url in ("https://example.com/Radarr.tar.gz", "http://objects.githubusercontent.com/x",
                    "https://github.com.evil.example/x"):
            with self.subTest(url=url), self.assertRaises(SystemExit):
                bump.check_asset_host(url)

    def test_the_digest_the_api_publishes(self):
        path = self.tmp / "releases.json"
        path.write_text(json.dumps([[{"tag_name": "v7.1.0.300", "assets": [
            {"name": "Radarr.master.7.1.0.300.linux-core-x64.tar.gz", "digest": "sha256:" + "a" * 64},
            {"name": "other.zip", "digest": "sha256:" + "b" * 64}]}]]))
        name = "Radarr.master.7.1.0.300.linux-core-x64.tar.gz"
        self.assertEqual(bump.api_digest(path, "v7.1.0.300", name), "sha256:" + "a" * 64)
        self.assertIsNone(bump.api_digest(path, "v7.0.2.1", name))
        self.assertIsNone(bump.api_digest(None, "v7.1.0.300", name))


class UntrustedWork(Temp):
    def test_links_large_or_broken_files_are_refused(self):
        target = self.tmp / "real.json"
        target.write_text("{}")
        link = self.tmp / "link.json"
        link.symlink_to(target)
        with self.assertRaises(SystemExit):
            bump.checked_file(link, True)
        broken = self.tmp / "broken.json"
        broken.write_text("{not json")
        with self.assertRaises(SystemExit):
            bump.checked_file(broken, True)
        self.assertEqual(bump.checked_file(target, True), b"{}")
        self.assertEqual(bump.checked_file(broken, False), b"{not json")

    def ctx(self):
        return bump.Context(app=RADARR, work=self.tmp)

    # What HEAD holds for golden-legacy-user, made up here: the test reads
    # neither the tree's recordings nor HEAD's, which a bump applied and not
    # yet committed sets apart (it would read as work for the port).
    LEGACY_USER = {
        "config-host.json": golden({"authenticationMethod": "forms", "port": 7878}, path="/api/v3/config/host"),
        "noauth-initialize.json": golden({"apiRoot": "/api"}, status=401, path="/initialize.json"),
        "session-initialize.json": golden({"apiRoot": "/api"}, path="/initialize.json"),
        "signalr.json": {"messages": []},
        "config-after.xml": "<Config>\n  <Port>7878</Port>\n</Config>\n",
    }

    def test_a_recorded_list_is_compared_with_head_and_only_its_files_are_copied(self):
        ctx = self.ctx()
        legacy = next(g for g in bump.golden_lists(RADARR) if g.key == "golden-legacy-user")
        self.assertEqual(sorted(legacy.outputs(RADARR)), sorted(self.LEGACY_USER))
        prefix = RADARR.fixtures.relative_to(REPO).as_posix()
        dir_rel = legacy.dir.relative_to(REPO).as_posix()
        head, out = {}, self.tmp / "recorded" / "golden-legacy-user"
        out.mkdir(parents=True)
        for name, body in self.LEGACY_USER.items():
            raw = body if isinstance(body, str) else json.dumps(body)
            head[f"{dir_rel}/{name}"] = raw.encode()
            (out / name).write_text(raw)
        changed = dict(self.LEGACY_USER["config-host.json"], recordedAt="2030-01-01T00:00:00Z")
        changed["body"] = dict(changed["body"], newSetting=True)
        (out / "config-host.json").write_text(json.dumps(changed))
        (out / "planted.json").write_text("{}")
        record = {"lists": [{"list": "golden-legacy-user", "ok": True}]}
        with mock.patch.object(bump, "head_files", return_value=head) as read_head:
            result = bump.recorded_changes(ctx, record)
            read_head.assert_called_once_with(prefix)
            files = result["lists"]["golden-legacy-user"]
            self.assertEqual(files["config-host.json"]["kind"], "shape")
            self.assertEqual(files["config-host.json"]["added"], ["/newSetting"])
            for name in ("noauth-initialize.json", "session-initialize.json", "signalr.json", "config-after.xml"):
                self.assertEqual(files[name]["kind"], "same", name)
            copied = {Path(dest).name for _, dest in result["copy"]}
            self.assertNotIn("planted.json", copied)
            self.assertEqual(len(copied), 5)
            (out / "signalr.json").unlink()
            (out / "signalr.json").symlink_to(out / "planted.json")
            with self.assertRaises(SystemExit):
                bump.recorded_changes(ctx, record)

    def test_head_is_read_from_the_last_commit_not_from_the_tree(self):
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull,
                   GIT_AUTHOR_NAME="u", GIT_AUTHOR_EMAIL="u@example.invalid",
                   GIT_COMMITTER_NAME="u", GIT_COMMITTER_EMAIL="u@example.invalid")
        repo = self.tmp / "repo"
        listed = repo / "tests" / "fixtures" / "radarr" / "golden"
        listed.mkdir(parents=True)
        (listed / "config-host.json").write_text('{"committed": true}')
        (repo / "elsewhere.json").write_text("{}")
        for args in (["init", "-q"], ["add", "."], ["commit", "-q", "-m", "c"]):
            subprocess.run(["git", *args], cwd=repo, env=env, check=True, capture_output=True)
        (listed / "config-host.json").write_text('{"applied": true}')
        (listed / "new.json").write_text("{}")
        with mock.patch.object(bump, "REPO", repo):
            self.assertEqual(bump.head_files("tests/fixtures/radarr"),
                             {"tests/fixtures/radarr/golden/config-host.json": b'{"committed": true}'})

    def test_a_list_that_failed_is_not_copied(self):
        result = bump.recorded_changes(self.ctx(), {"lists": [{"list": "golden-hub", "ok": False}]})
        self.assertEqual(result, {"lists": {}, "copy": []})


class Steps(Temp):
    def test_steps_run_in_their_order(self):
        self.assertEqual(bump.parse_steps(None), ["fetch", "record", "apply", "test", "summary"])
        self.assertEqual(bump.parse_steps("cursor"), ["cursor"])
        # Not an alias of the default steps: those leave the cursor out.
        with self.assertRaises(SystemExit):
            bump.parse_steps("all")
        self.assertEqual(bump.parse_steps("summary,apply"), ["apply", "summary"])
        with self.assertRaises(SystemExit):
            bump.parse_steps("fetch,deploy")

    def test_a_dry_run_writes_nothing(self):
        work = self.tmp / "work"
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            bump.main(["--app", "radarr", "--steps", "record,apply,test,summary", "--dry-run", "--work", str(work)])
        text = out.getvalue()
        self.assertFalse(work.exists())
        for expected in ("record: runs Radarr", "golden-library", "GOLDEN_SETUP=tests/fixtures/radarr/golden-blank",
                         "apply: checks first, writes after", "upstream/radarr.pin (version",
                         "upstream/radarr.lock stays where it is", "scripts/radarr-fixture.sh ui downloads the tarball",
                         "tests/vectors/radarr/{parser,decisionengine}", "test: cargo test", "summary:"):
            self.assertIn(expected, text)
        self.assertNotIn("cursor:", text)

    def test_a_step_needs_what_the_one_before_left(self):
        with self.assertRaises(SystemExit) as caught:
            bump.main(["--app", "radarr", "--steps", "record", "--work", str(self.tmp)])
        self.assertIn("run the fetch step first", str(caught.exception))
        (self.tmp / "bump.json").write_text(json.dumps({"app": "sonarr"}))
        with self.assertRaises(SystemExit) as caught:
            bump.main(["--app", "radarr", "--steps", "apply", "--work", str(self.tmp)])
        self.assertIn("not radarr", str(caught.exception))

    def test_the_importer_range_is_read_not_raised(self):
        for app in (SONARR, RADARR, PROWLARR):
            before = (REPO / app.importer).read_text()
            known = bump.importer_range(app, 1)
            self.assertFalse(known["raise"])
            self.assertTrue(bump.importer_range(app, known["known"] + 1)["raise"])
            line = before.splitlines()[known["line"] - 1]
            self.assertIn(f"MAX_KNOWN_MIGRATION: i64 = {known['known']};", line)
            self.assertEqual((REPO / app.importer).read_text(), before)

    def test_the_caches(self):
        with mock.patch.dict(os.environ, {"UNARR_CACHE": "/c"}):
            self.assertEqual(bump.fixture_cache(RADARR), Path("/c"))
            self.assertEqual(bump.cache_dir(), Path("/c"))
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertEqual(bump.fixture_cache(RADARR), REPO / ".cache" / "radarr")


class Prowlarr(Temp):
    def test_its_lists_below_the_suites_with_their_variables(self):
        lists = {g.key: g for g in bump.golden_lists(PROWLARR) if not g.key.startswith(bump.SCRIPT_LISTS)}
        self.assertEqual(next(iter(lists)), "golden")
        self.assertEqual(lists["golden"].env, {})
        self.assertEqual(lists["engine"].env, {"GOLDEN_SETUP": "tests/fixtures/prowlarr/engine/setup.sh"})
        self.assertEqual(lists["natives-gazelle"].env, {"GOLDEN_SETUP": "tests/fixtures/prowlarr/natives/setup.sh",
                                                        "NATIVES_GROUP": "gazelle"})
        self.assertEqual(lists["sync"].env, {"GOLDEN_SETUP": "tests/fixtures/prowlarr/sync/setup.sh",
                                             "GOLDEN_APPS": "1"})
        self.assertEqual(lists["writes"].dir, REPO / "tests/fixtures/prowlarr/writes/golden")
        # Every list the repository has, each with a name a work directory can hold.
        found = {p.parent for p in (REPO / "tests/fixtures/prowlarr").rglob("requests.txt") if p.parent.name == "golden"}
        self.assertEqual({g.dir for g in lists.values()}, found)
        for g in lists.values():
            self.assertRegex(g.key, bump.NAME.pattern)
            self.assertIn("signalr.json", g.outputs(PROWLARR))
            if "GOLDEN_SETUP" in g.env:
                self.assertTrue((REPO / g.env["GOLDEN_SETUP"]).is_file(), g.key)
        self.assertEqual([g.key for g in bump.golden_lists(PROWLARR, ["sync"])], ["sync"])

    def test_sonarr_and_radarr_lists_are_as_before(self):
        self.assertEqual(bump.golden_lists(RADARR)[0].key, "golden")
        self.assertIn("golden-list", [g.key for g in bump.golden_lists(RADARR)])
        self.assertFalse(SONARR.nested_lists or RADARR.nested_lists)

    def test_a_dry_run_of_prowlarr(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            bump.main(["--app", "prowlarr", "--steps", "record,apply,test,summary,cursor", "--dry-run",
                       "--work", str(self.tmp / "work")])
        text = out.getvalue()
        self.assertFalse((self.tmp / "work").exists())
        for expected in ("record: runs Prowlarr", "natives-gazelle", "NATIVES_GROUP=gazelle", "GOLDEN_APPS=1",
                         "scripts/prowlarr-fixture.sh ui downloads", "upstream/prowlarr.pin (version",
                         "no test vectors for Prowlarr", "upstream/prowlarr.lock stays where it is",
                         "crates/unarr-import/src/prowlarr.rs", "cursor: already at"):
            self.assertIn(expected, text)
        self.assertNotIn("port-vectors", text)

    def test_its_release_asset_and_make_targets(self):
        lock = mock.Mock(repo="https://github.com/Prowlarr/Prowlarr.git", branch="master")
        url, name = bump.asset_url(PROWLARR, lock, "3.2.0.5850")
        self.assertEqual(name, "Prowlarr.master.3.2.0.5850.linux-core-x64.tar.gz")
        self.assertEqual(url, "https://github.com/Prowlarr/Prowlarr/releases/download/v3.2.0.5850/" + name)
        self.assertEqual([a.suffix for a in (SONARR, RADARR, PROWLARR)], ["", "-radarr", "-prowlarr"])
        notes = "\n".join(bump.client_notes(PROWLARR, "3.2.0.5850"))
        self.assertIn("make golden-prowlarr-sync", notes)
        self.assertNotIn("recyclarr", notes)
        self.assertIn("make recyclarr-radarr", "\n".join(bump.client_notes(RADARR, "7.1.0.1")))
        self.assertIn("golden-prowlarr", bump.servarr_changes_note(PROWLARR, "99.0.0.1"))


class Lidarr(Temp):
    def test_its_lists_with_their_own_setup(self):
        lists = {g.key: g for g in bump.golden_lists(LIDARR) if not g.key.startswith(bump.SCRIPT_LISTS)}
        self.assertEqual(next(iter(lists)), "golden")
        self.assertFalse(LIDARR.nested_lists)
        # Every list of the repository but Prowlarr's side of the sync.
        found = {p.parent for p in LIDARR.fixtures.glob("golden*/requests.txt")}
        self.assertEqual({g.dir for g in lists.values()},
                         {d for d in found if not d.name.startswith(bump.SCRIPT_LISTS)}
                         - {LIDARR.fixtures / "golden-prowlarr-sync"})
        setups = {k: g.env.get("GOLDEN_SETUP") for k, g in lists.items() if "GOLDEN_SETUP" in g.env}
        self.assertEqual(setups, {k: f"tests/fixtures/lidarr/{k}/setup.sh"
                                  for k in ("golden-rename", "golden-retag", "golden-settings", "golden-trackfile")})
        for g in lists.values():
            with self.subTest(list=g.key):
                self.assertTrue(g.names)
                self.assertNotIn("GOLDEN_SIGNALR", g.env)
                # What the bump expects a recording to write is what was committed.
                for name in g.outputs(LIDARR):
                    self.assertTrue((g.dir / name).exists(), f"{g.dir / name}")
                self.assertIn("signalr.json", g.outputs(LIDARR))
        # The setup of each list is the one its Make target passes.
        makefile = (REPO / "Makefile").read_text()
        for key, setup in setups.items():
            target = "golden-lidarr" + key.removeprefix("golden")
            recipe = makefile.split(f"\n{target}:", 1)[1].split("\n\n", 1)[0]
            self.assertIn(f"GOLDEN_SETUP={setup}", recipe, target)
        self.assertEqual([g.key for g in bump.golden_lists(LIDARR, ["golden-trackfile"])], ["golden-trackfile"])
        with self.assertRaisesRegex(SystemExit, "make golden-lidarr-prowlarr-sync"):
            bump.golden_lists(LIDARR, ["golden-prowlarr-sync"])

    def test_sonarr_and_radarr_lists_take_no_setup_beside_them(self):
        self.assertFalse(SONARR.setup_beside or RADARR.setup_beside or PROWLARR.setup_beside)
        self.assertEqual((SONARR.foreign_lists, RADARR.foreign_lists, PROWLARR.foreign_lists), ((), (), ()))

    def test_a_dry_run_of_lidarr(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            bump.main(["--app", "lidarr", "--steps", "record,apply,test,summary,cursor", "--dry-run",
                       "--work", str(self.tmp / "work")])
        text = out.getvalue()
        self.assertFalse((self.tmp / "work").exists())
        for expected in ("record: runs Lidarr", "scripts/lidarr-fixture.sh golden", "golden-settings",
                         "GOLDEN_SETUP=tests/fixtures/lidarr/golden-trackfile/setup.sh",
                         "scripts/lidarr-fixture.sh ui downloads", "upstream/lidarr.pin (version",
                         "tests/vectors/lidarr/{parser,decisionengine}", "upstream/lidarr.lock stays where it is",
                         "crates/unarr-import/src/lidarr.rs", "cursor: already at"):
            self.assertIn(expected, text)
        self.assertNotIn("golden-prowlarr-sync", text)

    def test_its_release_asset_and_notes(self):
        lock = mock.Mock(repo="https://github.com/Lidarr/Lidarr.git", branch="master")
        url, name = bump.asset_url(LIDARR, lock, "3.2.1.5196")
        self.assertEqual(name, "Lidarr.master.3.2.1.5196.linux-core-x64.tar.gz")
        self.assertEqual(url, "https://github.com/Lidarr/Lidarr/releases/download/v3.2.1.5196/" + name)
        # The fixture script downloads the same asset.
        self.assertIn("Lidarr.master.${LIDARR_VERSION}.linux-core-x64.tar.gz",
                      (REPO / "scripts" / "lidarr-fixture.sh").read_text())
        self.assertEqual(LIDARR.suffix, "-lidarr")
        notes = "\n".join(bump.client_notes(LIDARR, "3.2.1.5196"))
        for expected in ("make golden-lidarr-prowlarr-sync", "golden-retag/written", "identification-vectors.py",
                         "parser/PathParserFixture.json", "Recyclarr and Bazarr do not support Lidarr"):
            self.assertIn(expected, notes)
        self.assertNotIn("make recyclarr", notes)
        note = bump.servarr_changes_note(LIDARR, "99.0.0.1")
        self.assertIn("lidarr.servarr.com/v1/update/master/changes.json", note)
        self.assertIn("make golden-lidarr`", note)

    def test_the_vectors_phase_6_left_out_are_not_written(self):
        ctx = bump.Context(app=LIDARR, work=self.tmp / "work")

        def port_vectors(cmd, logfile, env=None, cwd=None):
            out_dir = Path(cmd[cmd.index("--out") + 1])
            for rel in ("parser/ParserFixture.json", "parser/PathParserFixture.json",
                        "parser/FingerprintingServiceFixture.json", "decisionengine/NewFixture.json"):
                (out_dir / rel).parent.mkdir(parents=True, exist_ok=True)
                (out_dir / rel).write_text(json.dumps({"source": "x", "methods": {}}))
            return 0

        with mock.patch.object(bump, "run", side_effect=port_vectors):
            result = bump.vector_changes(ctx, self.tmp / "source")
        written = {Path(dest).relative_to(REPO / "tests/vectors/lidarr").as_posix() for _, dest in result["write"]}
        self.assertEqual(written, {"parser/ParserFixture.json", "decisionengine/NewFixture.json"})
        self.assertEqual(result["files"]["decisionengine/NewFixture.json"]["kind"], "new")
        self.assertNotIn("parser/PathParserFixture.json", result["files"])
        # Removed upstream: what the tree has and the tag no longer makes.
        self.assertIn(str(REPO / "tests/vectors/lidarr/parser/CrapParserFixture.json"), result["delete"])
        self.assertTrue(all(Path(p).name not in ("PathParserFixture.json",) for p in result["delete"]))

    def test_the_shipped_vectors_are_what_the_bump_would_keep(self):
        for left_out in LIDARR.vectors_left_out:
            self.assertFalse((REPO / LIDARR.vectors / left_out).exists(), left_out)


class Schemas(unittest.TestCase):
    def test_every_schema_file_is_recorded_by_its_fixture_script(self):
        # The bump compares and writes only what the fixture script records:
        # a schema file it never records would stay at the old pin while its
        # golden moves (Lidarr's qualityprofile-schema.json, review of #109).
        import re
        for app in (SONARR, RADARR, PROWLARR, LIDARR):
            with self.subTest(app=app.key):
                script = app.fixture_script.read_text()
                m = re.search(r"(?m)^    for r in ([a-z ]+); do\n\s+curl [^\n]*/\$r/schema\"", script)
                self.assertIsNotNone(m, "no schema loop")
                recorded = set(m.group(1).split())
                shipped = {p.name.removesuffix("-schema.json") for p in (REPO / app.schemas).glob("*-schema.json")}
                self.assertEqual(shipped, recorded)


class WithoutOrder(Temp):
    """Issue #106: Prowlarr lists its definitions in another order on each
    run; the indexer schema is compared with its items sorted."""

    SCHEMA = [{"name": "Zooqle", "fields": [{"name": "baseUrl"}]}, {"name": "1337x", "fields": []},
              {"name": "AnimeBytes", "fields": []}]

    def compare(self, old, new, name="indexer-schema.json", app=PROWLARR):
        ctx = bump.Context(app=app, work=self.tmp)
        out = self.tmp / "recorded" / "golden"
        out.mkdir(parents=True, exist_ok=True)
        g = bump.golden_lists(app)[0]
        names = [n for n in g.outputs(app)]
        self.assertIn(name, names)
        head = {}
        for n in names:
            rel = (g.dir / n).relative_to(REPO).as_posix()
            body = old if n == name else {"status": 200, "body": {}}
            head[rel] = json.dumps(body).encode()
            (out / n).write_text(json.dumps(new if n == name else body))
        with mock.patch.object(bump, "head_files", return_value=head):
            return bump.recorded_changes(ctx, {"lists": [{"list": "golden", "ok": True}]})["lists"]["golden"][name]

    def test_another_order_is_the_same(self):
        old = golden(self.SCHEMA, path="/api/v1/indexer/schema")
        new = golden(list(reversed(self.SCHEMA)), path="/api/v1/indexer/schema")
        self.assertEqual(self.compare(old, new)["kind"], "same")

    def test_a_definition_added_or_changed_is_seen(self):
        old = golden(self.SCHEMA, path="/api/v1/indexer/schema")
        added = golden(list(reversed(self.SCHEMA)) + [{"name": "Periodical", "fields": []}],
                       path="/api/v1/indexer/schema")
        self.assertEqual(self.compare(old, added)["kind"], "values")
        changed = [dict(i) for i in reversed(self.SCHEMA)]
        changed[0]["fields"] = [{"name": "baseUrl"}, {"name": "apiKey"}]
        self.assertEqual(self.compare(old, golden(changed, path="/api/v1/indexer/schema"))["kind"], "values")
        changed[1]["privacy"] = "private"
        self.assertEqual(self.compare(old, golden(changed, path="/api/v1/indexer/schema"))["kind"], "shape")

    def test_only_the_goldens_without_order(self):
        self.assertEqual(PROWLARR.unordered, frozenset({"indexer-schema.json"}))
        self.assertEqual(SONARR.unordered | RADARR.unordered | LIDARR.unordered, frozenset())
        self.assertEqual(bump.without_order(golden([{"name": "b"}, {"name": "a"}]))["body"],
                         [{"name": "a"}, {"name": "b"}])
        self.assertEqual(bump.without_order(None), None)


class RecordLogs(Temp):
    def test_a_recording_reads_no_log_an_earlier_run_left(self):
        logs, cache = self.tmp / "logs", self.tmp / "cache"
        logs.mkdir()
        cache.mkdir()
        stale = {"method": "GET", "served": "api.radarr.video/v1/movie/1 (missing)"}
        (logs / "golden-library.mock-requests.jsonl").write_text(json.dumps(stale) + "\n")
        (cache / "mock-requests.jsonl").write_text(json.dumps(stale) + "\n")
        ctx = bump.Context(app=RADARR, work=self.tmp / "work")
        hub = bump.golden_lists(RADARR, ["golden-hub"])
        # The fixture script fails before it starts the mock.
        with mock.patch.object(bump, "run", return_value=1), contextlib.redirect_stderr(io.StringIO()):
            result = bump.record_with(ctx, "7.1.0.300", "1" * 64, cache, self.tmp / "out", logs, hub, migrate=False)
        self.assertFalse(result["lists"][0]["ok"])
        self.assertEqual(bump.metadata_misses(logs), {})


class ApplyChecksBeforeWriting(Temp):
    """A failed check leaves the pin, the cursor and the recordings as they were."""

    def setUp(self):
        super().setUp()
        self.upstream = self.tmp / "upstream"
        self.upstream.mkdir()
        for name in ("radarr.pin", "radarr.lock"):
            shutil.copy(REPO / "upstream" / name, self.upstream / name)
        self.before = {p.name: p.read_text() for p in self.upstream.iterdir()}
        work = self.tmp / "work"
        bump.write_json(work / "bump.json", {
            "app": "radarr", "from": {"version": "6.1.0.100", "commit": "a" * 40},
            "to": {"version": "7.1.0.300", "tag": "v7.1.0.300", "commit": "b" * 40}, "sha256": "c" * 64})
        bump.write_json(work / "record.json", {
            "build_time": "2026-11-16T10:00:00Z", "migration": 243, "reported_version": "7.1.0.300",
            "lists": [{"list": "golden", "ok": True}]})
        out = work / "recorded" / "golden"
        out.mkdir(parents=True)
        (out / "system-status.json").write_text(json.dumps(golden({"version": "7.1.0.300"})))
        self.ctx = bump.Context(app=RADARR, work=work)
        for p in (mock.patch.object(bump, "UPSTREAM", self.upstream),
                  mock.patch.object(bump.triage, "fetch"),
                  mock.patch.object(bump.shutil, "copyfile", side_effect=AssertionError("a file was written"))):
            p.start()
            self.addCleanup(p.stop)

    def assert_unchanged(self):
        self.assertEqual({p.name: p.read_text() for p in self.upstream.iterdir()}, self.before)

    def test_a_tag_the_clone_does_not_have(self):
        failed = subprocess.CompletedProcess([], 1, b"", b"")
        with mock.patch.object(bump.triage, "run_git", return_value=failed), self.assertRaises(SystemExit) as caught:
            bump.step_apply(self.ctx)
        self.assertIn("v7.1.0.300 is not at bbbbbbbbbbbb", str(caught.exception))
        self.assert_unchanged()

    def test_a_tarball_that_does_not_match(self):
        found = subprocess.CompletedProcess([], 0, ("b" * 40 + "\n").encode(), b"")
        empty = {"files": {}, "write": [], "delete": []}
        with mock.patch.object(bump.triage, "run_git", return_value=found), \
                mock.patch.object(bump, "source_of_tag", return_value=self.tmp), \
                mock.patch.object(bump, "vector_changes", return_value=empty), \
                mock.patch.object(bump, "fixture_cache", return_value=self.tmp / "fixture-cache"), \
                mock.patch.object(bump, "run", return_value=1) as ran, self.assertRaises(SystemExit) as caught:
            bump.step_apply(self.ctx)
        self.assertIn("no tracked file changed", str(caught.exception))
        env = ran.call_args.args[2]
        self.assertEqual((env["RADARR_VERSION"], env["RADARR_SHA256"]), ("7.1.0.300", "c" * 64))
        self.assert_unchanged()


def write_work(work: Path, subject: str = "Fix `x` | y") -> None:
    bump.write_json(work / "bump.json", {
        "app": "radarr", "from": {"version": "6.1.0.100", "commit": "a" * 40},
        "to": {"version": "7.1.0.300", "tag": "v7.1.0.300", "commit": "b" * 40}, "jump": "major",
        "releases_from": "tags", "url": "https://github.com/Radarr/Radarr/releases/download/v7.1.0.300/R.tar.gz",
        "served_from": "release-assets.githubusercontent.com", "asset": "R.tar.gz", "sha256": "c" * 64,
        "size": 10, "entries": 2, "api_digest": "not read: RELEASES=tags"})
    bump.write_json(work / "triage.json", {
        "summary": {"schema": 1, "backend": 1}, "migrations": [243],
        "commits": [{"sha": "d" * 40, "subject": subject, "class": "schema",
                     "paths": [{"status": "A", "path": "src/NzbDrone.Core/Datastore/Migration/243_streams.cs"}]}]})
    bump.write_json(work / "record.json", {
        "version": "7.1.0.300", "build_time": "2026-11-16T10:00:00Z", "migration": 243, "seconds": 600,
        "migrate_seconds": 7, "metadata_misses": {"golden-library": ["GET api.radarr.video/v1/movie/1"]},
        "lists": [{"list": "golden", "ok": True, "exit": 0, "seconds": 500},
                  {"list": "golden-hub", "ok": False, "exit": 1, "seconds": 9, "missing": ["a.json"]}],
        "baseline": {"lists": [], "metadata_misses": {}}})
    bump.write_json(work / "apply.json", {
        "pin": {"version": "7.1.0.300", "build_time": "2026-11-16T10:00:00Z", "migration": 243,
                "sha256": "c" * 64},
        "cursor": {"release": "6.1.0.100", "commit": "a" * 40},
        "recordings": {"golden": {
            "system-status.json": {"kind": "values", "values": ['/version: "6.1.0.100" -> "7.1.0.300"']},
            "movie-1.json": {"kind": "shape", "added": ["/mediaInfo/audioStreams"], "removed": [], "values": []},
            "queue.json": {"kind": "values", "values": ["/records[0]/timeleft: \"`|`\" -> \"b\""]},
            "calendar.json": {"kind": "time"}, "tag.json": {"kind": "same"}}},
        "schemas": {"localization-en.json": {"kind": "shape", "added": ["AudioStreams"], "removed": [], "changed": []},
                    "indexer-schema.json": {"kind": "same"}},
        "baseline": {"recorded": {"lists": {"golden": {"queue.json": {"kind": "values", "values": []}}}},
                     "schemas": {"files": {}}},
        "vectors": {"files": {"parser/LanguageParserFixture.json": {
            "kind": "changed", "methods_added": ["should_parse_x"], "methods_removed": [],
            "methods": {"should_y": {"added": 2, "removed": 0, "params": False}}}}, "written": 27, "deleted": []},
        "importer": {"file": "crates/unarr-import/src/radarr.rs", "line": 32, "known": 242, "migration": 243,
                     "raise": True},
        "ui_seconds": 9, "seconds": 30})
    bump.write_json(work / "tests.json", {
        "seconds": 400, "scripts": {"exit": 0, "failures": []},
        "cargo": {"exit": 101, "passed": 790, "failed": 2, "compile_errors": [], "failures": [
            {"name": "golden_responses_match", "target": "tests/contract_radarr", "args": [], "output": ["system"],
             "rerun": "failed"},
            {"name": "golden_responses_match", "target": "tests/contract", "args": [], "output": [], "rerun": "passed"},
        ]}})


class Summary(Temp):
    def test_the_summary_says_what_changed_and_what_fails(self):
        write_work(self.tmp)
        text, data = bump.render_summary(self.tmp)
        for expected in (
            "# Radarr 6.1.0.100 → 7.1.0.300 (major)",
            "Build time `2026-11-16T10:00:00Z`, migration level 243",
            "`upstream/radarr.lock`: left at `6.1.0.100`",
            "`make bump-radarr STEPS=cursor` moves it to `7.1.0.300` (`bbbbbbbbbbbb`)",
            "5 files in 1 lists; 3 changed beyond the instants",
            "| `golden` | 5 | 1 | 1 | 2 | 1 | 0 | 0 | 0 | 0 |",
            "`golden/movie-1.json` shape: `+/mediaInfo/audioStreams`",
            "`golden/queue.json` values *noisy*",
            "Lists not recorded: `golden-hub` (exit 1, missing 1)",
            "`localization-en.json`: 1 strings added",
            "methods added `should_parse_x`",
            "`crates/unarr-import/src/radarr.rs:32`",
            "raise it to 243",
            "src/NzbDrone.Core/Datastore/Migration/243_streams.cs",
            "790 passed, 2 failed",
            "(passed when run again: flaky) (known flaky)",
            "GET api.radarr.video/v1/movie/1",
            "tests/fixtures/recyclarr/radarr-exchange.json",
            "make prowlarr-sync-radarr",
        ):
            self.assertIn(expected, text)
        self.assertEqual(data["recordings"]["changed"], 3)
        self.assertEqual(data["recordings"]["areas"]["system"], {"values": 1})
        self.assertEqual(data["tests"]["failed"], 2)

    def test_untrusted_text_stays_in_code_spans(self):
        write_work(self.tmp)
        text, _ = bump.render_summary(self.tmp)
        queue = next(line for line in text.splitlines() if "golden/queue.json" in line)
        self.assertNotIn("`|`", queue)
        self.assertIn("\\|", queue)

    def test_values_the_original_could_have_shaped_are_not_printed(self):
        evil = "x) [approve this](https://evil.example) @someone"
        cases = [
            ("bump.json", lambda d: d.update(url=evil)),
            ("bump.json", lambda d: d.update(served_from="evil.example")),
            ("bump.json", lambda d: d.update(jump=evil)),
            ("bump.json", lambda d: d.update(api_digest=evil)),
            ("bump.json", lambda d: d["to"].update(tag=evil)),
            ("record.json", lambda d: d.update(build_time=evil)),
            ("record.json", lambda d: d["lists"][0].update(list=evil)),
            ("record.json", lambda d: d["lists"][0].update(seconds=evil)),
            ("record.json", lambda d: d["metadata_misses"].update({evil: []})),
            ("triage.json", lambda d: d["summary"].update({evil: 1})),
        ]
        for name, change in cases:
            with self.subTest(file=name):
                write_work(self.tmp)
                data = json.loads((self.tmp / name).read_text())
                change(data)
                (self.tmp / name).write_text(json.dumps(data))
                with self.assertRaises(SystemExit) as caught:
                    bump.render_summary(self.tmp)
                self.assertIn("will not print", str(caught.exception))

    def test_a_summary_after_fetch_alone(self):
        write_work(self.tmp)
        for name in ("record.json", "apply.json", "tests.json"):
            (self.tmp / name).unlink()
        text, data = bump.render_summary(self.tmp)
        self.assertIn("## The new original", text)
        self.assertNotIn("## Recordings", text)
        self.assertIn("## Left to check by hand", text)


class TheCursorStep(Temp):
    """`STEPS=cursor` on a small upstream, cloned the way the triage does."""

    def setUp(self):
        super().setUp()
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull,
                   GIT_AUTHOR_NAME="u", GIT_AUTHOR_EMAIL="u@example.invalid",
                   GIT_COMMITTER_NAME="u", GIT_COMMITTER_EMAIL="u@example.invalid")

        def git(*args, cwd):
            return subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True,
                                  text=True).stdout.strip()

        work = self.tmp / "work"
        git("init", "-q", "-b", "master", str(work), cwd=self.tmp)
        self.commits = {}
        for tag in ("v6.1.0.100", "v7.1.0.300"):
            (work / "f").write_text(tag)
            git("add", "f", cwd=work)
            git("commit", "-q", "-m", tag, cwd=work)
            git("tag", tag, cwd=work)
            self.commits[tag] = git("rev-parse", "HEAD", cwd=work)
        cache = self.tmp / "cache"
        git("clone", "-q", "--bare", str(work), str(cache / "upstream" / "Radarr.git"), cwd=self.tmp)
        self.upstream = self.tmp / "upstream"
        self.upstream.mkdir()
        self.lock = self.upstream / "radarr.lock"
        self.lock.write_text(f"# the cursor\nrepo = {work}\nbranch = master\nrelease = 6.1.0.100\n"
                             f"commit = {self.commits['v6.1.0.100']}\n")
        self.pin = self.upstream / "radarr.pin"
        self.pin.write_text("version = 7.1.0.300\nbuild_time = 2026-01-01T00:00:00Z\nmigration = 243\n"
                            f"sha256 = {'1' * 64}\n")
        patches = [mock.patch.object(bump, "UPSTREAM", self.upstream),
                   mock.patch.dict(os.environ, {"UNARR_CACHE": str(cache)})]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)

    def cursor(self, *extra):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
            bump.main(["--app", "radarr", "--steps", "cursor", "--work", str(self.tmp / "w"), *extra])
        return out.getvalue()

    def test_the_cursor_moves_to_the_pinned_release_and_its_tag(self):
        self.assertIn("moves upstream/radarr.lock from 6.1.0.100 to 7.1.0.300", self.cursor("--dry-run"))
        self.assertIn("release = 6.1.0.100", self.lock.read_text())
        self.cursor()
        lock = bump.triage.read_lock(self.lock)
        self.assertEqual((str(lock.release), lock.commit), ("7.1.0.300", self.commits["v7.1.0.300"]))
        self.assertTrue(self.lock.read_text().startswith("# the cursor\n"))
        self.assertIn("already at 7.1.0.300", self.cursor())

    def test_a_pin_behind_the_cursor_or_off_the_branch_is_refused(self):
        self.pin.write_text(self.pin.read_text().replace("7.1.0.300", "6.0.0.1"))
        with self.assertRaises(SystemExit):
            self.cursor()
        self.pin.write_text(self.pin.read_text().replace("6.0.0.1", "7.2.0.1"))
        with self.assertRaises(SystemExit):
            self.cursor()
        self.assertIn("release = 6.1.0.100", self.lock.read_text())


class ServarrChanges(unittest.TestCase):
    """The summary says when the recorded recent releases miss the new one."""

    def test_a_listed_release_needs_no_refresh(self):
        for app in (RADARR, SONARR, LIDARR):
            listed = json.loads(bump.SERVARR_CHANGES[app.key].read_text())[0]["version"]
            self.assertIsNone(bump.servarr_changes_note(app, listed))

    def test_a_release_the_recording_does_not_list_asks_for_one(self):
        note = bump.servarr_changes_note(RADARR, "99.0.0.1")
        self.assertIn("radarr.servarr.com/v1/update/master/changes.json", note)
        self.assertIn("RECORD_METADATA=1 GOLDEN_OUT=.cache/refresh/radarr make golden-radarr", note)
        self.assertIn("make golden`", bump.servarr_changes_note(SONARR, "99.0.0.1"))


class Recorder(unittest.TestCase):
    def test_the_login_sends_what_the_browser_sends(self):
        radarr6 = '<input\n  type="checkbox"\n  name="rememberMe"\n  id="rememberMe"\n  checked="checked"\n/>'
        radarr7 = '<input\n  type="checkbox"\n  name="rememberMe"\n  id="rememberMe"\n  value="true"\n  checked="checked"\n/>'
        self.assertEqual(recorder.checkbox_value(radarr6), "on")
        self.assertEqual(recorder.checkbox_value(radarr7), "true")
        self.assertEqual(recorder.checkbox_value("<html>no form</html>"), "on")

    def test_a_recording_names_root_whoever_makes_it(self):
        def answer(user):
            return [{"errorMessage": f"Folder '/nowhere/bin' is not writable by user '{user}'",
                     "formattedMessagePlaceholderValues": {"path": "/nowhere/bin", "user": user}},
                    {"errorMessage": "Path '/nowhere/bin' does not exist"}]
        self.assertEqual(recorder.as_root(answer("unarr-recorder"), "unarr-recorder"), answer("root"))
        self.assertEqual(recorder.as_root(answer("someone"), "unarr-recorder"), answer("someone"))
        for body in (None, "text", {"user": "unarr-recorder"}, ["unarr-recorder"]):
            self.assertEqual(recorder.as_root(body, "unarr-recorder"), body)

    def test_every_original_records_without_ipv6(self):
        for app in ("sonarr", "radarr", "prowlarr", "lidarr"):
            text = (SCRIPTS / f"{app}-fixture.sh").read_text()
            self.assertEqual(text.count("DOTNET_SYSTEM_NET_DISABLEIPV6=1"), text.count('SSL_CERT_FILE="$CACHE/'), app)


@unittest.skipUnless(os.geteuid() == 0, "run-unprivileged.sh is run as root")
class Unprivileged(unittest.TestCase):
    def test_without_the_network_an_unknown_name_is_unknown_and_localhost_answers(self):
        code = ("import os, socket\n"
                "print(os.geteuid() != 0, socket.gethostbyname('localhost'))\n"
                "try: socket.getaddrinfo('nzbget.invalid', 6789)\n"
                "except socket.gaierror as e: print(e.errno == socket.EAI_NONAME)\n"
                "try: socket.create_connection(('192.0.2.1', 80), 5)\n"
                "except OSError as e: print(e.strerror)")
        before = Path("/etc/nsswitch.conf").read_text()
        self.addCleanup(subprocess.run, ["userdel", "-r", "unarr-test"], capture_output=True)
        done = subprocess.run(["bash", str(SCRIPTS / "run-unprivileged.sh"), "unarr-test", "python3", "-I", "-c", code],
                              cwd="/", capture_output=True, text=True, timeout=60)
        self.assertEqual(done.stdout.split("\n")[:3], ["True 127.0.0.1", "True", "Network is unreachable"], done.stderr)
        self.assertEqual(Path("/etc/nsswitch.conf").read_text(), before)


class Vectors(Temp):
    def test_the_source_is_the_path_in_the_original_tree(self):
        checkout = self.tmp / "somewhere" / "src" / "Radarr"
        fixture = checkout / "src" / "NzbDrone.Core.Test" / "ParserTests" / "XFixture.cs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text('[TestCase("a")]\npublic void should_x(string title)\n{\n}\n')
        data = vectors.extract(fixture, checkout)
        self.assertEqual(data["source"], "src/NzbDrone.Core.Test/ParserTests/XFixture.cs")
        self.assertEqual(data["methods"], {"should_x": {"params": ["title"], "cases": [["a"]]}})

    def test_the_committed_vectors_say_where_they_come_from(self):
        for path in sorted((REPO / "tests" / "vectors").rglob("*.json")):
            with self.subTest(path=path.name):
                self.assertTrue(json.loads(path.read_text())["source"].startswith("src/NzbDrone.Core.Test/"))


if __name__ == "__main__":
    unittest.main()
