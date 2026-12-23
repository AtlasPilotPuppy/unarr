"""Tests of what scripts/record-golden.py keeps of a custom script's runs
(its `script` lines): the runs in order, and nothing that changes from one
recording to the next. No network, no original.
Run with `make test-scripts` (part of `make check`)."""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
spec = importlib.util.spec_from_file_location("record_golden_script", REPO / "scripts" / "record-golden.py")
recorder = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = recorder
spec.loader.exec_module(recorder)

START = datetime(2026, 12, 23, 9, 0, 0, tzinfo=timezone.utc)
END = START + timedelta(minutes=5)


class ScriptRuns(unittest.TestCase):
    def test_only_the_moment_of_the_recording_and_a_made_up_id_are_replaced(self):
        for value, kept in {
            "12/23/2026 09:04:59": "<now MM/dd/yyyy HH:mm:ss>",
            "2026-12-23T09:00:00Z": "<now yyyy-MM-ddTHH:mm:ssZ>",
            "01/10/2025 02:00:00,12/23/2026 09:01:00": "01/10/2025 02:00:00,<now MM/dd/yyyy HH:mm:ss>",
            "12/23/2026 09:05:01": "12/23/2026 09:05:01",
            "0001-01-01T00:00:00Z": "0001-01-01T00:00:00Z",
            "99/99/2026 09:00:00": "99/99/2026 09:00:00",
            "90af784e91714f5f8c02c73c8f2ad6ed": "<new id>",
            "BF427C385D8B89824CACC3FE082DC783FF2A18B9": "BF427C385D8B89824CACC3FE082DC783FF2A18B9",
        }.items():
            self.assertEqual(recorder.without_moment(value, START, END), kept)

    def test_the_script_keeps_the_applications_variables_alone(self):
        with tempfile.TemporaryDirectory() as tmp:
            script = Path(tmp) / "record.py"
            script.write_bytes((REPO / "tests/fixtures/custom-script/record.py").read_bytes())
            for event in ("Grab", "Download"):
                env = {"PATH": os.environ["PATH"], "GH_TOKEN": "x", "SONARR": "x",
                       "sonarr_eventtype": event, "Sonarr_Empty": ""}
                subprocess.run([sys.executable, "-I", str(script)], env=env, check=True)
            runs = Path(tmp) / "runs"
            seen = recorder.script_runs(runs, START)
            self.assertEqual(seen, [{"sonarr_eventtype": "Grab", "Sonarr_Empty": ""},
                                    {"sonarr_eventtype": "Download", "Sonarr_Empty": ""}], json.dumps(seen))
            self.assertEqual(recorder.script_runs(runs, START), [], "read once")


if __name__ == "__main__":
    unittest.main()
