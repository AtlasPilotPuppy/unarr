#!/usr/bin/python3 -I
"""The *Custom Script* the originals and Unarr are both given (issue #205).

Writes the environment it was started with to `runs/`, next to itself, one
JSON file a run: only the variables that carry the application's name, as
they arrived. `scripts/record-golden.py` (a `script` line) reads them.
"""

import json
import os
import sys
import time

APPS = (b"sonarr_", b"radarr_", b"prowlarr_", b"lidarr_")

runs = os.path.join(os.path.dirname(os.path.abspath(sys.argv[0])), "runs")
os.makedirs(runs, exist_ok=True)
seen = {
    name.decode(errors="replace"): value.decode(errors="replace")
    for name, value in os.environb.items()
    if name.lower().startswith(APPS)
}
path = os.path.join(runs, f"{time.time_ns()}-{os.getpid()}")
with open(path + ".part", "w", encoding="utf-8") as f:
    json.dump(seen, f)
os.rename(path + ".part", path + ".json")
