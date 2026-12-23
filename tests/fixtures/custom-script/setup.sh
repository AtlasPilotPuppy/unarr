#!/usr/bin/env bash
# The scripts the recordings of `golden-script` name, put in `scripts/` of
# the data directory: the fixture scripts run this on their copy
# (GOLDEN_SETUP, with GOLDEN_REQUESTS the list), and the replay (crates/unarr-api/tests/custom_script_goldens.rs)
# on its own. Usage: setup.sh <data dir> [<database file name>].
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
scripts="$1/scripts"
mkdir -p "$scripts/runs" "$scripts/folder"
# `install`, not a write from the caller: a program still open for writing
# cannot be started.
install -m 755 "$here/record.py" "$scripts/record.py"
script() { printf '%s\n' "$3" >"$scripts/$1.part"; install -m "$2" "$scripts/$1.part" "$scripts/$1"; rm "$scripts/$1.part"; }
script not-executable.sh 644 $'#!/bin/sh\nexit 0'
script no-interpreter.sh 755 $'#!/no/such/interpreter\nexit 0'
script no-shebang.sh 755 'exit 0'
script fails.sh 755 $'#!/bin/sh\necho said; echo complained >&2\nexit 3'
# What a list needs changed in the original's database, next to it.
sql="$(dirname "$GOLDEN_REQUESTS")/setup.sql"
if [ -n "${2:-}" ] && [ -f "$sql" ]; then
    python3 -I -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.executescript(open(sys.argv[2], encoding='utf-8').read()); c.commit(); c.close()" "$1/$2" "$sql"
fi
