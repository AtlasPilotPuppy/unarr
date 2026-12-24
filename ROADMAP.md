# Roadmap

Where Unarr stands and what comes next. The reasoning and every decision
are in [docs/DESIGN.md](docs/DESIGN.md), section 8 for the phases.

## Goals

- **Drop-in**: same ports, same `/api/v3` and `/api/v1` surface, same API
  keys, same SignalR feed the official UIs use.
- **Import, don't migrate**: reads `sonarr.db`, `radarr.db`, `prowlarr.db`,
  `lidarr.db` and `config.xml` as they are.
- **Small**: one static binary, SQLite inside, tens of megabytes of RAM
  for all the personalities.
- **Familiar**: the look and feel of the original apps.

## Where it stands, December 2026

Sonarr, Radarr, Prowlarr and Lidarr are complete and audited against the
originals' source. Sonarr and Radarr have run in place of the originals on
the maintainer's home server since November 2026, Prowlarr since 4
December, Lidarr since 10 December, the four in one process and one
container ([#10](https://github.com/unarr-hq/unarr/issues/10),
[#12](https://github.com/unarr-hq/unarr/issues/12),
[#13](https://github.com/unarr-hq/unarr/issues/13)). The soak of #10 is over:
0.1.0 was released on 20 December 2026, 0.2.0 (Radarr's TMDb lists) and
0.2.1 (notifications as the originals send them) on 21 December, 0.3.0
(custom scripts and the full image) on 24 December ([#11](https://github.com/unarr-hq/unarr/issues/11)).

| Phase | What | Status | Work order |
|---|---|---|---|
| 1 | Sonarr, read-only: import, read endpoints, the UI, Bazarr | Done, November 2026 | [phase-1-sonarr.md](docs/phase-1-sonarr.md) |
| 2 | Acquisition: parser, decisions, Newznab and Torznab, download clients, queue | Done, November 2026 | [phase-2-acquisition.md](docs/phase-2-acquisition.md) |
| 3a | Import, rename, notify | Done, November 2026; run on the home server | [phase-3a-import.md](docs/phase-3a-import.md) |
| 3b | Metadata, series management, settings writes, Recyclarr | Done, November 2026; run on the home server | [phase-3b-library.md](docs/phase-3b-library.md) |
| 4 | Radarr, milestones 4a to 4d | Done, November 2026; run on the home server | [phase-4-radarr.md](docs/phase-4-radarr.md) |
| 5 | Prowlarr, milestones 5a to 5e ([#12](https://github.com/unarr-hq/unarr/issues/12)) | Done, December 2026; run on the home server | [phase-5-prowlarr.md](docs/phase-5-prowlarr.md) |
| 6 | Lidarr: MusicBrainz, per-track matching, fingerprints ([#13](https://github.com/unarr-hq/unarr/issues/13)) | Done, December 2026; run on the home server | [phase-6-lidarr.md](docs/phase-6-lidarr.md) |

## Next

- **The daily driver** ([#10](https://github.com/unarr-hq/unarr/issues/10)):
  the soak on the home server, the targets missed and deferred, the open
  audit rows.
- **The first release** ([#11](https://github.com/unarr-hq/unarr/issues/11)):
  versions, upgrades and the way back, the release workflow, licences,
  the repository made public, the documentation for a user.
- **Following the originals** ([#9](https://github.com/unarr-hq/unarr/issues/9)):
  the versions Unarr answers as are pinned in `upstream/` and followed
  release by release, one assessed pull request per personality.
- **Lidarr's deferred work**, assessed with each new pin:
  [upstream/lidarr-wontport.md](upstream/lidarr-wontport.md), "Deferred,
  and assessed as usual".
- **Left out by decision** for Radarr, a map for later, not a plan:
  [docs/radarr-left-out.md](docs/radarr-left-out.md).

Not phases, and not decided: doing inside Unarr what Recyclarr and
Cleanuparr do beside it today. To be weighed after the personalities.

## Where to read more

- [docs/DESIGN.md](docs/DESIGN.md): the reasoning and every decision.
- [docs/audit/README.md](docs/audit/README.md): the audits against the
  originals' source.
- [docs/originals-comparison.md](docs/originals-comparison.md): RAM, CPU
  and latency against the originals.
- [docs/releasing.md](docs/releasing.md): how a version is cut.
- [CHANGELOG.md](CHANGELOG.md): what each version promises.
