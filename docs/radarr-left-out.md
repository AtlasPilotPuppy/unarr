# Radarr 7.0.3.10918: what Unarr leaves out by decision

What the original Radarr 7.0.3.10918 does and Unarr, as Radarr, does not,
where the gap is a recorded decision: out of scope, deliberate, deferred,
or ported as a surface only. It is a map for deciding what to take up
later, not a plan: each entry says how Unarr behaves instead and where the
decision is written. Defects are not here: they are issues of their own.

Gathered on 2026-11-29 (issue #49) from `docs/DESIGN.md`,
`docs/audit/*.md`, `docs/phase-4-radarr.md`, `upstream/radarr-log.csv`, the
recorded provider schemas and the code; the route audit was run on the
`v7.0.3.10918` source. Checked again against `main` on 2026-12-08, when
this page replaced the issue. "§" is a section of `docs/DESIGN.md`.

An entry marked **Still being considered** is open to be taken up; the
others are settled as written.

## Server and security

- **OIDC sign-in** (new in Radarr 7) is not supported. Its five settings
  are answered and stored; choosing OIDC is refused with a validation
  error, and a `config.xml` that names it stops the start with a message.
  Left for the future by the maintainer's decision of 1 December 2026, and
  taken up only if it is needed: a reverse proxy with its own sign-in can
  guard the UI instead. The design is in [OIDC sign-in, if it is taken
  up](#oidc-sign-in-if-it-is-taken-up) below (from #30).
  **Still being considered**, on that condition.
- **HTTPS** is not served. `EnableSsl`, `SslPort`, `SslCertPath`,
  `SslCertPassword` and Radarr 7's `SslKeyPath` are stored and validated,
  without effect; with `EnableSsl` on, the start warns to put a reverse
  proxy in front. Out of scope: `docs/phase-4-radarr.md`,
  `docs/audit/2-http.md` row 1.37. A reverse proxy terminates TLS.
- **SignalR over server-sent events and long polling** is not served:
  WebSockets only, though the negotiation still lists the three
  transports. Deliberate: §21.4.
- **Swagger / OpenAPI** is not served. Out of scope:
  `docs/audit/2-http.md` row 1.36.

Behaviour that differs by decision, not missing: the request body is
limited to 64 MiB (`docs/audit/7-triage.md` row 1.29); allowed hosts and
trusted networks apply when saved, not at restart (§21.9).

## Settings stored without effect

- **Interface language** (`UILanguage`): English only, the server's
  messages included. Deliberate: §21.7.
- **Script import** (`UseScriptImport`, `ScriptImportPath`): Unarr imports
  its own way; a health check (`ScriptImportCheck`) warns while it is on.
  Deliberate: §21.3.
- **Updates.** The branch is stored; automatic update and the update
  mechanism are fixed; `GET /update` lists the running release alone;
  there is no `UpdateCheck`; the update log is always empty. Out of scope:
  `docs/audit/1-settings.md`, §18. The image is updated by its tag.
- **PostgreSQL** and **Syslog**: SQLite only, no syslog. Out of scope:
  `docs/audit/1-settings.md`.
- **Log size and archives** are fixed at 1 MB and 50 archives (§14,
  "Logs"). There is no log database: `GET /log` is an in-memory buffer.
- **Analytics** and **launch browser** are stored, always off or unused
  (§11).

## Providers

Out of scope for the Radarr phase (`docs/phase-4-radarr.md`; §19). An
enabled provider of a kind Unarr does not drive fails its test at save
("Unarr does not drive … yet"); one imported or stored disabled is kept and
skipped without a health message. Import lists behave as described below.

- **Indexers**: Newznab and Torznab are driven. Not driven: FileList,
  HDBits, IPTorrents, Nyaa, PassThePopcorn, TorrentPotato, Torrent RSS.
  Prowlarr pushes only the two that are driven.
- **Download clients**: SABnzbd, NZBGet, qBittorrent and Transmission are
  driven. Not driven: Aria2, Deluge, Flood, Hadouken, NzbVortex,
  Pneumatic, RQBit, rTorrent, the two Blackholes, the two Download
  Stations, Freebox, uTorrent, Vuze.
- **Connections**: Discord, Webhook, Plex Media Server, Telegram,
  Emby/Jellyfin and, since #205, Custom Script are driven. Not driven (20):
  Apprise, Email, Gotify, Join, Mailgun, Notifiarr, Ntfy, Prowl, Pushbullet,
  Pushcut, Pushover, Pushsafer, SendGrid, Signal, Simplepush, Slack, Synology
  Indexer, Trakt, Twitter, Kodi. Radarr 7's Ntfy headers are a surface
  only.
- **Import lists**: IMDb lists (`IMDbListImport`), Simkl's user
  watchlist (`SimklUserImport`, since #56; §18) and the six TMDb lists
  (Company, Keyword, List, Person, Popular, User, since #179) are fetched
  (`crates/unarr-core/src/movies/importlists.rs`, `movies/tmdb.rs`). Not
  fetched (12): CouchPotato, Plex watchlist, Plex RSS, RSS, Radarr,
  Radarr list, StevenLu (both), the four Trakt lists (Radarr 7's Smart
  List a surface only). These are saved, pass their test untested
  with a log warning, and are skipped at each sync with a warning. Since
  they are never fetched, they never fail, so `ImportListStatusCheck`
  (ported in #58) does not report them.
- **Metadata files**: none of Kodi, Emby, Roksbox, WDTV writes files; the
  rows can be edited and tested, and their create, delete, bulk and action
  routes are not served. Kometa is gone, as in Radarr 7.
- **Auto tagging**: rules can be created and edited, but are never applied
  to movies (§19, "Radarr, from 4d"). **Still being considered**: open in
  §19.

Custom formats: every specification type is implemented.

## Interface

- **Discover**: the recommendations, trending and popular lists are not
  fetched; the page answers as if they were off (`docs/audit/8-radarr.md`,
  "Open"; §19). **Still being considered**: open in the audit.
- Source maps are not served (§11).

## Routes

Route audit on `v7.0.3.10918`: 259 declared, 226 served, 31 missing, 3 of
Unarr's own. Per `docs/audit/8-radarr.md`, made on 6.4.4, the interface
calls none of the missing ones; that check was not repeated on 7.0.3.
The audit gives the same counts on `v7.1.2.11103` (2026-12-21, #192).

- **Id-less `DELETE`** on twenty resources: the original routes them and
  answers 404, Unarr answers 405. **Still being considered**: open in
  `docs/audit/8-radarr.md`.
- **The metadata routes** above are not served.
- `GET /movie/import`, `/movie/import/{id}` and `/movie/lookup/{id}` are not
  served: they throw `NotImplementedException` in the original.
  `GET /system/routes` and `/system/routes/duplicate` are left out
  deliberately (§14).

## Health checks Radarr 7 has and Unarr does not

- **`UpdateCheck`**: not had, as Unarr has no updater (above).
- **`SqliteVersionCheck`**: not ported. Unarr links its own SQLite, far
  newer than 3.9.0, so the condition cannot occur
  (`crates/unarr-core/src/health.rs`, module comment; #50).
- **`AppDataLocationCheck`, `IndexerJackettAllCheck`,
  `PackageGlobalMessageCheck`, `SystemTimeCheck`**: not had, recorded for
  Sonarr in `docs/audit/6-events.md`. The indexer test still refuses
  Jackett's "all" endpoint.
- **`OidcConfigurationCheck`, `PTPOldSettingsCheck`, `ReleaseBranchCheck`,
  `SlackUrlCheck`**: not had; each follows from a gap above (OIDC,
  PassThePopcorn, updates, Slack).

## Housekeeping

- The repair of profile format items and the clean-titles pass are not
  ported (`docs/audit/7-triage.md` section (c)): deliberate.

## Taken up since the list was made

These were in the list of 2026-11-29 and are no longer left out:

- **`NamingConfigCheck`**: ported for Radarr (#50); `docs/audit/8-radarr.md`
  item 11.
- **`ImportListStatusCheck`, `NotificationStatusCheck`,
  `ApiKeyValidationCheck`, `AllowedHostsCheck`**: ported for both
  personalities (#58); `docs/audit/8-radarr.md` item 12.
- **Simkl's user watchlist**: fetched for Radarr (#56);
  `docs/audit/8-radarr.md` item 13, §18.
- **The six TMDb lists**: fetched (#179), with the original's requests to
  `api.themoviedb.org`, its key and the user's sign-in at TMDb. Its test
  asks for the page count once where the original, enumerating its
  requests twice, asks twice.
- **Accept negotiation of typed routes**: Unarr, as Radarr, negotiates
  only the answers the original gives through MVC, and answers JSON
  otherwise (#41, #61).

## Not verified

How the Radarr 7 interface shows each refused provider save; whether the
interface still calls none of the missing routes on 7.0.3; whether
posting the command `ApplicationUpdate`, which gets a 500 in Unarr, does
the same on the original.

## OIDC sign-in, if it is taken up

From #30, deferred from the port of Radarr 6.4.4.10685 → 7.0.3.10918 (#28,
issue #9).

### Upstream commits

- [`5404ff78b6`](https://github.com/Radarr/Radarr/commit/5404ff78b62360f030aa72c5c53160dd3f041c80):
  OIDC authentication.
- [`e02945a4d4`](https://github.com/Radarr/Radarr/commit/e02945a4d491fdf3496fa7d617224d78d2a7548e):
  "Remember Me" for the OIDC sign-in (its forms part, `rememberMe` read as
  a boolean, is ported in #28).
- [`220db30c8b`](https://github.com/Radarr/Radarr/commit/220db30c8ba156d486f02c224ac669c10af0862e),
  UI only, arrives with the pin.

### What it does for a user

Radarr 7 adds `Oidc` to the authentication methods. With it, the UI sends
the user to an OpenID Connect provider (Authelia, Authentik, Keycloak, ...)
to sign in, and lets in only the user whose claim matches
`OidcUserIdentifier`. Sign-out also signs out of the provider when it can,
then shows `/loggedout`. A health check warns when the method is OIDC and a
setting is missing.

### Why it is deferred

Both thresholds of issue #9: a new subsystem (an authentication scheme: an
OIDC client, the discovery document, the authorization code flow with
PKCE, token validation against the provider's keys, a new cookie scheme),
and more than 400 lines of non-test code (upstream adds about 1,000 lines
for it, `AuthenticationBuilderExtensions` alone 344).

### What #28 already does (the surface)

- `config/host` answers `oidcAuthority`, `oidcClientId`,
  `oidcClientSecret` (`********` when set, `""` otherwise),
  `oidcUserIdentifier`, `oidcScopes` (`openid profile email`), for Radarr
  only, read from `config.xml` (`OidcAuthority`, ...) and the environment
  (`Radarr__Auth__OidcAuthority`, ...), and keeps them on save; the
  placeholder sent back keeps the stored secret.
- `authenticationMethod: "oidc"` is refused with a validation error on
  `AuthenticationMethod` (a wanted difference from the original, issue #9
  "Decisions").
- A `config.xml` whose `AuthenticationMethod` is `Oidc` stops the start
  with a message saying that OIDC sign-in is not supported yet and which
  methods to set instead (`crates/unarr-import/src/config_xml.rs`).

### Design sketch

- **Where.** `crates/unarr-api/src/ui.rs` (the sign-in pages and the
  cookie session) gains an `Oidc` arm; a new module
  `crates/unarr-api/src/oidc.rs` with the discovery
  (`/.well-known/openid-configuration`, cached and refreshed when the
  authority changes, as `OidcOptionsChangeTokenSource` does), the
  authorization code flow with PKCE and state/nonce cookies, the callback
  (`/signin-oidc`), token validation (JWKS, issuer, audience, expiry), and
  the sign-out (`end_session_endpoint`, then `/loggedout`).
  `unarr_core::config::AuthenticationMethod` gains `Oidc`;
  `HostConfig::oidc` exists already.
- **Routes.** `GET /login/sso?returnUrl=&rememberMe=` (redirect to `/login`
  when the method is not OIDC or a setting is missing), `GET /signin-oidc`,
  `GET /logout` (OIDC branch), `GET /loggedout` (the new `logout.html`),
  and `LoginHtmlMapper`'s OIDC button.
- **Validation** (`HostConfigController`, Radarr 7): when the method is
  `Oidc`, the authority must start with `https://` and answer a discovery
  document (`OidcAuthorityValidator`), the client id, the secret and the
  user must not be empty, the scopes must include `openid`.
- **Health.** `OidcConfigurationCheck`: a warning naming the missing
  settings.
- **Tests.** A mock provider in `unarr-mock` (discovery, JWKS, token
  endpoint) and tests of the whole flow; the validation rules one by one;
  the secret's placeholder; the health check; the redirects of
  `/login/sso`.
- **What the recordings show.** Only the five settings of `config/host`,
  already matched by #28. The flow itself needs a provider and is not in
  the goldens: a recording would need one in the fixture.
- **Rough size.** 800–1,200 lines of non-test code, a new dependency for
  JWT validation (`jsonwebtoken` or `openidconnect`).
- **Branch:** `radarr/oidc-sign-in`.
