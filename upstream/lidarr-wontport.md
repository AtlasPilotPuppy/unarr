# Lidarr: upstream changes Unarr will not port

`scripts/upstream-triage.py` reads this list, so that what is here is not
assessed again. Each entry is a list item at the start of a line whose first
element is a code span, followed by the reason:

    - `<sha>` reason: one upstream commit (7 to 40 hex digits)
    - `<path glob>` reason: an upstream feature, by the paths it lives in

A commit matches a path glob when every path it touches matches one of the
globs; `*` also crosses `/`. A commit that adds or changes a migration is
always assessed (class `schema`), even when it matches: the importer must
know every migration of the databases it reads.

Seeded from what phase 6 decided not to port (`docs/phase-6-lidarr.md`,
decisions 7 to 9 and the "Status of …" sections; `docs/audit/11-lidarr.md`,
"Open, and why"). A provider whose kind is listed here keeps its settings
and its schema, as in the earlier phases: a change to its fields still
reaches the schema goldens, which `make bump-lidarr` records again.

## Entries

- `src/NzbDrone.Core/Plugins/*` plugins (decision 9): .NET assemblies Unarr cannot load; `system/plugins` answers an empty list and an install is refused
- `src/Lidarr.Api.V1/System/Plugins/*` the plugins' routes (decision 9)
- `frontend/src/System/Plugins/*` the plugins' page; its effect arrives with the pinned tarball's web UI, as every UI change
- `src/NzbDrone.Common/Composition/Plugin*` the plugins' loader (decision 9)
- `src/NzbDrone.Core/HealthCheck/Checks/PluginCheck.cs` the plugins' health check (decision 9)
- `src/NzbDrone.Core/Indexers/Gazelle/*` a native indexer (decision 8): Unarr's Prowlarr serves the natives over Newznab and Torznab
- `src/NzbDrone.Core/Indexers/Redacted/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/Headphones/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/FileList/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/IPTorrents/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/Nyaa/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/Torrentleech/*` a native indexer (decision 8)
- `src/NzbDrone.Core/Indexers/TorrentRss/*` a native indexer (decision 8)
- `src/NzbDrone.Core/ImportLists/LastFm/*` an import list (decision 7: none implemented, the sync task does nothing)
- `src/NzbDrone.Core/ImportLists/Spotify/*` an import list (decision 7)
- `src/NzbDrone.Core/ImportLists/LidarrLists/*` an import list (decision 7)
- `src/NzbDrone.Core/ImportLists/Lidarr/*` an import list (decision 7)
- `src/NzbDrone.Core/ImportLists/HeadphonesImport/*` an import list (decision 7)
- `src/NzbDrone.Core/ImportLists/MusicBrainzSeries/*` an import list (decision 7)
- `src/NzbDrone.Core/ImportLists/Custom/*` an import list (decision 7)
- `src/NzbDrone.Core/Extras/Metadata/Consumers/*` the Kodi, WDTV and Roksbox metadata writers (decision 8: off on the NAS, settings kept)
- `src/NzbDrone.Core/Update/InstallUpdateService.cs` installing an update: a container does not update itself (audit 11, `ApplicationUpdate`); the update check is served
- `src/NzbDrone.Core/Update/UpdateVerification*.cs` installing an update (audit 11)

## Deferred, and assessed as usual

Not entries: phase 6 left these for later, so a change to them is still
assessed (it may be the time to port them). Each lives in paths shared
with what Unarr does, so no glob can name it alone.

- Extras: lyrics and other files (`Extras/Lyrics`, `Extras/Others`), and
  the extras' import (6d, optional point, not done).
- `DownloadedAlbumsScan`, the metadata server in scans that add artists
  (`AddNewArtists`, `BulkRefreshArtist`) (6d).
- Tag writing of M4A, WMA, WavPack, Ogg, Opus and APE; `WriteAudioTags =
  Sync`; the retag notification (`OnTrackRetag`) for Discord, Webhook and Plex
  (custom scripts and Emby/Jellyfin have it), and its history row (6d).
- `PUT /trackfile` and its editor's other fields; `/artist/import` (6d).
- Lidarr's custom formats beyond score 0; `RemovedArtistCheck` (6b).
- The audit's low findings left open (`docs/audit/11-lidarr.md`):
  `GET /system/routes`, an empty `search?term=`, the id-less forms,
  `CreateEmptyArtistFolders`, `DeleteEmptyFolders` after a scan, the
  covers of a deleted artist, an album deleted without its files, a
  deleted root folder's files, `OnAlbumDelete` on an artist's cascade.
