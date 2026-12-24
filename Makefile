# Unarr — project Makefile
.DEFAULT_GOAL := help
NAME  ?= unarr
IMAGE ?= ghcr.io/unarr-hq/unarr
TAG   ?= dev

.PHONY: help build run run-both test panic-test fmt lint check deny release-notes clean docker docker-full check-name golden golden-radarr golden-lidarr golden-lidarr-acquisition golden-lidarr-import golden-lidarr-rename golden-lidarr-settings golden-lidarr-library golden-lidarr-manualimport golden-lidarr-retag golden-lidarr-trackfile golden-lidarr-clients golden-lidarr-pending golden-lidarr-prowlarr-sync golden-prowlarr golden-prowlarr-engine golden-prowlarr-natives golden-prowlarr-sync golden-prowlarr-writes golden-script sonarr radarr lidarr prowlarr ui ui-sonarr ui-radarr ui-lidarr ui-prowlarr prowlarr-definitions ui-present bazarr bazarr-radarr prowlarr-sync prowlarr-sync-radarr recyclarr recyclarr-radarr http-audit anonymize scale-fixture compare-originals compare-prowlarr memory-peak route-percentiles test-scripts upstream-sonarr upstream-radarr upstream-prowlarr upstream-lidarr bump-sonarr bump-radarr bump-prowlarr bump-lidarr ui-smoke \
	upstream-plan-sonarr upstream-plan-radarr upstream-plan-prowlarr upstream-plan-lidarr upstream-announce-sonarr upstream-announce-radarr upstream-announce-prowlarr upstream-announce-lidarr \
	upstream-assemble-sonarr upstream-assemble-radarr upstream-assemble-prowlarr upstream-assemble-lidarr upstream-pr-sonarr upstream-pr-radarr upstream-pr-prowlarr upstream-pr-lidarr \
	upstream-apply-sonarr upstream-apply-radarr upstream-apply-prowlarr upstream-apply-lidarr upstream-prowlarr-definitions upstream-prowlarr-definitions-issue \
	upstream-plan-prowlarr-definitions bump-prowlarr-definitions upstream-assemble-prowlarr-definitions \
	upstream-apply-prowlarr-definitions upstream-pr-prowlarr-definitions metadata-check metadata-check-issue music-clips fpcalc-arm64 fpcalc-arm64-check fpcalc-armv7 fpcalc-armv7-check armv7 armv7-smoke
UNARR_URL ?= http://127.0.0.1:8989
RADARR_URL ?= http://127.0.0.1:7878
PROWLARR_URL ?= http://127.0.0.1:9696
LIDARR_URL ?= http://127.0.0.1:8686
UNARR_API_KEY ?= 0123456789abcdef0123456789abcdef
OUT ?= .cache/anonymized
APP ?= sonarr
SCRIPT_LIST ?= golden-script
# http-audit: Radarr unless AUDIT_APP=sonarr (asks UNARR_URL), prowlarr
# (asks PROWLARR_URL) or lidarr (asks LIDARR_URL), each replaying its own list.
AUDIT_APP ?= radarr
AUDIT_URL = $(if $(filter sonarr,$(AUDIT_APP)),$(UNARR_URL),$(if $(filter prowlarr,$(AUDIT_APP)),$(PROWLARR_URL),$(if $(filter lidarr,$(AUDIT_APP)),$(LIDARR_URL),$(RADARR_URL))))
AUDIT_REQUESTS = $(or $(REQUESTS),tests/fixtures/$(AUDIT_APP)/golden/requests.txt)
# ui-smoke: the personalities to open, and where its Python packages live.
SMOKE_APP ?= sonarr,radarr,prowlarr,lidarr
UI_SMOKE_VENV ?= $(or $(UNARR_CACHE),.cache)/ui-smoke-venv
MUSIC_CLIPS_VENV ?= $(or $(UNARR_CACHE),.cache)/music-clips-venv
# armv7: 32-bit ARM, static musl, cross-compiled with zig (scripts/zigbuild-requirements.txt).
ARMV7 = armv7-unknown-linux-musleabihf
ZIGBUILD_VENV ?= $(or $(UNARR_CACHE),.cache)/zigbuild-venv

help: ## Show this help
	@grep -E '^[a-zA-Z0-9_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN{FS=":.*?## "}{printf "  %-14s %s\n", $$1, $$2}'

build: ## Build unarrd in release mode
	cargo build --release --bin unarrd

run: ## Run unarrd from source on the Sonarr fixture (RUST_LOG=debug for verbose output)
	cargo run --bin unarrd -- --data .cache/unarr --import-from tests/fixtures/sonarr --bind 127.0.0.1

run-both: ## Run unarrd from source on the fixtures, Sonarr on 8989, Radarr on 7878, Prowlarr on 9696 and Lidarr on 8686
	@for app in sonarr radarr prowlarr lidarr; do mkdir -p .cache/unarr-both/$$app; \
		test -f .cache/unarr-both/$$app/config.xml || cp tests/fixtures/$$app/config.xml tests/fixtures/$$app/$$app.db .cache/unarr-both/$$app/; done
	cargo run --bin unarrd -- --data .cache/unarr-both --personalities sonarr,radarr,prowlarr,lidarr --bind 127.0.0.1

test: ui-present ## Run all tests (needs the web UI: make ui)
	cargo test --workspace

panic-test: ui-present ## What a panic costs, on a release build with the test-only panic switch (in target/panic-switch: target/release/unarrd never has the switch)
	cargo test --release --target-dir target/panic-switch -p unarrd --features panic-switch --test panic

ui-present:
	@for app in sonarr radarr prowlarr lidarr; do test -f crates/unarr-api/ui/$$app/index.html || { echo "the $$app web UI is not embedded yet: run 'make ui' first (the login page tests need it)"; exit 1; }; done
	@test -f crates/unarr-core/definitions/prowlarr/COMMIT || { echo "Prowlarr's indexer definitions are not there yet: run 'make ui' first (the Prowlarr tests read them)"; exit 1; }

fmt: ## Format the code
	cargo fmt --all

lint: ## Clippy with warnings as errors
	cargo clippy --workspace --all-targets -- -D warnings

check: ## fmt check + lint + test + the scripts' tests, what CI runs
	cargo fmt --all -- --check
	$(MAKE) lint
	$(MAKE) test
	$(MAKE) test-scripts

armv7: $(ZIGBUILD_VENV)/.installed ## Cross-compile unarrd for 32-bit ARM (armv7, static musl, jemalloc) with zig: target/$(ARMV7)/debug/unarrd, no debug information
	rustup target add $(ARMV7)
	PATH="$(abspath $(ZIGBUILD_VENV))/bin:$$PATH" CARGO_PROFILE_DEV_DEBUG=0 cargo zigbuild -p unarrd --target $(ARMV7)

armv7-smoke: armv7 ## Start the armv7 unarrd under qemu-arm with the four personalities on a copy of the fixtures and require /ping OK from each (apt-get install qemu-user)
	scripts/armv7-smoke.sh target/$(ARMV7)/debug/unarrd

$(ZIGBUILD_VENV)/.installed: scripts/zigbuild-requirements.txt
	python3 -m venv $(ZIGBUILD_VENV)
	$(ZIGBUILD_VENV)/bin/pip install -q -r $<
	@touch $@

ui-smoke: ui-present $(UI_SMOKE_VENV)/.installed ## Open every page of the embedded UIs in a headless browser over unarrd on a copy of the fixtures; fails on console errors, 4xx/5xx, pages left loading (SMOKE_APP=sonarr|radarr|prowlarr|lidarr, UI_SMOKE_CHANNEL=chrome; report in .cache/ui-smoke)
	@$(UI_SMOKE_VENV)/bin/python -I scripts/ui-smoke.py --app $(SMOKE_APP)

$(UI_SMOKE_VENV)/.installed: scripts/ui-smoke-requirements.txt
	python3 -m venv $(UI_SMOKE_VENV)
	$(UI_SMOKE_VENV)/bin/pip install -q -r $<
	@touch $@

music-clips: $(MUSIC_CLIPS_VENV)/.installed ## Regenerate Lidarr's audio clips in tests/fixtures/music (ffmpeg, mutagen); re-record tests/fixtures/lidarr/tags after
	@$(MUSIC_CLIPS_VENV)/bin/python -I scripts/music-clips.py

$(MUSIC_CLIPS_VENV)/.installed: scripts/music-clips-requirements.txt
	python3 -m venv $(MUSIC_CLIPS_VENV)
	$(MUSIC_CLIPS_VENV)/bin/pip install -q -r $<
	@touch $@

# The metadata servers' check (issue #9, section 7; .github/workflows/metadata-servers.yml):
# the hosts asked for what tests/fixtures/metadata/ holds, the shapes compared.
METADATA_CHECK_OUT ?= .cache/metadata-check

fpcalc-arm64: ## Build a fully static fpcalc for linux-arm64 (chromaprint 1.6.0, FFmpeg 8.0, musl, zig 0.13.0 from PyPI) into .cache/fpcalc/out; its SHA-256 is upstream/fpcalc.pin's arm64.sha256
	@scripts/fpcalc.sh build arm64

fpcalc-arm64-check: ## Check the built arm64 fpcalc: no dynamic section, no interpreter, and under qemu-aarch64 the same fingerprints as the pinned x86_64 release on the test clips
	@scripts/fpcalc.sh check arm64

fpcalc-armv7: ## Build a fully static fpcalc for linux-armv7 (the same recipe for ARMv7-A hard float, FFmpeg without assembly) into .cache/fpcalc/out-armv7; its SHA-256 is upstream/fpcalc.pin's armv7.sha256
	@scripts/fpcalc.sh build armv7

fpcalc-armv7-check: ## Check the built armv7 fpcalc: no dynamic section, no interpreter, and under qemu-arm the same fingerprints as the pinned x86_64 release on the test clips
	@scripts/fpcalc.sh check armv7

metadata-check: ## Ask Skyhook, api.radarr.video and the Servarr services for the recorded answers and compare the shapes (network; report in .cache/metadata-check)
	@python3 -I scripts/metadata-check.py ask --out $(METADATA_CHECK_OUT)

metadata-check-issue: ## Open the issue of the check's differences, unless one with its title is open (the workflow, GITHUB_TOKEN)
	@python3 -I scripts/metadata-check.py issue --report $(METADATA_CHECK_OUT)/report.json

test-scripts: ## Unit tests of the Python scripts (scripts/tests; no network)
	@python3 -I -m unittest discover -s scripts/tests -t scripts/tests

deny: ## Advisories, licences and sources of the dependencies (cargo install cargo-deny; deny.toml)
	cargo deny check

release-notes: ## The CHANGELOG.md entry of a version, as its GitHub Release says it (VERSION=0.1.0)
	@test -n "$(VERSION)" || { echo "usage: make release-notes VERSION=0.1.0"; exit 2; }
	@python3 -I scripts/release-notes.py $(VERSION)

clean: ## Remove build artifacts
	cargo clean

docker: ## Build the container image locally ($(IMAGE):$(TAG))
	docker build -t $(IMAGE):$(TAG) .

docker-full: ## Build the full image, with the tools custom scripts use, its packages fetched anew ($(IMAGE):$(TAG)-full)
	docker build --target full --no-cache-filter full -t $(IMAGE):$(TAG)-full .

golden: ## Re-record tests/fixtures/sonarr/golden from the real Sonarr on the fixture
	@scripts/sonarr-fixture.sh golden

sonarr: ## Run the real Sonarr on a copy of the fixture, for manual comparison
	@scripts/sonarr-fixture.sh shell

golden-radarr: ## Re-record tests/fixtures/radarr/golden from the real Radarr on the fixture
	@scripts/radarr-fixture.sh golden

radarr: ## Run the real Radarr on a copy of the fixture, for manual comparison
	@scripts/radarr-fixture.sh shell

golden-lidarr: ## Re-record tests/fixtures/lidarr/golden from the real Lidarr on the fixture
	@scripts/lidarr-fixture.sh golden

golden-lidarr-acquisition: ## Re-record tests/fixtures/lidarr/golden-acquisition (searches, grabs, queue) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-acquisition/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-acquisition scripts/lidarr-fixture.sh golden

golden-lidarr-import: ## Re-record tests/fixtures/lidarr/golden-import (import, manual import, previews, disk scan, notifications) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-import/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-import scripts/lidarr-fixture.sh golden

golden-lidarr-rename: ## Re-record tests/fixtures/lidarr/golden-rename (rename previews and RenameFiles, renaming on) from the real Lidarr on the fixture
	@GOLDEN_SETUP=tests/fixtures/lidarr/golden-rename/setup.sh GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-rename/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-rename scripts/lidarr-fixture.sh golden

golden-lidarr-settings: ## Re-record tests/fixtures/lidarr/golden-settings (every settings page and catalogue written) from the real Lidarr on the fixture
	@GOLDEN_SETUP=tests/fixtures/lidarr/golden-settings/setup.sh GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-settings/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-settings scripts/lidarr-fixture.sh golden

golden-lidarr-library: ## Re-record tests/fixtures/lidarr/golden-library (lookups, refresh, adds, edits, deletions) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-library/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-library scripts/lidarr-fixture.sh golden

golden-lidarr-manualimport: ## Re-record tests/fixtures/lidarr/golden-manualimport (the interactive import's reprocessing) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-manualimport/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-manualimport scripts/lidarr-fixture.sh golden

golden-lidarr-trackfile: ## Re-record tests/fixtures/lidarr/golden-trackfile (track files deleted, one and in bulk) from the real Lidarr on the fixture
	@GOLDEN_SETUP=tests/fixtures/lidarr/golden-trackfile/setup.sh GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-trackfile/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-trackfile scripts/lidarr-fixture.sh golden

golden-lidarr-retag: ## Re-record tests/fixtures/lidarr/golden-retag (tag writing; the files the original wrote go to written/) from the real Lidarr on the fixture
	@GOLDEN_SETUP=tests/fixtures/lidarr/golden-retag/setup.sh GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-retag/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-retag scripts/lidarr-fixture.sh golden
	@python3 -I -c 'import shutil,sys; shutil.copytree(sys.argv[1], sys.argv[2], dirs_exist_ok=True)' \
		"$${MUSIC_DIR:-/music}/Franz Ferdinand" tests/fixtures/lidarr/golden-retag/written

golden-lidarr-clients: ## Re-record tests/fixtures/lidarr/golden-clients (the homelab clients' requests, parse, history/failed, the track file editor) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-clients/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-clients scripts/lidarr-fixture.sh golden

golden-lidarr-pending: ## Re-record tests/fixtures/lidarr/golden-pending (releases a delay profile holds, in the queue, grabbed and removed from it) from the real Lidarr on the fixture
	@GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-pending/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-pending scripts/lidarr-fixture.sh golden

golden-script: ## Re-record what a Custom Script connection of the real APP=sonarr|radarr|lidarr|prowlarr gives its script (SCRIPT_LIST=golden-script-health: the health events, 16 minutes)
	@GOLDEN_SETUP=tests/fixtures/custom-script/setup.sh GOLDEN_REQUESTS=tests/fixtures/$(APP)/$(SCRIPT_LIST)/requests.txt \
		GOLDEN_OUT=tests/fixtures/$(APP)/$(SCRIPT_LIST) scripts/$(APP)-fixture.sh golden
	@rm -f tests/fixtures/$(APP)/$(SCRIPT_LIST)/signalr.json # not compared

golden-lidarr-prowlarr-sync: ## Re-record tests/fixtures/lidarr/golden-prowlarr-sync: the original Prowlarr syncing its indexers into the real Lidarr (beside it, on the Lidarr fixture)
	@GOLDEN_LIDARR=1 GOLDEN_SETUP=tests/fixtures/lidarr/golden-prowlarr-sync/setup.sh GOLDEN_REQUESTS=tests/fixtures/lidarr/golden-prowlarr-sync/requests.txt \
		GOLDEN_OUT=tests/fixtures/lidarr/golden-prowlarr-sync SCHEMAS_OUT=.cache/prowlarr/lidarr-sync-schemas scripts/prowlarr-fixture.sh golden

lidarr: ## Run the real Lidarr on a copy of the fixture, for manual comparison (LIDARR_PORT moves it off 8686)
	@scripts/lidarr-fixture.sh shell

golden-prowlarr: ## Re-record tests/fixtures/prowlarr/golden from the real Prowlarr on the fixture
	@scripts/prowlarr-fixture.sh golden

golden-prowlarr-engine: ## Re-record tests/fixtures/prowlarr/engine/golden (the Cardigann engine's features on hand-made definitions) from the real Prowlarr
	@GOLDEN_SETUP=tests/fixtures/prowlarr/engine/setup.sh GOLDEN_REQUESTS=tests/fixtures/prowlarr/engine/golden/requests.txt \
		GOLDEN_OUT=tests/fixtures/prowlarr/engine/golden SCHEMAS_OUT=.cache/prowlarr/engine-schemas scripts/prowlarr-fixture.sh golden

golden-prowlarr-natives: ## Re-record the goldens of one family of native indexers, tests/fixtures/prowlarr/natives/<GROUP>/golden, from the real Prowlarr against the mock trackers (GROUP=gazelle...)
	@test -n "$(GROUP)" || { echo "usage: make golden-prowlarr-natives GROUP=<folder under tests/fixtures/prowlarr/natives>"; exit 2; }
	@NATIVES_GROUP=$(GROUP) GOLDEN_SETUP=tests/fixtures/prowlarr/natives/setup.sh \
		GOLDEN_REQUESTS=tests/fixtures/prowlarr/natives/$(GROUP)/golden/requests.txt \
		GOLDEN_OUT=tests/fixtures/prowlarr/natives/$(GROUP)/golden SCHEMAS_OUT=.cache/prowlarr/natives-schemas scripts/prowlarr-fixture.sh golden

golden-prowlarr-sync: ## Re-record tests/fixtures/prowlarr/sync/golden: the original Prowlarr syncing its indexers into the real Sonarr and Radarr (beside it, each on its fixture) and into the mock's Lidarr
	@GOLDEN_APPS=1 GOLDEN_SETUP=tests/fixtures/prowlarr/sync/setup.sh GOLDEN_REQUESTS=tests/fixtures/prowlarr/sync/golden/requests.txt \
		GOLDEN_OUT=tests/fixtures/prowlarr/sync/golden SCHEMAS_OUT=.cache/prowlarr/sync-schemas scripts/prowlarr-fixture.sh golden

golden-prowlarr-writes: ## Re-record tests/fixtures/prowlarr/writes/golden: the remaining writes (tags, custom filters, config, download clients, notifications, indexer proxies, indexers of every kind) from the real Prowlarr
	@GOLDEN_SETUP=tests/fixtures/prowlarr/writes/setup.sh GOLDEN_REQUESTS=tests/fixtures/prowlarr/writes/golden/requests.txt \
		GOLDEN_OUT=tests/fixtures/prowlarr/writes/golden SCHEMAS_OUT=.cache/prowlarr/writes-schemas scripts/prowlarr-fixture.sh golden

prowlarr: ## Run the real Prowlarr on a copy of the fixture, for manual comparison; the mock is its only way out (SHELL_DIRECT=1 lets it out, with a warning)
	@scripts/prowlarr-fixture.sh shell

ui: ui-sonarr ui-radarr ui-prowlarr ui-lidarr prowlarr-definitions ## Fetch the official web UIs into crates/unarr-api/ui for embedding, and Prowlarr's pinned indexer definitions

ui-sonarr: ## Fetch the official Sonarr web UI into crates/unarr-api/ui/sonarr
	@scripts/sonarr-fixture.sh ui

ui-radarr: ## Fetch the official Radarr web UI into crates/unarr-api/ui/radarr
	@scripts/radarr-fixture.sh ui

ui-lidarr: ## Fetch the official Lidarr web UI into crates/unarr-api/ui/lidarr
	@scripts/lidarr-fixture.sh ui

ui-prowlarr: ## Fetch the official Prowlarr web UI into crates/unarr-api/ui/prowlarr
	@scripts/prowlarr-fixture.sh ui

prowlarr-definitions: ## Copy Prowlarr's indexer definitions pinned in upstream/prowlarr-definitions.pin into crates/unarr-core/definitions/prowlarr
	@scripts/prowlarr-fixture.sh definitions

scale-fixture: ## Grow the fixtures to 950 series, 2,123 movies and twenty times Lidarr's artists, with 50,000 history rows each, in .cache/scaled, for measurements
	@python3 -I scripts/scale-fixture.py --out .cache/scaled/sonarr
	@python3 -I scripts/scale-fixture.py --app radarr --out .cache/scaled/radarr
	@python3 -I scripts/scale-fixture.py --app lidarr --out .cache/scaled/lidarr

compare-originals: ## Measure RAM, CPU and latency of the original Sonarr and Radarr, or Lidarr, beside Unarr (APPS=sonarr,radarr by default, APPS=lidarr for Lidarr alone; LIBRARY=real|scaled, REPEAT=n; about an hour a run; needs make ui, and make scale-fixture for scaled)
	@python3 -I scripts/compare-originals.py --library $(or $(LIBRARY),real) --repeat $(or $(REPEAT),1) $(if $(APPS),--apps $(APPS))

compare-prowlarr: ## Measure the original Prowlarr, Sonarr and Radarr beside Unarr's three: idle, a sync, a search fanned out to every indexer (LIDARR=1 adds Lidarr idle on its fixture, four against four; needs make ui and a release build of unarrd)
	@python3 -I scripts/compare-prowlarr.py $(if $(LIDARR),--lidarr)

memory-peak: ## Peak RSS of an RSS sync of ~1,100 releases and of interactive searches of a Radarr movie and a Sonarr episode through Prowlarr, split Prowlarr / Sonarr or Radarr, and what the allocator keeps (mocks only; needs make ui; musl build with jemalloc, as the image; REPEAT=n; report in .cache/memory-peak)
	cargo build --release --target x86_64-unknown-linux-musl --bin unarrd
	@python3 -I scripts/memory-peak.py --repeat $(or $(REPEAT),3)

route-percentiles: ## p50, p95, p99 of the routes with a target in docs/DESIGN.md section 9, originals beside Unarr (LIBRARY=real|scaled, REPEAT=n runs; builds unarrd first; needs make ui, and make scale-fixture for scaled)
	cargo build --release --bin unarrd
	@python3 -I scripts/route-percentiles.py --library $(or $(LIBRARY),real) --repeat $(or $(REPEAT),1)

upstream-sonarr: ## Fetch upstream Sonarr, triage its commits since upstream/sonarr.lock up to the target release (TARGET=X.Y.Z.BUILD, FORMAT=json, RELEASES=api|tags|file)
	@python3 -I scripts/upstream-triage.py --app sonarr --fetch --releases $(or $(RELEASES),api) $(if $(TARGET),--target $(TARGET)) $(if $(FORMAT),--format $(FORMAT))

upstream-radarr: ## Fetch upstream Radarr, triage its commits since upstream/radarr.lock up to the target release (TARGET=X.Y.Z.BUILD, FORMAT=json, RELEASES=api|tags|file)
	@python3 -I scripts/upstream-triage.py --app radarr --fetch --releases $(or $(RELEASES),api) $(if $(TARGET),--target $(TARGET)) $(if $(FORMAT),--format $(FORMAT))

upstream-prowlarr: ## Fetch upstream Prowlarr, triage its commits since upstream/prowlarr.lock up to the target release (TARGET=X.Y.Z.BUILD, FORMAT=json, RELEASES=api|tags|file)
	@python3 -I scripts/upstream-triage.py --app prowlarr --fetch --releases $(or $(RELEASES),api) $(if $(TARGET),--target $(TARGET)) $(if $(FORMAT),--format $(FORMAT))

upstream-lidarr: ## Fetch upstream Lidarr, triage its commits since upstream/lidarr.lock up to the target release (TARGET=X.Y.Z.BUILD, FORMAT=json, RELEASES=api|tags|file)
	@python3 -I scripts/upstream-triage.py --app lidarr --fetch --releases $(or $(RELEASES),api) $(if $(TARGET),--target $(TARGET)) $(if $(FORMAT),--format $(FORMAT))

# bump-<app>: the arguments of scripts/pin-bump.py, from the variables the help names.
BUMP_ARGS = --releases $(or $(RELEASES),api) $(if $(TARGET),--target $(TARGET)) $(if $(STEPS),--steps $(STEPS)) \
	$(if $(DRY_RUN),--dry-run) $(if $(BASELINE),--baseline) $(if $(LISTS),--lists $(LISTS))

bump-sonarr: ## Bump upstream/sonarr.pin to the triage's target and record again from it; summary in .cache/bump/sonarr (TARGET=, RELEASES=api|tags|file, STEPS=fetch,record,apply,test,summary or cursor at the end of the port, DRY_RUN=1, BASELINE=1, LISTS=)
	@python3 -I scripts/pin-bump.py --app sonarr $(BUMP_ARGS)

bump-radarr: ## Bump upstream/radarr.pin to the triage's target and record again from it; summary in .cache/bump/radarr (TARGET=, RELEASES=api|tags|file, STEPS=fetch,record,apply,test,summary or cursor at the end of the port, DRY_RUN=1, BASELINE=1, LISTS=)
	@python3 -I scripts/pin-bump.py --app radarr $(BUMP_ARGS)

bump-prowlarr: ## Bump upstream/prowlarr.pin to the triage's target and record again from it; summary in .cache/bump/prowlarr (TARGET=, RELEASES=api|tags|file, STEPS=fetch,record,apply,test,summary or cursor at the end of the port, DRY_RUN=1, BASELINE=1, LISTS=)
	@python3 -I scripts/pin-bump.py --app prowlarr $(BUMP_ARGS)

bump-lidarr: ## Bump upstream/lidarr.pin to the triage's target and record again from it; summary in .cache/bump/lidarr (TARGET=, RELEASES=api|tags|file, STEPS=fetch,record,apply,test,summary or cursor at the end of the port, DRY_RUN=1, BASELINE=1, LISTS=)
	@python3 -I scripts/pin-bump.py --app lidarr $(BUMP_ARGS)

# The definitions' own cursor (phase 5, decision 6C): upstream/prowlarr-definitions.pin.
upstream-prowlarr-definitions: ## Fetch Prowlarr/Indexers, list the definition changes since upstream/prowlarr-definitions.pin; RUN=1 runs the list's definitions at the newest commit against the mocks (TARGET=<commit>, FORMAT=json; report in .cache/upstream-definitions)
	@python3 -I scripts/definitions-triage.py triage --fetch $(if $(TARGET),--target $(TARGET)) $(if $(RUN),--run) $(if $(FORMAT),--format $(FORMAT))

upstream-prowlarr-definitions-issue: ## Open the issue of the definitions' triage when a change breaks a test, unless one is open (the workflow, GITHUB_TOKEN)
	@python3 -I scripts/definitions-triage.py issue --report $(or $(UNARR_CACHE),.cache)/upstream-definitions/report.json

# The workflow `upstream` (.github/workflows/upstream.yml; upstream/README.md, "The workflow: up to the
# draft PR"). UPSTREAM_SCHEDULED: the personalities its weekly run follows; a manual start runs any.
# The target and the event come from the environment (TARGET, EVENT) and reach the script quoted.
UPSTREAM_SCHEDULED ?= radarr sonarr prowlarr lidarr
UPSTREAM_OUT = $(or $(UNARR_CACHE),.cache)/upstream-workflow
UPSTREAM_WORK = $(or $(UNARR_CACHE),.cache)/bump
UPSTREAM_WORKFLOW = python3 -I scripts/upstream-workflow.py
UPSTREAM_PLAN = plan --event "$${EVENT:-workflow_dispatch}" --target "$$TARGET" --releases $(or $(RELEASES),api) \
	--scheduled "$(UPSTREAM_SCHEDULED)"

upstream-plan-sonarr: ## What the workflow does for Sonarr: the target, the jump, nothing when no release is new or a port is open (EVENT=schedule|workflow_dispatch, TARGET=, RELEASES=); plan.json in .cache/upstream-workflow/sonarr
	@$(UPSTREAM_WORKFLOW) $(UPSTREAM_PLAN) --app sonarr --out $(UPSTREAM_OUT)/sonarr

upstream-plan-radarr: ## What the workflow does for Radarr: the target, the jump, nothing when no release is new or a port is open (EVENT=schedule|workflow_dispatch, TARGET=, RELEASES=); plan.json in .cache/upstream-workflow/radarr
	@$(UPSTREAM_WORKFLOW) $(UPSTREAM_PLAN) --app radarr --out $(UPSTREAM_OUT)/radarr

upstream-announce-sonarr: ## Open the issue "Sonarr <version> is out" of the plan's new major, unless it is open (the workflow, GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) announce --app sonarr --plan $(UPSTREAM_OUT)/sonarr/plan.json

upstream-announce-radarr: ## Open the issue "Radarr <version> is out" of the plan's new major, unless it is open (the workflow, GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) announce --app radarr --plan $(UPSTREAM_OUT)/radarr/plan.json

upstream-plan-prowlarr: ## What the workflow does for Prowlarr: the target, the jump, nothing when no release is new or a port is open (EVENT=schedule|workflow_dispatch, TARGET=, RELEASES=); plan.json in .cache/upstream-workflow/prowlarr
	@$(UPSTREAM_WORKFLOW) $(UPSTREAM_PLAN) --app prowlarr --out $(UPSTREAM_OUT)/prowlarr

upstream-announce-prowlarr: ## Open the issue "Prowlarr <version> is out" of the plan's new major, unless it is open (the workflow, GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) announce --app prowlarr --plan $(UPSTREAM_OUT)/prowlarr/plan.json

upstream-assemble-sonarr: ## The bump's work directory from the workflow's artifacts: the fetched files over the recorded ones, and the checked test results when there are
	@$(UPSTREAM_WORKFLOW) assemble --trusted $(UPSTREAM_OUT)/sonarr/fetched --untrusted $(UPSTREAM_OUT)/sonarr/recorded --work $(UPSTREAM_WORK)/sonarr \
		$(if $(wildcard $(UPSTREAM_OUT)/sonarr/tested),--tested $(UPSTREAM_OUT)/sonarr/tested)

upstream-apply-sonarr: ## The bump of Sonarr applied in the workflow's job that writes; the extracted new original removed at once, never run there
	@$(MAKE) --no-print-directory bump-sonarr STEPS=apply
	rm -rf $(or $(UNARR_CACHE),.cache/sonarr)/Sonarr

upstream-assemble-radarr: ## The bump's work directory from the workflow's artifacts: the fetched files over the recorded ones, and the checked test results when there are
	@$(UPSTREAM_WORKFLOW) assemble --trusted $(UPSTREAM_OUT)/radarr/fetched --untrusted $(UPSTREAM_OUT)/radarr/recorded --work $(UPSTREAM_WORK)/radarr \
		$(if $(wildcard $(UPSTREAM_OUT)/radarr/tested),--tested $(UPSTREAM_OUT)/radarr/tested)

upstream-apply-radarr: ## The bump of Radarr applied in the workflow's job that writes; the extracted new original removed at once, never run there
	@$(MAKE) --no-print-directory bump-radarr STEPS=apply
	rm -rf $(or $(UNARR_CACHE),.cache/radarr)/Radarr

upstream-pr-sonarr: ## Commit the applied bump of Sonarr, push sonarr/upstream-<target>, open the draft PR (the workflow, UPSTREAM_TOKEN or GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) pr --app sonarr --plan $(UPSTREAM_OUT)/sonarr/plan.json --work $(UPSTREAM_WORK)/sonarr --base "$${BASE:-main}"

upstream-pr-radarr: ## Commit the applied bump of Radarr, push radarr/upstream-<target>, open the draft PR (the workflow, UPSTREAM_TOKEN or GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) pr --app radarr --plan $(UPSTREAM_OUT)/radarr/plan.json --work $(UPSTREAM_WORK)/radarr --base "$${BASE:-main}"

upstream-assemble-prowlarr: ## The bump's work directory from the workflow's artifacts: the fetched files over the recorded ones, and the checked test results when there are
	@$(UPSTREAM_WORKFLOW) assemble --trusted $(UPSTREAM_OUT)/prowlarr/fetched --untrusted $(UPSTREAM_OUT)/prowlarr/recorded --work $(UPSTREAM_WORK)/prowlarr \
		$(if $(wildcard $(UPSTREAM_OUT)/prowlarr/tested),--tested $(UPSTREAM_OUT)/prowlarr/tested)

upstream-apply-prowlarr: ## The bump of Prowlarr applied in the workflow's job that writes; the extracted new original removed at once, never run there
	@$(MAKE) --no-print-directory bump-prowlarr STEPS=apply
	rm -rf $(or $(UNARR_CACHE),.cache/prowlarr)/Prowlarr

upstream-pr-prowlarr: ## Commit the applied bump of Prowlarr, push prowlarr/upstream-<target>, open the draft PR (the workflow, UPSTREAM_TOKEN or GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) pr --app prowlarr --plan $(UPSTREAM_OUT)/prowlarr/plan.json --work $(UPSTREAM_WORK)/prowlarr --base "$${BASE:-main}"

upstream-plan-lidarr: ## What the workflow does for Lidarr: the target, the jump, nothing when no release is new or a port is open (EVENT=schedule|workflow_dispatch, TARGET=, RELEASES=); plan.json in .cache/upstream-workflow/lidarr
	@$(UPSTREAM_WORKFLOW) $(UPSTREAM_PLAN) --app lidarr --out $(UPSTREAM_OUT)/lidarr

upstream-announce-lidarr: ## Open the issue "Lidarr <version> is out" of the plan's new major, unless it is open (the workflow, GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) announce --app lidarr --plan $(UPSTREAM_OUT)/lidarr/plan.json

upstream-assemble-lidarr: ## The bump's work directory from the workflow's artifacts: the fetched files over the recorded ones, and the checked test results when there are
	@$(UPSTREAM_WORKFLOW) assemble --trusted $(UPSTREAM_OUT)/lidarr/fetched --untrusted $(UPSTREAM_OUT)/lidarr/recorded --work $(UPSTREAM_WORK)/lidarr \
		$(if $(wildcard $(UPSTREAM_OUT)/lidarr/tested),--tested $(UPSTREAM_OUT)/lidarr/tested)

upstream-apply-lidarr: ## The bump of Lidarr applied in the workflow's job that writes; the extracted new original removed at once, never run there
	@$(MAKE) --no-print-directory bump-lidarr STEPS=apply
	rm -rf $(or $(UNARR_CACHE),.cache/lidarr)/Lidarr

upstream-pr-lidarr: ## Commit the applied bump of Lidarr, push lidarr/upstream-<target>, open the draft PR (the workflow, UPSTREAM_TOKEN or GITHUB_TOKEN)
	@$(UPSTREAM_WORKFLOW) pr --app lidarr --plan $(UPSTREAM_OUT)/lidarr/plan.json --work $(UPSTREAM_WORK)/lidarr --base "$${BASE:-main}"

# The definitions' pin moves by itself after a triage that passed (scripts/definitions-bump.py):
# the pinned original records again with the new copy, in the release chain's jobs (APP=prowlarr-definitions).
DEFINITIONS_BUMP = python3 -I scripts/definitions-bump.py

upstream-plan-prowlarr-definitions: ## What the workflow does with the definitions' pin after the triage: failed, untested, none, open, branch or bump (GITHUB_TOKEN); plan.json in .cache/upstream-workflow/prowlarr-definitions
	@$(DEFINITIONS_BUMP) plan --report $(or $(UNARR_CACHE),.cache)/upstream-definitions/report.json --out $(UPSTREAM_OUT)/prowlarr-definitions

bump-prowlarr-definitions: ## Move upstream/prowlarr-definitions.pin to the target of a triage that passed (make upstream-prowlarr-definitions RUN=1 first) and record again the goldens the new copy changes; summary in .cache/bump/prowlarr-definitions (STEPS=fetch,record,apply,test,summary, LISTS=)
	@$(DEFINITIONS_BUMP) bump $(if $(STEPS),--steps $(STEPS)) $(if $(LISTS),--lists $(LISTS))

upstream-assemble-prowlarr-definitions: ## The definitions bump's work directory from the workflow's artifacts: the fetched files over the recorded ones, and the checked test results when there are
	@$(UPSTREAM_WORKFLOW) assemble --trusted $(UPSTREAM_OUT)/prowlarr-definitions/fetched --untrusted $(UPSTREAM_OUT)/prowlarr-definitions/recorded --work $(UPSTREAM_WORK)/prowlarr-definitions \
		$(if $(wildcard $(UPSTREAM_OUT)/prowlarr-definitions/tested),--tested $(UPSTREAM_OUT)/prowlarr-definitions/tested)

upstream-apply-prowlarr-definitions: ## The definitions bump applied in the workflow's job that writes (it runs no original)
	@$(MAKE) --no-print-directory bump-prowlarr-definitions STEPS=apply

upstream-pr-prowlarr-definitions: ## Commit the applied move of the definitions, push prowlarr/definitions-<commit>, open the draft PR (the workflow, UPSTREAM_TOKEN or GITHUB_TOKEN)
	@$(DEFINITIONS_BUMP) pr --work $(UPSTREAM_WORK)/prowlarr-definitions --base "$${BASE:-main}"

bazarr: ## Replay Bazarr's requests against a running unarrd (UNARR_URL, UNARR_API_KEY)
	@python3 -I scripts/bazarr-replay.py --base-url $(UNARR_URL) --api-key $(UNARR_API_KEY)

bazarr-radarr: ## Replay Bazarr's movie requests against a running unarrd (RADARR_URL, UNARR_API_KEY)
	@python3 -I scripts/bazarr-replay.py --app radarr --base-url $(RADARR_URL) --api-key $(UNARR_API_KEY)

prowlarr-sync: ## Replay Prowlarr's indexer sync against a running unarrd, with the mock indexer (UNARR_URL, UNARR_API_KEY)
	@python3 -I scripts/prowlarr-replay.py --base-url $(UNARR_URL) --api-key $(UNARR_API_KEY) --mock

prowlarr-sync-radarr: ## Replay Prowlarr's indexer sync into Radarr against a running unarrd, with the mock indexer (RADARR_URL, UNARR_API_KEY)
	@python3 -I scripts/prowlarr-replay.py --app radarr --base-url $(RADARR_URL) --api-key $(UNARR_API_KEY) --mock

recyclarr: ## Replay the recorded Recyclarr sync into Sonarr (tests/fixtures/recyclarr) against a running unarrd on a fresh fixture (UNARR_URL, UNARR_API_KEY)
	@python3 -I scripts/recyclarr-replay.py --base-url $(UNARR_URL) --api-key $(UNARR_API_KEY)

recyclarr-radarr: ## Replay the recorded Recyclarr sync into Radarr against a running unarrd on a fresh fixture (RADARR_URL, UNARR_API_KEY)
	@python3 -I scripts/recyclarr-replay.py --app radarr --base-url $(RADARR_URL) --api-key $(UNARR_API_KEY)

http-audit: ## Compare status and headers of the original and of unarrd, both running on one fixture (ORIGINAL_URL, AUDIT_APP=radarr|sonarr|prowlarr|lidarr, RADARR_URL, UNARR_URL, PROWLARR_URL or LIDARR_URL, REQUESTS)
	@test -n "$(ORIGINAL_URL)" || { echo "usage: make http-audit ORIGINAL_URL=http://127.0.0.1:7880 [AUDIT_APP=sonarr|prowlarr] [RADARR_URL=...|UNARR_URL=...|PROWLARR_URL=...] [REQUESTS=...]"; exit 2; }
	@python3 -I scripts/http-audit.py --app $(AUDIT_APP) --original $(ORIGINAL_URL) --unarr $(AUDIT_URL) --requests $(AUDIT_REQUESTS)

anonymize: ## Anonymised copy of a Sonarr, Radarr, Prowlarr or Lidarr backup zip or config dir (FROM=..., APP=sonarr, OUT=.cache/anonymized)
	@test -n "$(FROM)" || { echo "usage: make anonymize FROM=backup.zip [APP=radarr|prowlarr|lidarr] [OUT=dir]"; exit 2; }
	@python3 scripts/arr-anonymize.py --app $(APP) --from "$(FROM)" --out "$(OUT)"

check-name: ## Check a project name on crates.io, PyPI, npm, Docker Hub, brew, AUR, Repology, domains, GitHub (NAME=foo)
	@scripts/check-name.sh $(NAME)

# The workflows that follow upstream (issue #9): .github/workflows/upstream-checks.yml
# upstream-port.yml and upstream-loop.yml call these. Their values come from the environment
# and are read by the shell ($$NAME), never expanded by make: a workflow input is data.
.PHONY: upstream-checks-plan upstream-checks-prepare upstream-checks-run upstream-checks-apply upstream-port-plan upstream-main-protected \
	upstream-loop-ready upstream-loop-next

upstream-main-protected: ## Refuse unless a ruleset on main restricts its updates to a bypass list the token GH_TOKEN is not in (GITHUB_REPOSITORY)
	@python3 -I scripts/upstream-checks.py main-protected

upstream-checks-plan: ## The port's PR and the checks asked for, as a job's outputs (PR_JSON from gh pr view, PR, RECORDINGS, HTTP_AUDIT, COMPARE, REPLAYS, OLD_PIN_REQUEST, OLD_PIN_WAIT)
	@python3 -I scripts/upstream-checks.py plan --pr-json "$$PR_JSON" --pr "$$PR" --repository "$$GITHUB_REPOSITORY" \
		--recordings "$$RECORDINGS" --http-audit "$$HTTP_AUDIT" --compare "$${COMPARE:-none}" --replays "$$REPLAYS" \
		--old-pin-request "$$OLD_PIN_REQUEST" --old-pin-wait "$${OLD_PIN_WAIT:-0}"

upstream-checks-prepare: ## What the checks need from the network (Recyclarr, TRaSH-Guides, main and its pin), before upstream-checks-run goes without it (WORK, CHECK_APP, CHECKS, CHECKS_OUT)
	@python3 -I scripts/upstream-checks.py prepare --repo "$${WORK:-.}" --app "$$CHECK_APP" --checks "$$CHECKS" \
		--out "$${CHECKS_OUT:-.cache/upstream-checks/out}"

upstream-checks-run: ## Run the checks that need the original, on the checkout WORK (default this one; CHECK_APP, CHECKS from upstream-checks-plan, CHECKS_OUT; needs make ui and make build there)
	@python3 -I scripts/upstream-checks.py run --repo "$${WORK:-.}" --app "$$CHECK_APP" --checks "$$CHECKS" \
		--out "$${CHECKS_OUT:-.cache/upstream-checks/out}"

upstream-checks-apply: ## Check the checks' artifact, commit what may be committed in WORK, write the PR comment (CHECK_APP, ARTIFACT, WORK, PR, HEAD_SHA, COMMENT, RUN_URL)
	@python3 -I scripts/upstream-checks.py apply --artifact "$$ARTIFACT" --repo "$$WORK" --app "$$CHECK_APP" \
		--pr "$$PR" --head "$$HEAD_SHA" --comment "$$COMMENT" --run-url "$$RUN_URL"

upstream-port-plan: ## The port's draft PR, the run's limits and the agent's prompt, as a job's outputs (PR_JSON, PR, HELPER, ROUND, HAS_KEY, GITHUB_OUTPUT)
	@python3 -I scripts/upstream-port.py plan --pr-json "$$PR_JSON" --pr "$$PR" --repository "$$GITHUB_REPOSITORY" \
		--helper "$$HELPER" --round "$${ROUND:-1}" $${GITHUB_OUTPUT:+--github-output "$$GITHUB_OUTPUT"}

# .github/workflows/upstream-loop.yml: the agent and the checks on one PR, in rounds.
upstream-loop-ready: ## Whether the port's agent may start on the PR: a draft, ANTHROPIC_API_KEY set, main protected; green with the reason when not (PR_JSON, PR, HAS_KEY, GH_TOKEN, GITHUB_OUTPUT)
	@python3 -I scripts/upstream-port.py ready --pr-json "$$PR_JSON" --pr "$$PR" --repository "$$GITHUB_REPOSITORY" \
		$${GITHUB_OUTPUT:+--github-output "$$GITHUB_OUTPUT"}

upstream-loop-next: ## What follows run ROUND of the agent, from the block upstream-next of the PR's body: port, checks or stop (PR_JSON, PR, ROUND, PORT_RESULT, CHECKED, GITHUB_OUTPUT)
	@python3 -I scripts/upstream-port.py next --pr-json "$$PR_JSON" --pr "$$PR" --repository "$$GITHUB_REPOSITORY" \
		--round "$$ROUND" --port-result "$$PORT_RESULT" --checked "$$CHECKED" $${GITHUB_OUTPUT:+--github-output "$$GITHUB_OUTPUT"}
