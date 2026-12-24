# Audit 2 — HTTP behaviour outside the JSON bodies: Sonarr vs Unarr

Static, read-only. Nothing was compiled or run on either side.

**Paths.** Sonarr paths are relative to `<sonarr>/src/`; `Http/` = `Sonarr.Http/`, `Host/` = `NzbDrone.Host/`. Unarr paths are relative to `crates/`; `api/` = `unarr-api/src/`.

**Evidence labels.**
- Plain statements are read directly from the cited lines.
- **[fw]** = the Sonarr (or Unarr) side depends on ASP.NET Core / Kestrel / axum / tower-http default behaviour that is *not* in the repo; I state it from knowledge of the framework, not from code I read. Treat these as needing one live check.
- **UNSURE** = I could not decide from the code.

**Status column** starts with exactly one of: `SAME`, `DIFFERENT`, `MISSING`, `OUT OF SCOPE`, `UNSURE`.

Sonarr pipeline order, for reference (`Host/Startup.cs:244-283`): ForwardedHeaders → HostFiltering → LoggingMiddleware → UsePathBase(UrlBase) → ExceptionHandler → Routing → Cors → Authentication → Authorization → ResponseCompression → VersionMiddleware → UrlBaseMiddleware → StartingUpMiddleware → CacheHeaderMiddleware → IfModifiedMiddleware → BufferingMiddleware(`/api/v3/command`) → WebSockets → [Swagger, debug only] → endpoints (`/signalr/messages` hub with policy `SignalR`, controllers).

Unarr order (`api/lib.rs:195-292`): `require_allowed_host` → `lowercase_api_path` → `put_resource_id` → [nest under URL base] → TraceLayer → three merged routers: API (`version_header` layer; `require_api_key` + `reject_put_without_id` as route layers), `open` (favicon, Content, login, logout, SignalR), `pages` (everything else, behind `ui::require_ui_auth`).

## 1. Pipeline and middleware

| # | Behaviour | Sonarr | Unarr | Who could notice | Severity |
|---|---|---|---|---|---|
| 1.1 | `X-Forwarded-For` → client address, trusted networks, unlimited hops | `Host/Startup.cs:244`; `Host/ForwardedHeadersConfigurator.cs:17-18` (XFF+Proto+Host, `ForwardLimit = null`), `:20-44` networks from `TrustedNetworks` | SAME — `api/forwarded.rs:82-100` (loopback + setting), `:136-167` (walk from the last entry) | reverse proxy | — |
| 1.2 | `X-Forwarded-Proto` → request scheme | `ForwardedHeadersConfigurator.cs:17` enables `XForwardedProto`. Scheme then feeds the cookie `Secure` flag and absolute redirect URLs **[fw]** (rows 3.4, 3.9) | MISSING — grepped `forwarded-proto`, `forwarded_proto` (case-insensitive) in `crates/`: no hit. Unarr never needs the scheme for redirects (they are relative, `api/ui.rs:498-507`), so the only effect is the missing `Secure` flag | reverse proxy, browser | low |
| 1.3 | `X-Forwarded-Host` replaces `Host` **before** host filtering | `ForwardedHeadersConfigurator.cs:17` enables `XForwardedHost`; `Startup.cs:244-245` runs forwarded headers before `UseHostFiltering`, so a trusted proxy's `X-Forwarded-Host` is what is checked against `AllowedHosts` **[fw]** | MISSING — `api/hosts.rs:114-121` reads only the `Host` header; grepped `forwarded-host`: no hit. With `AllowedHosts=tv.example.com`, a trusted proxy that sends `Host: unarr:8989` + `X-Forwarded-Host: tv.example.com` gets 400 from Unarr and 200 from Sonarr | reverse proxy (only when AllowedHosts is set and the proxy rewrites Host) | medium |
| 1.4 | Host filtering: allow-list, `*`/empty = all, loopback names + machine name always allowed, empty Host allowed, `*.domain` wildcard, port ignored, 400 otherwise | `Host/ConfigureHostFilteringOptions.cs:17,30-45` (`AllowEmptyHosts = true`, loopback + `Environment.MachineName` + `Dns.GetHostName()`); wildcard/port/400 are the middleware's **[fw]** | SAME — `api/hosts.rs:27-48` (parse), `:54-72` (match), `:114-121` (400) | reverse proxy, browser | — |
| 1.5 | `0.0.0.0` / `[::]` listed in `AllowedHosts` | `NzbDrone.Core/Configuration/AllowedHostsParser.cs:12-24` keeps every entry; no filter for bind addresses anywhere (grepped `"0.0.0.0"` in `NzbDrone.Core/Configuration`, `NzbDrone.Host`, `Sonarr.Api.V3/Config`: no hit). `AllowedHosts=0.0.0.0` therefore locks out every host but loopback/machine name | SAME — `api/hosts.rs` `AllowedHosts::parse` keeps them as Sonarr and drops them as Radarr only, as Radarr 7's `ConfigureHostFilteringOptions` does (issue #39) | — | — |
| 1.6 | Body of the 400 for a disallowed host | HostFiltering writes an HTML "Bad Request – Invalid Hostname" page **[fw]** | DIFFERENT — empty 400, `api/hosts.rs:119` | nobody | low |
| 1.7 | Request log | `Http/Middleware/LoggingMiddleware.cs:47,60,64` — `Http` logger at Trace (Req/Res with path+query, remote IP, UA), `Api` logger at Debug | DIFFERENT — `api/lib.rs:266-274` tower-http `TraceLayer`, debug span with method and path only (no query, IP, UA) | whoever reads logs | low |
| 1.8 | Auth log lines (`Auth-Failure ip … username '…'`, `Auth-Success`, `Auth-Logout`) | `Http/Authentication/AuthenticationService.cs:63-86`, logger `Auth`, failures at Warn; called from the forms login (`AuthenticationController.cs:29`) and Basic (`BasicAuthenticationHandler.cs:51`) | MISSING — grepped `Auth-Failure`, `Auth-Success` in `crates/`: no hit; `api/ui.rs:170-223` logs nothing on a failed login | fail2ban / log-based intrusion detection | medium |
| 1.9 | URL base: app served under it | `Startup.cs:247` `UsePathBase(UrlBase)`; `NzbDrone.Core/Configuration/ConfigFileProvider.cs:255-268` (trim `/`, prefix `/`, case kept) | SAME — `api/lib.rs:276-281` (`nest`), `unarr-core/src/config.rs:104-111` | reverse proxy | — |
| 1.10 | Request **outside** the URL base | `Http/Middleware/UrlBaseMiddleware.cs:20-25` — 307 to `{urlBase}{path}{query}`. It sits after auth (`Startup.cs:256-262`), so without credentials an API path gets 401 and a page under Forms gets the login redirect first **[fw]** | DIFFERENT — `api/lib.rs:280` nests the whole app; a path outside the prefix matches nothing → empty 404 **[fw: axum default]** | browser (user opens `http://host:8989/`), reverse proxy that strips the prefix | medium |
| 1.11 | URL base matched case-insensitively | `UsePathBase` compares with `OrdinalIgnoreCase` **[fw]**: `/SONARR/…` works for base `/sonarr` | DIFFERENT — axum `nest` is case-sensitive **[fw]**; no lower-casing of the prefix (`api/lib.rs:45` deliberately keeps its case) | reverse proxy / bookmarks with a different case | low |
| 1.12 | Exception handler: every handled error → JSON `{message, description}` with the mapped status | `Startup.cs:248-252`, `Http/ErrorManagement/SonarrErrorPipeline.cs:24-85`, `ErrorModel.cs:25-30` (`application/json`) | SAME — `api/error.rs:54-135` (status mapping and `application/json`; the bodies are the other audit's subject) | API clients | — |
| 1.13 | Unexpected failure inside a handler | Any exception, in any controller or mapper, is caught → 500 JSON (`SonarrErrorPipeline.cs:79-84`) | DIFFERENT — a Rust panic is not caught: grepped `CatchPanic` in `crates/`: no hit. The connection is dropped without a response **[fw: axum/hyper]**. `anyhow` errors are fine (`api/error.rs:123-134`) | browser / API client, only when Unarr has a bug | low |
| 1.14 | Case-insensitive routing, API paths | ASP.NET routing is case-insensitive **[fw]**; `Startup.cs:63` `LowercaseUrls` only affects generated URLs | SAME — `api/lib.rs:38-59` lower-cases the path from `/api/v` on (query untouched); handlers that take a name from the path compare without case (`api/routes/indexer_writes.rs:362`, `api/routes/backup.rs:219`) | Bazarr (`episodeFile`) | — |
| 1.15 | Case-insensitive routing, everything else (`/Login`, `/LOGOUT`, `/Initialize.json`, `/SignalR/messages`, `/Backup/…`, `/CONTENT/…`) | case-insensitive **[fw]** | DIFFERENT — only `/Content` and `/content` are both routed (`api/lib.rs:253-254`); the rest are exact-case axum routes (`api/lib.rs:209-256`, `api/routes/mod.rs:344-345`). A wrong-case path falls to the SPA fallback: `/Login` returns `index.html`, `/Initialize.json` 404 | nobody known (the UI emits the exact case) | low |
| 1.16 | Trailing slash | ASP.NET route matching ignores one trailing slash **[fw]**: `/api/v3/series/` = `/api/v3/series` | DIFFERENT — axum 0.8 does not **[fw]**; grepped `trim_end_matches('/')`, `NormalizePath`, `trailing` in `api/`: only `api/lib.rs:96` (PUT-by-id rewrite). `GET /api/v3/series/` → empty 404; `/login/` → `index.html` instead of the login page | API scripts that build URLs with a trailing slash | medium |
| 1.17 | CORS on the API | `Startup.cs:67-80` policy `ApiCorsPolicy` = any origin, any method, any header; applied to every `[V3ApiController]` (`Http/VersionedApiControllerAttribute.cs:8,17`); `Startup.cs:255` `UseCors`. Preflight `OPTIONS` is answered 204 without credentials **[fw]** | MISSING — grepped `cors`, `Access-Control` in `crates/**/*.rs`: no hit (`tower-http`'s `cors` feature is enabled in `Cargo.toml:30` but unused). No `Access-Control-Allow-Origin` on any response; a preflight gets 401 (no key) or 405 | browser-based third-party dashboards on another origin | medium |
| 1.18 | CORS on static content | `Http/Frontend/StaticResourceController.cs:36` `[EnableCors("AllowGet")]` on `/content/**` (`Startup.cs:75-79`: any origin, GET/OPTIONS) | MISSING — same grep as 1.17; `api/ui.rs:134-142` | another origin loading Sonarr's icons/fonts | low |
| 1.19 | Response compression | `Startup.cs:65,258` `AddResponseCompression()` with defaults: Brotli + gzip for text/plain, css, javascript, html, xml, json, wasm; off for HTTPS requests **[fw]** | MISSING — grepped `compress`, `gzip`, `brotli`, `CompressionLayer` in `crates/**/*.rs` and the Cargo manifests: no hit. The two main bundles are 1.0 MB and 1.7 MB uncompressed (`unarr-api/ui/sonarr/928-…js`, `931-…js`) | browser / mobile app on a slow link (first load, large API lists) | low |
| 1.20 | `X-Application-Version` on API responses | `Http/Middleware/VersionMiddleware.cs:23-26`: paths under `/api` (case-insensitive), value `BuildInfo.Version`. It runs after authorization (`Startup.cs:257,261`), so a 401 does not carry it **[fw]** | DIFFERENT — `api/lib.rs:179-192,202-205`: on every response of the `/api/v3` nest including 401; value `compat::emulated_version`. Not on `/api` or `/api/<other version>` (those are not in the nest, row 1.24) | nobody (Prowlarr reads it on authenticated calls, where it is the same) | low |
| 1.21 | "Starting up" answer | `Http/Middleware/StartingUpMiddleware.cs:24-35`: while `IsStarting`, 503 with `{"ErrorMessage": "Sonarr is starting up, please try again later"}` (`application/json`) for API paths, the plain text otherwise | DIFFERENT — `unarrd/src/main.rs:493-512`: the listener is bound only after `start_runtime()` has finished, so during start-up connections are refused; grepped `is_starting`, `starting up` in `api/`: no hit | reverse proxy (502 instead of 503), monitors | low |
| 1.22 | Cache headers on API responses | `Http/Middleware/CacheHeaderMiddleware.cs:20-30` + `CacheableSpecification.cs:27-35`: every non-OPTIONS API response (except paths containing `/MediaCover`) gets `Cache-Control: no-cache, no-store`, `Expires: -1`, `Pragma: no-cache` (`Http/Extensions/RequestExtensions.cs:100-106`) | MISSING — grepped `CACHE_CONTROL`, `Expires`, `pragma` in `api/`: `Cache-Control` is set only in `api/ui.rs:51,100`; API responses carry no cache header at all | caching reverse proxy (`proxy_cache`, CDN "cache everything"); browsers have no validator to cache on | low |
| 1.23 | Cache headers on `/initialize.json` (holds the API key) | `CacheableSpecification.cs:49-52` → not cacheable → `no-cache, no-store` etc. | MISSING — `api/routes/system.rs:126-144` sets only `Content-Type`. The UI adds `?t=<now>` (`frontend/src/index.ts:5-7`), so browsers refetch; a shared cache is not told to keep the key out | caching reverse proxy / CDN | medium |
| 1.24 | `/api`, `/api/v1/…`, `/api/anything-not-v3` | No controller matches; the fallback policy (`Startup.cs:186-188`, scheme `API`) still applies → 401 without a key, empty 404 with one **[fw]**. `/api` itself is `ApiInfoController` (row 2.3) | DIFFERENT — only `/api/v3` is nested (`api/lib.rs:260`); anything else under `/api` falls to `pages.fallback(ui::spa)` (`api/lib.rs:241`): `index.html` with 200 when authentication is None/External, a 302 to the login page under Forms, 401 Basic challenge under Basic | API clients that probe versions or mistype a path get HTML 200 instead of 401/404 | medium |
| 1.25 | Unknown route under `/api/v3`, **without** an API key | 401: the fallback policy applies even when no endpoint matched **[fw]** | DIFFERENT — `api/lib.rs:196-201` puts `require_api_key` in a `route_layer`, which does not cover the fallback (`api/routes/mod.rs:33,349-351`) → empty 404 without checking the key | nobody (reveals only that the route does not exist) | low |
| 1.26 | Unknown route under `/api/v3`, with a key | empty 404 **[fw]** | SAME — `api/routes/mod.rs:348-351` | API clients | — |
| 1.27 | `IfModifiedMiddleware` | `Http/Middleware/IfModifiedMiddleware.cs:25`: 304 when the request is cacheable and has a header named `IfModifiedSince` (no hyphens). No client sends that name, so it never fires | MISSING — grepped `IfModified`, `if-modified` in `api/`: no hit. Nothing to port; listed for completeness. (Unarr's cover folder is a tower-http `ServeDir`, `api/lib.rs:233`, which answers the real `If-Modified-Since` with 304 **[fw]**) | nobody | low |
| 1.28 | `BufferingMiddleware` on `/api/v3/command` | `Http/Middleware/BufferingMiddleware.cs:22-25`, `Startup.cs:266`: lets the controller read the body twice | SAME — no externally observable behaviour; Unarr reads the body once into JSON | nobody | — |
| 1.29 | Request body size limit | `Host/Bootstrap.cs:197-201` `Limits.MaxRequestBodySize = null` (unlimited) | DIFFERENT — axum's default 2 MiB limit applies to every `Json`/`Form` extractor **[fw]**; raised only for the backup upload (`api/routes/mod.rs:333`); `api/lib.rs:125-128,153` caps every by-id `PUT` at 2 MiB → 413. Since raised: the API takes 64 MiB (`API_BODY_LIMIT`, `api/lib.rs:244`, applied at `:298` and to the by-id `PUT` at `:203`) | UI or client sending a large body (bulk series import, large editor/manual-import payloads) | medium |
| 1.30 | `ReturnHttpNotAcceptable` | `Startup.cs:85`: an `Accept` that excludes JSON → 406 **[fw]** | MISSING — grepped `NOT_ACCEPTABLE`, `ACCEPT` in `api/`: no hit; JSON is always returned | nobody | low |
| 1.31 | `Content-Type` of JSON API responses | MVC's System.Text.Json formatter writes `application/json; charset=utf-8` **[fw]** | DIFFERENT — axum `Json` writes `application/json` **[fw]** (all handlers return `axum::Json`, e.g. `api/routes/system.rs:58`) | nobody known | low |
| 1.32 | `HEAD` | Only `/ping` declares `[HttpHead]` (`Http/Ping/PingController.cs:25`); other GET-only actions answer 405 to HEAD **[fw]** | DIFFERENT — axum's `get()` also answers HEAD with the headers and no body **[fw]** (every route in `api/lib.rs:209-256`, `api/routes/mod.rs`) | nobody (Unarr is more permissive) | low |
| 1.33 | Wrong method on an existing route | 405 with `Allow` **[fw]** | SAME — axum method routers do the same **[fw]** | API clients | — |
| 1.34 | `Server` response header | Kestrel adds `Server: Kestrel` (not disabled in `Host/Bootstrap.cs:187-201`) **[fw]** | DIFFERENT — hyper adds none **[fw]** | nobody | low |
| 1.35 | Settings applied without restart | API key, `AuthenticationRequired` and the UI policy's method are read live (`Http/Authentication/UiAuthorizationHandler.cs:50-53`, `UiAuthorizationPolicyProvider.cs:31`); URL base, allowed hosts, trusted networks, cookie name and the generated HTML are fixed at start (`Startup.cs:247,262`, `HtmlMapperBase.cs:48-51`) | UNSURE — `api/state.rs:318-325` swaps the whole `Settings` on a host-config save, so allowed hosts / trusted networks / auth change at once, while the URL-base nest is built once (`api/lib.rs:276-281`). I did not trace which fields `set_settings` callers actually change | admin changing host settings | low |
| 1.36 | Swagger / OpenAPI | `Startup.cs:95-162,271-277` (debug builds only) | OUT OF SCOPE | — | — |
| 1.37 | HTTPS | `Host/Bootstrap.cs:187-196` | OUT OF SCOPE — `unarrd/src/main.rs:377-382` warns that `EnableSsl` is ignored | — | — |

## 2. Endpoints that exist only outside the JSON API

| # | Behaviour | Sonarr | Unarr | Who could notice | Severity |
|---|---|---|---|---|---|
| 2.1 | `GET`/`HEAD /ping` — anonymous health probe | `Http/Ping/PingController.cs:23-45`: `[AllowAnonymous]`, JSON `{"status":"OK"}` 200, or `{"status":"Error"}` 500 when the config table cannot be read (cached 5 s) | MISSING — grepped `"/ping`, `ping\b` in `api/`: only SignalR's ping frame. `/ping` falls to `ui::spa` behind the UI guard (`api/lib.rs:241-247`): `index.html` 200 (auth None), 302 to login (Forms), 401 (Basic) | container health checks, Uptime Kuma-style monitors, reverse-proxy health probes, apps that test connectivity with `/ping` | high |
| 2.2 | `GET /feed/v3/calendar/sonarr.ics` — iCal feed | `Sonarr.Api.V3/Calendar/CalendarFeedController.cs:16,30-103`: `text/calendar`, query `pastDays`, `futureDays`, `tags`, `unmonitored`, `premieresOnly`, `asAllDay`; API key required through the fallback policy (`apikey=` in the query). `StaticResourceController.cs:45` excludes `feed/` from the SPA route | MISSING — grepped `\.ics`, `text/calendar`, `feed` in `crates/unarr-api/src`: no hit. The path contains a dot, so `ui::spa` answers 404 (`api/ui.rs:122-126`), or the login redirect first under Forms | calendar apps subscribed to the feed (the UI's "iCal Link" button builds this URL) | high |
| 2.3 | `GET /api` — API info | `Http/ApiInfoController.cs:8-17`: `{"current":"v3","deprecated":[]}`; API key required (no `[AllowAnonymous]`) | MISSING — grepped `/api"` in `api/`: no route; served as `index.html` (row 1.24) | clients that discover the API version | low |
| 2.4 | `GET /api/v3/mediacover/{seriesId}/{file}` — covers with the API key | `Sonarr.Api.V3/MediaCovers/MediaCoverController.cs:28-47`: jpg/png/gif, same resized→full fallback, 404 otherwise; cacheable (`CacheableSpecification.cs:29-32`) | MISSING — grepped `mediacover` (case-insensitive) in `api/routes/mod.rs` and `api/lib.rs`: only the cookie-guarded `/MediaCover` and `/MediaCoverProxy` (`api/lib.rs:215,230`) → empty 404 from the API fallback | mobile apps and dashboards that load posters with the API key (they have no session cookie) | high |
| 2.5 | `GET /initialize.json` | `Http/Frontend/InitializeJsonController.cs:11,33-37`: UI policy, `application/json`; keys apiRoot, apiKey, release, version, instanceName, theme, branch, analytics, userHash, urlBase, isProduction (`:46-59`) | SAME — `api/lib.rs:210-213` (behind the UI guard), `api/routes/system.rs:126-144` (same keys, `application/json`). `analytics` is always `false` by design (`:138-139`). Cache headers: row 1.23 | browser | — |
| 2.6 | `GET /logfile/{name}.txt` | `Http/Frontend/Mappers/LogFileMapper.cs:21-32`: file name only, from the log folder, `text/plain; charset=utf-8` (`StaticResourceMapperBase.cs:59-62`), UI policy | SAME — `api/lib.rs:222-225`, `api/routes/backup.rs:234-239` (only listed `.txt` files, same content type) | browser (Download link) | — |
| 2.7 | `GET /updatelogfile/{name}.txt` | `Http/Frontend/Mappers/UpdateLogFileMapper.cs` | OUT OF SCOPE (update mechanism) — `api/routes/backup.rs:242-244` always 404 | — | — |
| 2.8 | `GET /backup/{type}/{name}.zip` | `Http/Frontend/Mappers/BackupFileMapper.cs:20-30` + `NzbDrone.Core/Backup/BackupService.cs:42` (name must match the backup regex); UI policy; content type from the extension (`application/x-zip-compressed` **[fw]**), no `Content-Disposition` | DIFFERENT — `api/routes/backup.rs:126-150`: only a listed backup; `Content-Type: application/zip` and `Content-Disposition: attachment; filename="…"` | browser (the file downloads either way) | low |
| 2.9 | `GET /MediaCoverProxy/{hash}/{file}` | `Http/Frontend/Mappers/MediaCoverProxyMapper.cs:13,36-53`: 404 unless the file name ends in jpg/png/gif; content type from the **file name**; unknown hash → exception → 500 JSON (`NzbDrone.Core/MediaCover/MediaCoverProxy.cs:62-69`; I did not read `GetUrl`, so the exact 500 body is UNSURE) | DIFFERENT — `api/routes/series_writes.rs:57-84`: any file name accepted; content type from the **remote URL** (`.png` → png, anything else, gif included, → `image/jpeg`); unknown hash → 500 JSON | browser on the Add Series page (a GIF poster is labelled JPEG; browsers sniff images) | low |
| 2.10 | `POST /signalr/messages/negotiate`, WebSocket `/signalr/messages` | `Startup.cs:281` hub with policy `SignalR`; `NzbDrone.SignalR/MessageHub.cs:41-58` sends `version` on connect | SAME — `api/routes/mod.rs:342-346`, `api/routes/signalr.rs:77-103,147-159`; keep-alive ping every 15 s (`:161`) matches the framework default **[fw]** | browser | — |
| 2.11 | SignalR fallback transports (Server-Sent Events, long polling) | The hub serves all three transports **[fw]** | DIFFERENT — `api/routes/signalr.rs:84-88` advertises all three, but only the WebSocket upgrade is implemented (`:93-103`; module comment `:1-4`). A client that cannot upgrade gets a rejection on `GET /signalr/messages` and 405 on the long-polling `POST` | browser behind a reverse proxy that does not pass WebSocket upgrades: no live updates, reconnect loop | medium |
| 2.12 | SignalR negotiate version | A client asking `negotiateVersion=1` gets version 1 with a `connectionToken` **[fw]** | DIFFERENT — always `negotiateVersion: 0` with a `connectionId` (`api/routes/signalr.rs:81-83`); the JS client accepts either | nobody | low |
| 2.13 | `version` message on connect | `MessageHub.cs:57` sends it to **all** clients | DIFFERENT — only to the new connection (`api/routes/signalr.rs:151-159`) | nobody | low |

## 3. Authentication

| # | Behaviour | Sonarr | Unarr | Who could notice | Severity |
|---|---|---|---|---|---|
| 3.1 | API key: `apikey` query first (name case-insensitive), then `X-Api-Key`; wrong/missing → empty 401 | `Http/Authentication/ApiKeyAuthenticationHandler.cs:38-52,82-86`; `AuthenticationBuilderExtensions.cs:59-63`; fallback policy `Startup.cs:186-188` | SAME — `api/auth.rs:13-26` (a present query key wins even when wrong, as in Sonarr), `:74-80` | every API client | — |
| 3.2 | API key as `Authorization: Bearer <key>` | `ApiKeyAuthenticationHandler.cs:52` (third choice, for both the `API` and `SignalR` schemes) | MISSING — grepped `bearer` (case-insensitive) in `unarr-api`, `unarrd`: no hit; `api/auth.rs:13-26`, `api/routes/signalr.rs:59-67` | clients that send the key as a bearer token (non-browser SignalR clients do this by default) | medium |
| 3.3 | SignalR policy: `access_token` query, then `X-Api-Key` | `AuthenticationBuilderExtensions.cs:64-68`; `Startup.cs:179-183,281`. `frontend/src/Components/SignalRConnector.js:108` sends `access_token` | SAME — `api/routes/signalr.rs:59-67` (also accepts `apikey=`, which Sonarr does not) | browser | — |
| 3.4 | Session cookie attributes | `AuthenticationBuilderExtensions.cs:46` name `{InstanceName}Auth`; the rest are cookie-auth defaults **[fw]**: `HttpOnly`, `SameSite=Lax`, `Secure` when the request is HTTPS (including via a trusted `X-Forwarded-Proto`), `Path` = the path base (`/sonarr`) or `/` | DIFFERENT — `api/ui.rs:291-296`: `HttpOnly; SameSite=Lax` the same; **never `Secure`**; `Path={url_base}/`, i.e. `/sonarr/` rather than `/sonarr`. A browser does not send a `/sonarr/` cookie to `/sonarr` (no trailing slash), so that URL shows the login page to a logged-in user | browser behind a TLS proxy (cookie also sent over plain HTTP); browser with a URL base | medium |
| 3.5 | Cookie name with non-ASCII instance name | `AuthenticationBuilderExtensions.cs:42-46`: diacritics removed first (`é` → `e`), then non-alphanumerics stripped | DIFFERENT — `api/state.rs:262-271`: non-ASCII-alphanumerics are dropped (`é` disappears) | nobody (a session does not carry over between the two programs anyway: different signing) | low |
| 3.6 | Session lifetime | `AuthenticationBuilderExtensions.cs:49-50`: 7 days, **sliding** (renewed on use **[fw]**), whether or not "Remember Me" is ticked; `AuthenticationController.cs:43-46` "Remember Me" only decides session-cookie vs persistent | DIFFERENT — `api/ui.rs:286-301`: 1 day without "Remember Me", 7 days with it, fixed from login; `cookie_valid` (`:303-327`) never reissues. A user who opens the UI daily is asked to log in again every 7 days (every day without the box); in Sonarr never | browser | medium |
| 3.7 | Forms login: credentials check, "Remember Me" = `on`, failure → `…/login?returnUrl=…&loginFailed=true`, success → `returnUrl` if local else `{urlBase}/`, URL base prefixed when missing | `Http/Authentication/AuthenticationController.cs:26-61`; user name lower-cased (`NzbDrone.Core/Authentication/UserService.cs:90`) | SAME — `api/ui.rs:170-223` (lower-case name `:176`; local-URL test `:207-210` is at least as strict as `Url.IsLocalUrl` **[fw]**) | browser | — |
| 3.8 | Forms login when `AuthenticationMethod` is None | `AuthenticationService.cs:31-34` always fails | DIFFERENT — `api/ui.rs:170-223` does not look at the method; a correct password sets a cookie nobody checks | nobody | low |
| 3.9 | Unauthenticated page request under Forms | Cookie challenge: 302 to an **absolute** URL `scheme://host{base}/login?returnUrl=<encoded base+path+query>` **[fw]**; a request with `X-Requested-With: XMLHttpRequest` gets 401 instead **[fw]** (`AuthenticationBuilderExtensions.cs:47-51`) | DIFFERENT — `api/ui.rs:436-447`: always 302, **relative** `Location: {base}/login?returnUrl=<path+query without the base>` (the base is put back at login, `:213-217`). Works behind any proxy; no 401 variant | nobody known (the UI's own XHR calls use the API key, not the cookie) | low |
| 3.10 | Logout | `AuthenticationController.cs:63-69`: cookie cleared, redirect to `{urlBase}/` | SAME — `api/ui.rs:225-236` | browser | — |
| 3.11 | Basic authentication | `Http/Authentication/BasicAuthenticationHandler.cs:30-77`: 401 + `WWW-Authenticate: Basic realm="Sonarr"` | DIFFERENT — `api/ui.rs:332-364,431-435`: same flow, realm is `"Unarr"` (browsers key saved Basic credentials on the realm) | browser | low |
| 3.12 | Methods None and External: pages open to everyone | `AuthenticationBuilderExtensions.cs:26-34,55-56`, `NoAuthenticationHandler.cs:22-34` | SAME — `api/ui.rs:389-395` | reverse proxy doing the auth | — |
| 3.13 | The API key does not open pages; the cookie does not open the API | UI policy uses only the configured method's scheme (`UiAuthorizationPolicyProvider.cs:31-32`); fallback policy uses only `API` (`Startup.cs:186`) | SAME — `api/ui.rs:422-426` (cookie or Basic only), `api/auth.rs:74-80` | — | — |
| 3.14 | "Disabled for local addresses": bypass for loopback/private/link-local clients, never when an untrusted `X-Forwarded-For` remains | `Http/Authentication/UiAuthorizationHandler.cs:28-48`; `NzbDrone.Common/Extensions/IpAddressExtensions.cs:8-37` | SAME — `api/ui.rs:400-417`, `:366-380` (`DisabledForLocalhost`, Radarr 7's, is refused by a save as Sonarr and read as `Enabled`, issue #35) | browser on the LAN | — |
| 3.15 | `TrustCgnatIpAddresses` (100.64.0.0/10, e.g. Tailscale) counts as local | `UiAuthorizationHandler.cs:34-35`, `IpAddressExtensions.cs:56-60` | MISSING — grepped `cgnat` (case-insensitive) in `crates/`: only the config resource (`api/routes/config.rs:117`, `api/routes/settings_writes.rs:686`); `api/ui.rs:366-380` never consults it. The setting can be saved and has no effect: such clients are asked to log in | browser over Tailscale/CGNAT (fails safe) | medium |
| 3.16 | IPv6 site-local (`fec0::/10`) counts as local | `IpAddressExtensions.cs:31-33` (`IsIPv6SiteLocal`) | DIFFERENT — `api/ui.rs:376-378` covers loopback, `fe80::/10`, `fc00::/7` only | nobody (deprecated range) | low |
| 3.17 | `/favicon.ico` behind the UI policy | Served by the `Index` action, which carries `[Authorize(Policy="UI")]` (`StaticResourceController.cs:14,44-49`) | DIFFERENT — anonymous (`api/lib.rs:252`) | nobody | low |
| 3.18 | `/login`, `/content/**`, `/logout` anonymous | `StaticResourceController.cs:29-42`, `AuthenticationController.cs:13` | SAME — `api/lib.rs:251-257` | browser | — |

## 4. Static resource mappers

| # | Behaviour | Sonarr | Unarr | Who could notice | Severity |
|---|---|---|---|---|---|
| 4.1 | SPA fallback: any path without a dot that is not `/content…`, `/mediacover…`, `/login…` → `index.html` | `Http/Frontend/Mappers/IndexHtmlMapper.cs:34-42`; routes `StaticResourceController.cs:44-45` | SAME — `api/ui.rs:120-132`, `api/lib.rs:241` | browser (deep links) | — |
| 4.2 | URL base inside `index.html` / `login.html`: prefix on `href`/`src`, `__URL_BASE__` replaced | `Http/Frontend/Mappers/HtmlMapperBase.cs:15,56-72` (only attributes ending in css/js/png/ico/ics/svg/json) | SAME for the shipped bundle — `api/ui.rs:57-94` (every root-relative `href`/`src`; in `unarr-api/ui/sonarr/index.html` and `login.html` those are the same attributes) | browser with a URL base | — |
| 4.3 | Cache breaker `?h=<md5>` appended to asset links without `data-no-hash` | `HtmlMapperBase.cs:60-67`, `CacheBreakerProvider.cs:26-48` | MISSING — grepped `?h=`, `cache_break`, `md5` in `api/ui.rs`: no hit. Harmless as long as un-hashed files are not cached long (row 4.9) | nobody | low |
| 4.4 | `login.html`: `_THEME_` replaced | `Http/Frontend/Mappers/LoginHtmlMapper.cs:39-46` | SAME — `api/ui.rs:63-71` | browser | — |
| 4.5 | `/Content/manifest.json`: `__URL_BASE__` and `__INSTANCE_NAME__` replaced | `Http/Frontend/Mappers/ManifestMapper.cs:31-50`, `UrlBaseReplacementResourceMapperBase.cs:42-55`; `StaticResourceMapper.cs:35-39` hands the path over | MISSING — grepped `__INSTANCE_NAME__`, `manifest` in `crates/**/*.rs`: no hit. `api/ui.rs:134-142` serves the embedded file as is; `unarr-api/ui/sonarr/Content/manifest.json` contains `"name": "__INSTANCE_NAME__"`, icon `src` and `start_url` beginning with the literal `__URL_BASE__`. With or without a URL base, "Add to Home Screen" installs an app called `__INSTANCE_NAME__` with broken icons and a start URL that is not the app | browser on a phone/desktop installing the web app (the manifest is linked from `index.html`) | medium |
| 4.6 | `/Content/browserconfig.xml`: `__URL_BASE__` replaced | `Http/Frontend/Mappers/BrowserConfig.cs:22-32` | MISSING — same grep; `unarr-api/ui/sonarr/Content/browserconfig.xml` served with the literal placeholder | legacy Windows tile only | low |
| 4.7 | `/robots.txt` | `Http/Frontend/Mappers/RobotsTxtMapper.cs:23-33` serves `Content/robots.txt` (`Disallow: /`) | MISSING — grepped `robots` in `crates/**/*.rs`: no hit; `ui::spa` looks for an embedded `robots.txt` at the bundle root (`api/ui.rs:121-126`), the file is under `Content/` → 404 | crawlers, when the instance is exposed without authentication | low |
| 4.8 | `/favicon.ico` | `Http/Frontend/Mappers/FaviconMapper.cs:23-40`: `Content/Images/Icons/favicon.ico` | SAME — `api/ui.rs:144-148` (plus a PNG fallback); auth differs, row 3.17 | browser | — |
| 4.9 | Cache headers on static files | `CacheableSpecification.cs:22-66` + `RequestExtensions.cs:108-112`: every non-API, non-HTML file except `…/index.js` and `/initialize.json` gets `Cache-Control: max-age=31536000, public` and `Last-Modified: <build date>` — fonts, icons, `styles.css`, the bundles | DIFFERENT — `api/ui.rs:45-51`: one year only for `.js`/`.css` whose path contains `-` (the hashed bundles; no `Last-Modified`); everything else (`Content/styles.css`, `Content/Fonts/*`, all images and icons) gets `Cache-Control: no-cache` with no validator, so each page load downloads them again | browser (extra requests, icon/font flicker on reload) | low |
| 4.10 | Cache headers on HTML | `StaticResourceController.cs:68-71` → `no-cache, no-store`, `Expires: -1`, `Pragma: no-cache` | DIFFERENT — `api/ui.rs:96-105`: `Cache-Control: no-cache, no-store` only (the two legacy headers are missing) | nobody | low |
| 4.11 | Cache headers on `/MediaCover/**` | cacheable: one year + `Last-Modified: <build date>` (`CacheableSpecification.cs:66`); the UI busts with `?lastWrite=` | DIFFERENT — `api/lib.rs:230-240` tower-http `ServeDir`: no `Cache-Control`; `Last-Modified` = the file's own time and conditional/range requests answered **[fw]**. Browsers fall back to heuristic caching | browser (more revalidation requests) | low |
| 4.12 | `/MediaCover/{id}/{file}`: file served, resized-missing-or-empty → full cover | `Http/Frontend/Mappers/MediaCoverMapper.cs:13,27-44` | SAME — `api/ui.rs:453-495`, `api/lib.rs:230-240` (the fix named in the brief) | browser | — |
| 4.13 | `/mediacover/…` in another case | `MediaCoverMapper.cs:46-49` accepts any case, but `StaticResourceMapperBase.cs:37-40` then requires the mapped path to start with `…/MediaCover/` exactly → 404 on a case-sensitive file system | SAME — only `/MediaCover` is nested (`api/lib.rs:230`); other cases fall to `ui::spa` → 404 for a path with a dot | nobody | — |
| 4.14 | Root bundle files (`/*.js`, `/*.css`, `/oauth.html`), `/Content/**` | `Http/Frontend/Mappers/StaticResourceMapper.cs:31-48` | SAME — `api/ui.rs:120-142` (embedded files) | browser | — |
| 4.15 | Source maps `/*.js.map` | `StaticResourceMapper.cs:43` serves them when present | MISSING — `api/ui.rs:28` excludes `*.map` from the embedded bundle → 404 | browser dev tools only | low |
| 4.16 | Files Sonarr refuses but Unarr serves: `/index.html`, `/login.html` (raw, placeholders unreplaced), `/*.LICENSE.txt` | No mapper handles a root path with a dot other than those in 4.14 → 404 (`StaticResourceController.cs:79-81`); `/login.html` goes to the login mapper (`LoginHtmlMapper.cs:34-37`) | DIFFERENT — `api/ui.rs:122-126` serves any embedded file whose path has a dot | nobody | low |
| 4.17 | Path traversal guard | `StaticResourceController.cs:20,55-58` (regex on `..`), `StaticResourceMapperBase.cs:37-40` (must stay under the folder) | SAME in effect — assets are embedded, not read from disk; `..` rejected in `api/ui.rs:122,138`; covers `api/ui.rs:478-480` + `ServeDir`; logs/backups only by listed name (`api/routes/backup.rs:126-132,210-221`). One oddity: a non-content path containing `..` gets `index.html` (200) instead of 404 (`api/ui.rs:122,128`) | nobody | — |
| 4.18 | `Content-Type` of HTML pages | `StaticResourceMapperBase.cs:59-62`: `text/html`, no charset (charset only for `text/plain`) | DIFFERENT — `api/ui.rs:99`: `text/html; charset=utf-8` | nobody | low |
| 4.19 | `Content-Type` of other static files | `FileExtensionContentTypeProvider` by extension, `application/octet-stream` otherwise (`StaticResourceMapperBase.cs:54-57`) | UNSURE — `rust-embed`'s `mimetype()` with the same fallback (`api/ui.rs:39-44`). I did not compare the two tables entry by entry (`.js`, `.ico`, `.woff2`, `.svg`, `.xml` are the ones the bundle uses) | browser, only if a type differed in a way that matters | low |
| 4.20 | 404 for a file-like path nobody handles | `NotFound()` in an `[ApiController]` (`StaticResourceController.cs:15,57,76,81`) → 404 with a problem-details JSON body **[fw]** | DIFFERENT — empty 404 (`api/ui.rs:126,141,147`) | nobody | low |
| 4.21 | File lookups case-sensitive on Linux | `StaticResourceMapperBase.cs:27,52` | SAME — embedded asset names and `ServeDir` are exact-case | — | — |

## Summary

89 behaviours compared: **SAME 28 · DIFFERENT 35 · MISSING 21 · OUT OF SCOPE 3 · UNSURE 2**.
Of the 56 DIFFERENT/MISSING: **high 3 · medium 14 · low 39**.

High
- 2.1 `/ping` missing (answers `index.html`, a login redirect or a Basic challenge instead of anonymous JSON).
- 2.2 `/feed/v3/calendar/sonarr.ics` missing (404).
- 2.4 `/api/v3/mediacover/{id}/{file}` missing (404): no way to load a cover with the API key.

Medium
- 1.3 `X-Forwarded-Host` not applied before the allowed-hosts check.
- 1.8 No `Auth-Failure` / `Auth-Success` log lines.
- 1.10 Request outside the URL base: 404 instead of a 307 into it.
- 1.16 Trailing slash is a different route (404, or `index.html` for `/login/`).
- 1.17 No CORS headers or preflight on the API.
- 1.23 `/initialize.json` (API key) sent without `no-store`.
- 1.24 `/api`, `/api/v1/…` and other non-v3 API paths answer `index.html` 200 instead of 401/404.
- 1.29 2 MiB request-body limit where Sonarr has none.
- 2.11 SignalR advertises SSE and long polling but implements only WebSockets.
- 3.2 `Authorization: Bearer <apikey>` not accepted (API and SignalR).
- 3.4 Session cookie never `Secure`; `Path=/base/` instead of `/base`.
- 3.6 Session is 1 day / 7 days fixed instead of 7 days sliding.
- 3.15 `TrustCgnatIpAddresses` is stored but never used.
- 4.5 `manifest.json` served with literal `__INSTANCE_NAME__` / `__URL_BASE__`.

Rows marked **[fw]** rest on framework defaults I did not read in either repository; the ones that carry a medium rating on that basis alone are 1.16 (trailing slash), 1.24/1.25 (fallback policy on unmatched paths), 1.29 (axum's default body limit) and the cookie defaults in 3.4/3.6. One live request each against the real Sonarr would settle them.

## Live run, and what was changed

The rows above were read, not run. `scripts/http-audit.py`
(`make http-audit`) sends the same read-only requests to the original and
to Unarr, both on one fixture, and compares the status and the headers a
client can depend on. Run against Radarr 6.4.4.10685 (232 requests) and
Sonarr 4.0.20.3014 (354 requests: `make http-audit AUDIT_APP=sonarr`), it
found the same thirteen differences on both, all in the layer the
personalities share. Each was decided on what the two originals do, and is
now in `api/http.rs` unless said otherwise; `api/tests/http.rs` holds them.

| # | Rows | Measured on both originals | Who depends on it | Now |
|---|------|----------------------------|-------------------|-----|
| 1 | 1.22 | `Cache-Control: no-cache, no-store`, `Pragma: no-cache`, `Expires: -1` on every answer of the API, of the feed and of SignalR's negotiation once the key is accepted; none on a 401, none on `OPTIONS`; `max-age=31536000, public` and `Last-Modified` under `/api/…/mediacover` | caching proxies | same |
| 2 | 1.31 | `application/json; charset=utf-8` | nobody known; costs nothing | same |
| 3 | 1.19 | gzip or Brotli for `text/plain`, CSS, JavaScript, HTML, XML, JSON and wasm, of any size, pages and bundles included; not `application/problem+json`, `text/calendar`, images or SignalR; `Vary: Accept-Encoding` on those types | browsers, proxies, slow links | gzip only: a client that takes Brotli gets gzip. `Vary` also goes to a client that sent no `Accept-Encoding`, where the originals leave it out |
| 4 | — | a 404 the framework writes is `application/problem+json; charset=utf-8` on Radarr and `application/json; charset=utf-8` on Sonarr, whose covers alone say `problem+json` | nobody known | same, per personality |
| 5 | 1.20 | `X-Application-Version` on every answer under `/api` once the key is accepted (200, 404, 405, 415, the framework's 400) and on `GET /api`; not on a 401, and not on an answer the exception handler writes (a thrown 400, 404, 409 or 500), which is also `application/json` without charset, `no-cache,no-store` without the space, and never compressed | Prowlarr reads the header on answers that have it either way | same; `GET /api` answers on Sonarr too |
| 6 | 3.2 | `Authorization: Bearer <key>` accepted, spelled so, after `apikey=` and `X-Api-Key`: the first of the three that is present is the one checked | SignalR clients outside a browser, scripts | same, API and SignalR |
| 7 | 1.17 | a preflight on a path an action takes: 204, `Access-Control-Allow-Origin: *`, the method and the headers asked for echoed, no key needed; `Access-Control-Allow-Origin: *` on any answer to a request with `Origin`, a 401 included; neither on a path no action takes, on the feed or on SignalR | dashboards on another origin | same |
| 8 | 1.32 | `HEAD` on a `GET`-only action: 405, `Allow: GET`; `Allow` lists the declared methods, sorted, `, ` between them; `/ping` answers `HEAD` | nobody; done so that `Allow` tells the truth | same on the API and the feed. Pages still answer `HEAD` (the originals: 401) |
| 9 | 1.16 | one trailing slash is ignored on every route (`/api/v3/tag/`, `/login/`, `/ping/`), the root under a URL base included (`/sonarr/` is `/sonarr`: what a `location /sonarr/` proxy forwards and where the login form returns); two are a 404 | scripts that build URLs | same |
| 10 | — | an id that is not a number, or too large for one: 404 with no body | nobody known | same |
| 11 | — | a body that is not JSON, or empty: 400 with the validation problem details, `application/problem+json`, but `application/json` on `POST /command`; a body not announced as JSON: 415 with no body | clients that parse the error | same statuses and types; the parser's message is serde's |
| 12 | — | the redirect to the login page names the whole URL (`http://host/login?returnUrl=%2F…`), the return path escaped as one value | browsers and proxies either way; a proxy that rewrites `Location` only sees absolute ones | same: `Host`, or `X-Forwarded-Host` and `X-Forwarded-Proto` from a proxy in `TrustedNetworks`; a path when the request names no host |
| 13 | 4.10, 4.18 | pages are `text/html` with `Pragma` and `Expires` beside `Cache-Control` | nobody | same |
| 13 | 4.9 | `/ping` is `max-age=31536000, public` with `Last-Modified`, as is every path that is neither the API nor a page | nobody, and a proxy that honoured it would answer the health check itself | **not done, on purpose**: listed as `DELIBERATE` in the script, reported and not counted |

Also measured and aligned: a path under `/api/v3` that no action takes
asks for the key before saying 404.

Content negotiation (row 1.30), measured again on Radarr 7.0.3.10918
(issue #41): Sonarr 4.0.20 negotiates every answer of its actions, a JSON
result an `Accept` does not take being an empty 406. Radarr 7 answers
almost every action with an `IResult` (`TypedResults`), which MVC's
formatters never see: JSON whatever the `Accept`, `/ping` included, a
`Created` keeping its `Location`. Read from the controllers at the tag, 158
of its 160 actions are typed, the base classes' included
(`RestController`, `ProviderControllerBase`, `ConfigController`,
`LogFileControllerBase`); two stay MVC, `GET /api/v3/config/host` and
`GET /api/v3/queue/status`, and so does model binding's refusal of a body
or a query, which comes before any action. Those answer 406 to
`application/xml`, `text/html` and `text/json` alike: their
`[Produces("application/json")]` leaves no room for the `text/json` Radarr
6 wrote. Unarr negotiates, for Radarr, only what is marked `ThroughMvc`
(`api/http.rs`: the two routes and `validation_problem`). The script sends
these three `Accept` values to a typed action, to both MVC ones, to a body
that is not JSON and to `/ping`; on Radarr 7.0.3.10918 they answer as the
original.

What the script reported after this, none of it the shared layer's, and
what became of it: `GET /api/v3/config/naming/examples` was missing on
Radarr (404) for want of the movie file name builder, since written;
`GET /api/v3/series/50/folder` on Sonarr said a series that is not there
with the framework's 404 where the original throws its own ("Series with
ID 50 does not exist"), since corrected; `GET
/api/v3/manualimport?seriesId=1` on Sonarr is a 500 on the original when
the series' folder is not on disk and an empty list here, left so; `GET
/api/v3/manualimport?movieId=10` on Radarr 7.0.3.10918 is the same case
for a movie's folder, left so as well (decided on 2026-11-24, issue #9).
Radarr 7.1.2.11103 answers as 7.0.3.10918 did (2026-12-21, #192).

Seen with the probes and left as it is: static files (`/Content/…`) are
`max-age=31536000, public` on the originals and `no-cache` here (row 4.9):
theirs are safe to keep because the pages link them with `?h=<hash>`,
which Unarr's pages do not do yet; `/favicon.ico` is behind the login on
the originals; non-v3 paths under `/api` (row 1.24).
