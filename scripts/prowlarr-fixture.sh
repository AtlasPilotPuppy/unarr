#!/usr/bin/env bash
# Run the real Prowlarr on the phase 5a fixture: record golden responses, fetch the UI.
#
#   scripts/prowlarr-fixture.sh golden       # tests/fixtures/prowlarr/golden/*.json
#   scripts/prowlarr-fixture.sh shell        # start Prowlarr on a copy of the fixture, keep it up
#   scripts/prowlarr-fixture.sh ui           # copy the official web UI into crates/unarr-api/ui/prowlarr
#   scripts/prowlarr-fixture.sh definitions  # the pinned definitions into crates/unarr-core/definitions/prowlarr
#   scripts/prowlarr-fixture.sh fetch-definitions  # only fetched into the cache, for `golden` with no network
#
# The twin of scripts/radarr-fixture.sh, kept apart from it on purpose: each
# script records the goldens of one application, and a change to one cannot
# disturb the recordings of the other. The official linux-core-x64 release
# is self-contained (.NET runtime included), so no Docker daemon is needed.
# The tarball is downloaded once, pinned by SHA-256, into .cache/prowlarr/.
# The fixture itself is an anonymised real database, see
# tests/fixtures/prowlarr/README.md; until it is there, `shell` starts the
# original on an empty data folder.
#
# The definitions: a backup holds none, and the original fetches them from
# indexers.prowlarr.com, which a recording never reaches. They come from
# the copy of github.com/Prowlarr/Indexers pinned in
# upstream/prowlarr-definitions.pin, put in the original's Definitions
# folder: with the server refused, the original reads that folder
# (IndexerDefinitionUpdateService.All, its fallback to the disk).
#
# Requirements: bash, curl, git, tar, python3, openssl; libicu for `golden`.
# Both `golden` and `shell` start scripts/mock-servarr.py. While `golden`
# records, Prowlarr runs with the mock as its proxy from its first request:
# the mock answers for the Servarr services (update check, notifications,
# clock) from tests/fixtures/metadata and refuses any other host at once,
# the definitions server and the indexers included, so a recording waits on
# nothing outside the machine (the hosts refused are printed at the end).
# `shell` does the same by default: Prowlarr's indexers are real hosts, and
# a request let out would reach a real tracker or indexer with the
# fixture's keys. SHELL_DIRECT=1 leaves it its direct way out, with a
# warning, for comparing on real data deliberately. (SHELL_VIA_MOCK=1, the
# other fixture scripts' switch, is accepted and changes nothing here.)
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
# The release is pinned in upstream/prowlarr.pin, the one place its version
# is written (issue #9); PROWLARR_VERSION and PROWLARR_SHA256 still override it,
# and PROWLARR_DEFINITIONS_COMMIT the definitions' commit (the definitions'
# bump, scripts/definitions-bump.py, records with the copy it moves to).
PIN="$REPO/upstream/prowlarr.pin"
DEFS_PIN="$REPO/upstream/prowlarr-definitions.pin"
[ -r "$PIN" ] || { echo "[fixture] cannot read $PIN, where the release is pinned" >&2; exit 1; }
[ -r "$DEFS_PIN" ] || { echo "[fixture] cannot read $DEFS_PIN, where the definitions are pinned" >&2; exit 1; }
pinned() {
    sed -n "/^$1[[:space:]]*=/{s/^[^=]*=[[:space:]]*//;s/[[:space:]]*$//;p;q;}" "${2:-$PIN}"
}
PROWLARR_VERSION="${PROWLARR_VERSION:-$(pinned version)}"
PROWLARR_SHA256="${PROWLARR_SHA256:-$(pinned sha256)}"
DEFS_COMMIT="${PROWLARR_DEFINITIONS_COMMIT:-$(pinned commit "$DEFS_PIN")}"
[ -n "$PROWLARR_VERSION" ] && [ -n "$PROWLARR_SHA256" ] || { echo "[fixture] no version or sha256 in $PIN" >&2; exit 1; }
[[ "$DEFS_COMMIT" =~ ^[0-9a-f]{40}$ ]] || { echo "[fixture] the definitions' commit is not a full SHA: '$DEFS_COMMIT'" >&2; exit 1; }
PROWLARR_URL="https://github.com/Prowlarr/Prowlarr/releases/download/v${PROWLARR_VERSION}/Prowlarr.master.${PROWLARR_VERSION}.linux-core-x64.tar.gz"
DEFS_REPO_URL="${PROWLARR_DEFINITIONS_REPO:-https://github.com/Prowlarr/Indexers.git}"
PROWLARR_PORT="${PROWLARR_PORT:-9696}"

CACHE="${UNARR_CACHE:-$REPO/.cache/prowlarr}"
FIXTURE_DIR="$REPO/tests/fixtures/prowlarr"
GOLDEN_DIR="$FIXTURE_DIR/golden"
DEFS_DEST="$REPO/crates/unarr-core/definitions/prowlarr"
API_KEY="0123456789abcdef0123456789abcdef"

# .NET needs ICU for culture-aware comparisons and language names, which is
# what the Docker images ship. Without it, fall back to invariant
# globalization and warn; `golden` refuses instead. The library list is
# read whole before it is searched (see scripts/radarr-fixture.sh).
HAVE_ICU=1
if [ "$(uname -s)" = Linux ]; then
    libraries="$(ldconfig -p 2>/dev/null || true)"
    case "$libraries" in
        *libicuuc*) ;;
        *) HAVE_ICU=0 ;;
    esac
fi
if [ "$HAVE_ICU" = 0 ]; then
    echo "[fixture] libicu not found: running Prowlarr with invariant globalization" >&2
    export DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1
fi

log() { printf '\e[1;34m[fixture]\e[0m %s\n' "$*" >&2; }
die() { printf '\e[1;31m[fixture]\e[0m %s\n' "$*" >&2; exit 1; }

download() {
    local tarball="$CACHE/Prowlarr.master.${PROWLARR_VERSION}.linux-core-x64.tar.gz"
    mkdir -p "$CACHE"
    # UNARR_NO_ORIGINAL: the web UI alone is extracted, never the binary.
    if [ -n "${UNARR_NO_ORIGINAL:-}" ]; then
        fetch_tarball "$tarball"
        rm -rf "$CACHE/Prowlarr"
        log "extracting the web UI only (UNARR_NO_ORIGINAL)"
        tar -xzf "$tarball" -C "$CACHE" Prowlarr/UI
        return
    fi
    if [ ! -x "$CACHE/Prowlarr/Prowlarr" ]; then
        fetch_tarball "$tarball"
        log "extracting"
        tar -xzf "$tarball" -C "$CACHE"
    fi
}

fetch_tarball() {
    if [ ! -f "$1" ]; then
        log "downloading Prowlarr $PROWLARR_VERSION"
        curl -fsSL -o "$1" "$PROWLARR_URL"
    fi
    echo "$PROWLARR_SHA256  $1" | sha256sum -c - >/dev/null || die "checksum mismatch for $1"
}

# The pinned commit of Prowlarr/Indexers, fetched once into the cache; git
# checks the content by the commit's hash. Only `definitions/` is checked out.
fetch_definitions() {
    local src="$CACHE/Indexers"
    if [ ! -d "$src/.git" ]; then
        log "fetching Prowlarr/Indexers at ${DEFS_COMMIT:0:12}"
        rm -rf "$src"
        git init -q "$src"
        git -C "$src" remote add origin "$DEFS_REPO_URL"
    fi
    if [ "$(git -C "$src" rev-parse -q --verify HEAD 2>/dev/null || true)" != "$DEFS_COMMIT" ]; then
        git -C "$src" fetch -q --depth 1 origin "$DEFS_COMMIT" || die "cannot fetch $DEFS_COMMIT from $DEFS_REPO_URL"
        git -C "$src" -c advice.detachedHead=false checkout -q --force "$DEFS_COMMIT"
    fi
    [ "$(git -C "$src" rev-parse HEAD)" = "$DEFS_COMMIT" ] || die "the definitions checkout is not at $DEFS_COMMIT"
    # A ref, so that .git/refs is not empty: an artifact upload drops empty
    # folders, and a .git without refs/ is not a repository any more (the
    # bumps' record jobs get this checkout that way, with no network).
    git -C "$src" update-ref refs/heads/pinned "$DEFS_COMMIT"
}

# The definitions as the server gives the original schema 12: v11, with
# v12 laid over it; one flat folder of `<file>.yml`.
copy_definitions() {
    local dest="$1" src="$CACHE/Indexers/definitions" v
    mkdir -p "$dest"
    find "$dest" -mindepth 1 -maxdepth 1 -name '*.yml' -delete
    for v in v11 v12; do
        [ -d "$src/$v" ] || die "no definitions/$v at $DEFS_COMMIT"
        find "$src/$v" -maxdepth 1 -name '*.yml' -exec cp {} "$dest/" \;
    done
}

cmd_definitions() {
    fetch_definitions
    copy_definitions "$DEFS_DEST"
    echo "$DEFS_COMMIT" >"$DEFS_DEST/COMMIT"
    log "$(find "$DEFS_DEST" -name '*.yml' | wc -l | tr -d ' ') definitions at ${DEFS_COMMIT:0:12} copied to $DEFS_DEST"
}

MOCK_PORT="${MOCK_PORT:-18989}"
MOCK_PID=""

# The mock the original is pointed at: the Servarr services and the
# fixture's Newznab and Torznab indexers.
# The names the mock's certificate covers: the Servarr services and the
# fixture's Newznab and Torznab indexers (INDEXER_HOSTS of the mock).
mock_names() {
    python3 -I -c 'import ast,sys
tree = ast.parse(open(sys.argv[1], encoding="utf-8").read())
hosts = ["prowlarr.servarr.com"]
for node in tree.body:
    if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", "") == "INDEXER_HOSTS":
        hosts += [k.value for k in node.value.keys]
import json, os
base = os.path.join(os.path.dirname(sys.argv[1]), "..", "tests", "fixtures", "prowlarr", "trackers")
routes = os.path.join(base, "routes.json")
if os.path.isfile(routes):
    table = json.load(open(routes, encoding="utf-8"))
    every = list(table["routes"])
    for name in table.get("include", []):
        every += json.load(open(os.path.join(base, name), encoding="utf-8")).get("routes", [])
    hosts += sorted({r["host"] for r in every})
print(",".join("DNS:" + h for h in hosts))' "$REPO/scripts/mock-servarr.py"
}

start_mock() {
    local logfile="$CACHE/mock-requests.jsonl"
    mkdir -p "$CACHE"
    rm -f "$logfile"
    if curl -fsS -o /dev/null "http://127.0.0.1:$MOCK_PORT/movies/newznab/api?t=caps&apikey=$API_KEY" 2>/dev/null; then
        die "something already listens on port $MOCK_PORT; stop it (pkill -f mock-servarr.py) and retry"
    fi
    local cert="$CACHE/mock-tls.crt" key="$CACHE/mock-tls.key" record=()
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=unarr-mock" \
        -addext "subjectAltName=$(mock_names)" \
        -keyout "$key" -out "$cert" 2>/dev/null || die "openssl could not make the mock's certificate"
    [ "${RECORD_METADATA:-0}" = 1 ] && record=(--record-metadata) && log "metadata fixtures missing from tests/fixtures/metadata are fetched from the real hosts"
    python3 -I "$REPO/scripts/mock-servarr.py" --listen "127.0.0.1:$MOCK_PORT" --fixtures "$REPO/tests/fixtures" --log "$logfile" \
        --tls-cert "$cert" --tls-key "$key" "${record[@]}" "${MOCK_APPS[@]}" 2>"$CACHE/mock.stderr.log" &
    MOCK_PID=$!
    for _ in $(seq 1 20); do
        if curl -fsS -o /dev/null "http://127.0.0.1:$MOCK_PORT/movies/newznab/api?t=caps&apikey=$API_KEY" 2>/dev/null; then
            log "mock services up on port $MOCK_PORT, requests logged to $logfile"
            return
        fi
        sleep 0.5
    done
    die "the mock did not come up, see $CACHE/mock.stderr.log"
}

report_refused() {
    local logfile="$CACHE/mock-requests.jsonl" hosts
    [ -f "$logfile" ] || return 0
    hosts="$(python3 -I -c 'import json,re,sys
seen=set()
for line in open(sys.argv[1], encoding="utf-8"):
    m=re.fullmatch(r"(?:connect|proxy) (\S+) refused", json.loads(line).get("served", ""))
    if m: seen.add(m.group(1))
print(" ".join(sorted(seen)))' "$logfile")"
    [ -z "$hosts" ] || log "refused by the mock, so never reached: $hosts"
}

stop_mock() {
    [ -n "$MOCK_PID" ] || return 0
    kill -TERM "$MOCK_PID" 2>/dev/null || true
    wait "$MOCK_PID" 2>/dev/null || true
    MOCK_PID=""
}

PROWLARR_PID=""
# Set by `golden` and `shell`: the original goes out only through the
# mock. Left at 0 only by `shell` with SHELL_DIRECT=1.
MOCK_IS_PROXY=0
start_prowlarr() {
    local data="$1"
    log "starting Prowlarr on port $PROWLARR_PORT, data dir $data"
    sed -i "s|<Port>[0-9]*</Port>|<Port>$PROWLARR_PORT</Port>|" "$data/config.xml"
    # As scripts/radarr-fixture.sh: the mock is the original's only way out
    # (HTTPS_PROXY, its certificate the only one trusted); `shell` with
    # SHELL_DIRECT=1 goes out directly, without the environment's proxy.
    local network=(-u HTTPS_PROXY -u https_proxy -u HTTP_PROXY -u http_proxy -u ALL_PROXY -u all_proxy)
    if [ "$MOCK_IS_PROXY" = 1 ]; then
        # torznab.invalid is the fixture's indexer that cannot be reached
        # (served-unreachable): the mock would answer for it. The sync
        # lists need its answer, to hand it to the applications.
        local direct="localhost,127.0.0.1,::1"
        if [ "${GOLDEN_APPS:-0}" != 1 ] && [ "${GOLDEN_LIDARR:-0}" != 1 ]; then
            direct+=",torznab.invalid"
        fi
        # DOTNET_SYSTEM_NET_DISABLEIPV6: the goldens are recorded without
        # IPv6, whatever the machine has. With it the originals connect in
        # another way and word a refused connection differently.
        network=(-u ALL_PROXY -u all_proxy -u https_proxy -u http_proxy -u no_proxy -u SSL_CERT_DIR
            HTTPS_PROXY="http://127.0.0.1:$MOCK_PORT" HTTP_PROXY="http://127.0.0.1:$MOCK_PORT"
            NO_PROXY="$direct" SSL_CERT_FILE="$CACHE/mock-tls.crt"
            DOTNET_SYSTEM_NET_DISABLEIPV6=1)
    fi
    env "${network[@]}" "$CACHE/Prowlarr/Prowlarr" -nobrowser -data="$data" >"$data/prowlarr.stdout.log" 2>&1 &
    PROWLARR_PID=$!
    for _ in $(seq 1 120); do
        if curl -fsS -o /dev/null -H "X-Api-Key: $API_KEY" "http://127.0.0.1:$PROWLARR_PORT/api/v1/system/status" 2>/dev/null; then
            log "Prowlarr is up"
            return
        fi
        kill -0 "$PROWLARR_PID" 2>/dev/null || die "Prowlarr exited early, see $data/prowlarr.stdout.log"
        sleep 1
    done
    die "Prowlarr did not come up, see $data/prowlarr.stdout.log"
}

stop_prowlarr() {
    [ -n "$PROWLARR_PID" ] || return 0
    log "stopping Prowlarr"
    kill -TERM "$PROWLARR_PID" 2>/dev/null || true
    for _ in $(seq 1 60); do
        kill -0 "$PROWLARR_PID" 2>/dev/null || break
        sleep 1
    done
    kill -KILL "$PROWLARR_PID" 2>/dev/null || true
    wait "$PROWLARR_PID" 2>/dev/null || true
    PROWLARR_PID=""
}

# GOLDEN_APPS=1 (the sync suite, milestone 5e): the real Sonarr and Radarr
# run beside the recording Prowlarr, each on a copy of its own fixture,
# with the mock as their only way out too. Prowlarr reaches them as
# `sonarr.test` and `radarr.test`, plain proxy requests the mock passes on
# and keeps (`/mock/exchanges`); they reach Prowlarr back as
# `prowlarr.test` (an indexer's test on save). `lidarr.test` is the mock's
# Lidarr. The binaries are those `make ui` extracted (SONARR_CACHE and
# RADARR_CACHE name another place).
SONARR_APP_PORT="${SONARR_APP_PORT:-8989}"
RADARR_APP_PORT="${RADARR_APP_PORT:-7878}"
SONARR_CACHE="${SONARR_CACHE:-$REPO/.cache/sonarr}"
RADARR_CACHE="${RADARR_CACHE:-$REPO/.cache/radarr}"
# GOLDEN_LIDARR=1 (milestone 6d): the real Lidarr instead, on a copy of its
# own fixture, as `lidarr.test` (for Prowlarr's sync into Lidarr, recorded
# into tests/fixtures/lidarr/golden-prowlarr-sync); Sonarr and Radarr are
# not started, and the set's setup leaves their applications disabled.
# Lidarr's own requests to Prowlarr (an indexer's test on save) are kept
# among the exchanges.
LIDARR_APP_PORT="${LIDARR_APP_PORT:-8686}"
LIDARR_CACHE="${LIDARR_CACHE:-$REPO/.cache/lidarr}"
MOCK_APPS=()
APP_PIDS=()
if [ "${GOLDEN_LIDARR:-0}" = 1 ]; then
    [ "${GOLDEN_APPS:-0}" = 1 ] && die "GOLDEN_APPS=1 and GOLDEN_LIDARR=1 are two recordings; pick one"
    MOCK_APPS=(--forward "lidarr.test=127.0.0.1:$LIDARR_APP_PORT" --forward "prowlarr.test=127.0.0.1:$PROWLARR_PORT")
elif [ "${GOLDEN_APPS:-0}" = 1 ]; then
    MOCK_APPS=(--forward "sonarr.test=127.0.0.1:$SONARR_APP_PORT" --forward "radarr.test=127.0.0.1:$RADARR_APP_PORT"
        --forward "prowlarr.test=127.0.0.1:$PROWLARR_PORT" --forward-quiet prowlarr.test --lidarr lidarr.test)
fi

start_app() {
    local name="$1" binary="$2" port="$3" data="$CACHE/golden-$1" api="/api/v3"
    [ "$name" = lidarr ] && api="/api/v1"
    [ -x "$binary" ] || die "no $binary: run 'make ui' (without UNARR_NO_ORIGINAL) first"
    rm -rf "$data"
    mkdir -p "$data"
    cp "$REPO/tests/fixtures/$name/$name.db" "$REPO/tests/fixtures/$name/config.xml" "$data/"
    sed -i "s|<Port>[0-9]*</Port>|<Port>$port</Port>|" "$data/config.xml"
    python3 -I -c "import sqlite3,sys,datetime; c=sqlite3.connect(sys.argv[1]); c.execute('update ScheduledTasks set LastExecution=?', (datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%d %H:%M:%SZ'),)); c.commit(); c.close()" "$data/$name.db"
    log "starting the real $name on port $port, data dir $data"
    env -u ALL_PROXY -u all_proxy -u https_proxy -u http_proxy -u no_proxy -u SSL_CERT_DIR \
        HTTPS_PROXY="http://127.0.0.1:$MOCK_PORT" HTTP_PROXY="http://127.0.0.1:$MOCK_PORT" \
        NO_PROXY="localhost,127.0.0.1,::1,.invalid" SSL_CERT_FILE="$CACHE/mock-tls.crt" \
        DOTNET_SYSTEM_NET_DISABLEIPV6=1 \
        "$binary" -nobrowser -data="$data" >"$data/$name.stdout.log" 2>&1 &
    APP_PIDS+=($!)
    for _ in $(seq 1 120); do
        if curl -fsS -o /dev/null -H "X-Api-Key: $API_KEY" "http://127.0.0.1:$port$api/system/status" 2>/dev/null; then
            log "$name is up"
            return
        fi
        sleep 1
    done
    die "$name did not come up, see $data/$name.stdout.log"
}

stop_apps() {
    local pid
    for pid in "${APP_PIDS[@]}"; do
        kill -TERM "$pid" 2>/dev/null || true
    done
    for pid in "${APP_PIDS[@]}"; do
        wait "$pid" 2>/dev/null || true
    done
    APP_PIDS=()
}
trap 'stop_prowlarr; stop_apps; stop_mock' EXIT

# A config.xml for an empty data folder: the fixture's API key, forms
# authentication off, so that `shell` works before the fixture is there.
blank_config() {
    cat >"$1/config.xml" <<XML
<Config>
  <BindAddress>*</BindAddress>
  <Port>$PROWLARR_PORT</Port>
  <SslPort>6969</SslPort>
  <EnableSsl>False</EnableSsl>
  <LaunchBrowser>False</LaunchBrowser>
  <ApiKey>$API_KEY</ApiKey>
  <AuthenticationMethod>External</AuthenticationMethod>
  <AuthenticationRequired>DisabledForLocalAddresses</AuthenticationRequired>
  <Branch>master</Branch>
  <LogLevel>debug</LogLevel>
  <SslCertPath></SslCertPath>
  <SslCertPassword></SslCertPassword>
  <UrlBase></UrlBase>
  <InstanceName>Prowlarr</InstanceName>
  <UpdateMechanism>Docker</UpdateMechanism>
</Config>
XML
}

# Start Prowlarr on a throwaway copy of the fixture, so recording never mutates it.
start_on_fixture_copy() {
    download
    fetch_definitions
    local data="$CACHE/golden-data"
    rm -rf "$data"
    mkdir -p "$data"
    if [ -f "$FIXTURE_DIR/prowlarr.db" ]; then
        cp "$FIXTURE_DIR/prowlarr.db" "$data/prowlarr.db"
        cp "$FIXTURE_DIR/config.xml" "$data/config.xml"
        # Mark every scheduled task as just run, so Prowlarr does not sync
        # the applications, update the definitions, check health or clean
        # house while we record: the goldens describe the fixture as committed.
        python3 -I -c "import sqlite3,sys,datetime; c=sqlite3.connect(sys.argv[1]); c.execute('update ScheduledTasks set LastExecution=?', (datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%d %H:%M:%SZ'),)); c.commit(); c.close()" "$data/prowlarr.db"
    else
        [ "${1:-}" = blank-ok ] || die "no fixture at $FIXTURE_DIR/prowlarr.db"
        log "no fixture yet: an empty data folder"
        blank_config "$data"
    fi
    copy_definitions "$data/Definitions"
    # The download clients at the mock (golden/setup.sql), which Unarr's
    # contract test applies to its copy as well.
    if [ -f "$data/prowlarr.db" ] && [ -f "$GOLDEN_DIR/setup.sql" ]; then
        python3 -I -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.executescript(open(sys.argv[2], encoding='utf-8').read()); c.commit(); c.close()" \
            "$data/prowlarr.db" "$GOLDEN_DIR/setup.sql"
    fi
    if [ -n "${GOLDEN_SETUP:-}" ]; then
        log "preparing the copy with $GOLDEN_SETUP"
        bash "$GOLDEN_SETUP" "$data" prowlarr.db
    fi
    start_prowlarr "$data"
}

cmd_golden() {
    [ "$HAVE_ICU" = 1 ] || die "libicu is needed to record: without it Prowlarr sorts and names things differently"
    start_mock
    MOCK_IS_PROXY=1
    if [ "${GOLDEN_APPS:-0}" = 1 ]; then
        start_app sonarr "$SONARR_CACHE/Sonarr/Sonarr" "$SONARR_APP_PORT"
        start_app radarr "$RADARR_CACHE/Radarr/Radarr" "$RADARR_APP_PORT"
    fi
    if [ "${GOLDEN_LIDARR:-0}" = 1 ]; then
        start_app lidarr "$LIDARR_CACHE/Lidarr/Lidarr" "$LIDARR_APP_PORT"
    fi
    start_on_fixture_copy
    local requests="${GOLDEN_REQUESTS:-$GOLDEN_DIR/requests.txt}" out="${GOLDEN_OUT:-$GOLDEN_DIR}"
    mkdir -p "$out"
    python3 -I "$REPO/scripts/record-golden.py" \
        --base-url "http://127.0.0.1:$PROWLARR_PORT" --api-key "$API_KEY" --mock-url "http://127.0.0.1:$MOCK_PORT" \
        --requests "$requests" --out "$out" --login unarr:fixture --signalr \
        --data-dir "$CACHE/golden-data" --database "$CACHE/golden-data/prowlarr.db"
    if [ -n "${SCHEMAS_OUT:-}" ] || [ "$out" = "$GOLDEN_DIR" ]; then
        record_schemas
    fi
    stop_prowlarr
    stop_apps
    stop_mock
    report_refused
    log "golden files written to $out"
}

# Provider schemas: the field metadata (labels, help text, select options)
# the API returns for each implementation, which Unarr embeds to render the
# same `fields`. Also the UI strings. `indexer/schema` is not kept here:
# Unarr builds it from the definitions, and the golden holds it.
record_schemas() {
    local out="${SCHEMAS_OUT:-$REPO/crates/unarr-api/schemas/prowlarr}"
    mkdir -p "$out"
    for r in downloadclient notification applications indexerproxy appprofile; do
        curl -fsS -H "X-Api-Key: $API_KEY" "http://127.0.0.1:$PROWLARR_PORT/api/v1/$r/schema" \
            | python3 -I -c "import json,sys; json.dump(json.load(sys.stdin), sys.stdout, indent=1, sort_keys=True, ensure_ascii=False); print()" \
            >"$out/$r-schema.json"
        log "recorded $r/schema"
    done
    cp "$CACHE/Prowlarr/Localization/Core/en.json" "$out/localization-en.json"
    # `system/routes`: the original's endpoint graph, which Unarr serves
    # as the record of the routes it answers alike.
    curl -fsS -H "X-Api-Key: $API_KEY" "http://127.0.0.1:$PROWLARR_PORT/api/v1/system/routes" >"$out/system-routes.txt"
    curl -fsS -H "X-Api-Key: $API_KEY" "http://127.0.0.1:$PROWLARR_PORT/api/v1/system/routes/duplicate" \
        | python3 -I -c "import json,sys; json.dump(json.load(sys.stdin), sys.stdout, indent=1, sort_keys=True, ensure_ascii=False); print()" \
        >"$out/system-routes-duplicate.json"
    log "recorded system/routes"
}

# The official frontend (GPL-3.0, like Unarr) is embedded in unarrd by
# rust-embed from crates/unarr-api/ui/prowlarr. Source maps are left out.
cmd_ui() {
    download
    local dest="$REPO/crates/unarr-api/ui/prowlarr"
    mkdir -p "$dest"
    find "$dest" -mindepth 1 ! -name .gitkeep -delete
    cp -R "$CACHE/Prowlarr/UI/." "$dest/"
    find "$dest" -name '*.map' -type f -delete
    echo "$PROWLARR_VERSION" >"$dest/VERSION"
    log "UI $PROWLARR_VERSION copied to $dest ($(du -sh "$dest" | cut -f1))"
}

# GOLDEN_APPS=1 starts the real Sonarr and Radarr beside it, as `golden`
# does (with GOLDEN_SETUP=tests/fixtures/prowlarr/sync/setup.sh, Prowlarr
# syncs into them): the three originals at work, for the measurements of
# docs/originals-comparison.md.
cmd_shell() {
    start_mock
    MOCK_IS_PROXY=1
    if [ "${SHELL_DIRECT:-0}" = 1 ]; then
        [ "${GOLDEN_APPS:-0}" = 1 ] && die "SHELL_DIRECT=1 and GOLDEN_APPS=1 together would let the applications out too; pick one"
        MOCK_IS_PROXY=0
        log "WARNING: SHELL_DIRECT=1: Prowlarr goes out directly; its indexers' requests reach the real hosts"
    fi
    if [ "${GOLDEN_APPS:-0}" = 1 ]; then
        start_app sonarr "$SONARR_CACHE/Sonarr/Sonarr" "$SONARR_APP_PORT"
        start_app radarr "$RADARR_CACHE/Radarr/Radarr" "$RADARR_APP_PORT"
    fi
    start_on_fixture_copy blank-ok
    log "Prowlarr running at http://127.0.0.1:$PROWLARR_PORT with API key $API_KEY; Ctrl-C to stop"
    wait "$PROWLARR_PID"
}

if [ -n "${UNARR_NO_ORIGINAL:-}" ]; then
    case "${1:-}" in
        golden|shell) die "UNARR_NO_ORIGINAL is set: no original runs here (upstream/PORTING.md, fixed rule 3)" ;;
    esac
fi

case "${1:-}" in
    golden) cmd_golden ;;
    shell) cmd_shell ;;
    ui) cmd_ui ;;
    definitions) cmd_definitions ;;
    fetch-definitions) fetch_definitions ;;
    *) die "usage: $0 {golden|shell|ui|definitions|fetch-definitions}" ;;
esac
