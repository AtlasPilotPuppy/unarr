//! The served side (`NewznabController`): each indexer as a Newznab or
//! Torznab API of its own, at `/{id}/api` and `/api/v1/indexer/{id}/newznab`,
//! and its releases fetched through Prowlarr at `/{id}/download` and
//! `/api/v1/indexer/{id}/download`, with the links protected. What the
//! applications' indexers point at.

use std::net::IpAddr;

use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use unarr_core::model::ProviderKind;
use unarr_core::prowlarr::caps::Capabilities;
use unarr_core::prowlarr::protection;
use unarr_core::prowlarr::release::{self, Protocol, Release};
use unarr_core::prowlarr::search::{parse_source, Criteria, NewznabRequest};
use unarr_core::prowlarr::service::{DownloadError, Downloaded, NabIndexer};
use unarr_core::prowlarr::xml;
use unarr_core::store;

use crate::error::{ApiError, ApiResult};
use crate::routes::prowlarr::indexers::not_found;
use crate::state::AppState;

/// `CreateResponse`: an XML body with a status.
fn xml_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/rss+xml"),
        )],
        body,
    )
        .into_response()
}

/// `ContentDispositionHeaderValue.SetHttpFileName` as ASP.NET's `File()`
/// uses it: the characters below 0x20 and above 0x7F become `_` (the
/// `filename*` keeps them), then a token as it is, anything else quoted.
fn disposition_filename(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || (c as u32) > 0x7f {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.as_str();
    let token = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if token {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn error_xml(status: StatusCode, code: u16, description: &str) -> Response {
    xml_response(status, xml::error(code, description))
}

/// `AddRetryAfterHeader`: only a positive number of seconds.
fn with_retry_after(mut response: Response, seconds: i64) -> Response {
    if seconds > 0 {
        if let Ok(v) = HeaderValue::from_str(&seconds.to_string()) {
            response.headers_mut().insert(header::RETRY_AFTER, v);
        }
    }
    response
}

/// The request's pairs, decoded, in order.
fn pairs(uri: &axum::http::Uri) -> Vec<(String, String)> {
    crate::query::Params::from_uri(uri).pairs().to_vec()
}

/// What `GetSource`, `GetHostName` and `GetServerUrl` read of a request.
pub struct Caller {
    pub source: String,
    /// The client's address, named by `host()` when the history needs it.
    pub address: Option<IpAddr>,
    pub server: String,
}

impl Caller {
    pub fn of(
        state: &AppState,
        request_headers: &HeaderMap,
        remote: Option<IpAddr>,
        host_header: Option<&str>,
    ) -> Caller {
        let source = if request_headers.contains_key("x-prowlarr-client") {
            "Prowlarr".to_string()
        } else {
            parse_source(
                request_headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok()),
            )
        };
        let address = crate::forwarded::client(remote, request_headers, &state.settings().trusted_networks)
            .address
            .or(remote);
        Caller {
            source,
            address,
            server: server_url(request_headers, host_header),
        }
    }

    /// `GetHostName`, off the async workers: a reverse lookup blocks.
    pub async fn host(&self) -> String {
        let Some(ip) = self.address else {
            return String::new();
        };
        tokio::task::spawn_blocking(move || host_name(ip))
            .await
            .unwrap_or_else(|_| ip.to_string())
    }

    pub fn from_request(state: &AppState, request: &Request) -> Caller {
        let remote = request
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0.ip());
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .or_else(|| request.uri().authority().map(|a| a.to_string()));
        Caller::of(state, request.headers(), remote, host.as_deref())
    }
}

/// `GetHostName`: the client's name by reverse DNS, its first label; its
/// address when it has no name.
pub fn host_name(ip: IpAddr) -> String {
    reverse_dns(ip)
        .and_then(|name| name.split('.').next().map(str::to_string))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| ip.to_string())
}

fn reverse_dns(ip: IpAddr) -> Option<String> {
    use std::ffi::CStr;
    let mut host = [0 as libc::c_char; 1025];
    // SAFETY: the address structures are built in full and outlive the
    // call; `host` is a buffer of the length passed with it.
    let rc = unsafe {
        match ip {
            IpAddr::V4(v4) => {
                let mut sa: libc::sockaddr_in = std::mem::zeroed();
                sa.sin_family = libc::AF_INET as libc::sa_family_t;
                sa.sin_addr = libc::in_addr {
                    s_addr: u32::from_ne_bytes(v4.octets()),
                };
                libc::getnameinfo(
                    &sa as *const libc::sockaddr_in as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
            IpAddr::V6(v6) => {
                let mut sa: libc::sockaddr_in6 = std::mem::zeroed();
                sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                sa.sin6_addr = libc::in6_addr { s6_addr: v6.octets() };
                libc::getnameinfo(
                    &sa as *const libc::sockaddr_in6 as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
        }
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: getnameinfo wrote a NUL-terminated name into the buffer.
    let name = unsafe { CStr::from_ptr(host.as_ptr()) };
    Some(name.to_string_lossy().into_owned())
}

/// `GetServerUrl`: the scheme (a proxy's `X-Forwarded-Proto` or
/// `Front-End-Https` first), the host and port the request named, 443 for
/// an HTTPS request that named none.
fn server_url(headers: &HeaderMap, host: Option<&str>) -> String {
    let mut scheme = "http".to_string();
    if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
        scheme = proto.split(',').next().unwrap_or(proto).trim().to_string();
    } else if headers.get("front-end-https").and_then(|v| v.to_str().ok()) == Some("on") {
        scheme = "https".into();
    }
    let host = host.unwrap_or("");
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ip, tail)) => (format!("[{ip}]"), tail.strip_prefix(':').map(str::to_string)),
            None => (host.to_string(), None),
        }
    } else {
        match host.rsplit_once(':') {
            Some((n, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                (n.to_string(), Some(p.to_string()))
            }
            _ => (host.to_string(), None),
        }
    };
    let port = port
        .or_else(|| (scheme == "https").then(|| "443".into()))
        .unwrap_or_default();
    format!("{scheme}://{name}:{port}")
}

/// The indexer of a served request: `None` when it is not one.
async fn indexer_row(state: &AppState, id: i64) -> ApiResult<unarr_core::model::Provider> {
    state
        .db()
        .call(move |c| store::providers::get_provider(c, ProviderKind::Indexer, id))
        .await?
        .ok_or_else(|| not_found(ProviderKind::Indexer, id))
}

/// `DisabledTill.ToLocalTime()` as .NET prints it, `M/d/yyyy h:mm:ss tt`.
fn local_time(t: DateTime<Utc>) -> String {
    let local = t.with_timezone(&chrono::Local);
    local.format("%-m/%-d/%Y %-I:%M:%S %p").to_string()
}

fn blocked_response(till: DateTime<Utc>, now: DateTime<Utc>) -> Response {
    let seconds = (till - now).num_milliseconds() as f64 / 1000.0;
    with_retry_after(
        error_xml(
            StatusCode::TOO_MANY_REQUESTS,
            429,
            &format!(
                "Indexer is disabled till {} due to recent failures.",
                local_time(till)
            ),
        ),
        seconds.round() as i64,
    )
}

/// The download protection key (`ConfigService.DownloadProtectionKey`),
/// made and kept on first use as there.
pub async fn protection_key(state: &AppState) -> ApiResult<String> {
    Ok(state
        .db()
        .call(|c| {
            if let Some(key) = store::config::config(c, "downloadprotectionkey")?.filter(|k| !k.is_empty()) {
                return Ok(key);
            }
            let key = unarr_core::random::hex::<16>()?;
            store::config::set_config(c, "downloadprotectionkey", &key)?;
            Ok(key)
        })
        .await?)
}

/// The proxied link of a release's link.
pub fn proxy_link(
    state: &AppState,
    key: &str,
    link: Option<&str>,
    server: &str,
    indexer_id: i64,
    title: &str,
) -> Option<String> {
    let link = link.filter(|l| !l.trim().is_empty())?;
    let settings = state.settings();
    protection::proxy_link(
        key,
        link,
        server,
        &settings.host.url_base,
        &settings.host.api_key,
        indexer_id,
        title,
    )
}

pub async fn served_by_api_route(
    state: State<AppState>,
    path: Path<String>,
    request: Request,
) -> ApiResult<Response> {
    served(state, path, request).await
}

/// `GET /{id}/api`.
pub async fn served(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let Ok(id) = id.parse::<i64>() else {
        return Err(ApiError::NotFound);
    };
    let caller = Caller::from_request(&state, &request);
    let mut nz = NewznabRequest::from_pairs(&pairs(request.uri()));
    nz.source = caller.source.clone();
    nz.server = caller.server.clone();
    let Some(t) = nz.t.clone().filter(|t| !t.trim().is_empty()) else {
        return Ok(error_xml(StatusCode::BAD_REQUEST, 200, "Missing parameter (t)"));
    };
    nz.imdbid = nz
        .imdbid
        .as_deref()
        .map(|i| i.trim_start_matches('t').to_string());
    if let Some(imdb) = nz.imdbid.as_deref().filter(|i| !i.trim().is_empty()) {
        if !matches!(imdb.trim().parse::<i32>(), Ok(n) if n != 0) {
            return Ok(error_xml(
                StatusCode::BAD_REQUEST,
                201,
                "Incorrect parameter (imdbid)",
            ));
        }
    }
    let now = state.now();
    if id == 0 {
        match t.as_str() {
            "caps" => return Ok(xml_response(StatusCode::OK, Capabilities::aggregate().to_xml())),
            "search" | "tvsearch" | "music" | "book" | "movie" => {
                let mut test = Release::new(Protocol::Usenet);
                test.title = Some("Test Release".into());
                test.guid = Some("https://prowlarr.com".into());
                test.download_url = Some("https://prowlarr.com".into());
                test.publish_date = Some(now);
                test.torrent = None;
                return Ok(xml_response(
                    StatusCode::OK,
                    release::to_xml(&[test], Protocol::Usenet, false, now),
                ));
            }
            _ => {}
        }
    }
    let row = indexer_row(&state, id).await?;
    if !row.attributes["enable"].as_bool().unwrap_or(false) {
        return Ok(error_xml(StatusCode::GONE, 410, "Indexer is disabled"));
    }
    let Some(indexer) = NabIndexer::from_provider(&row) else {
        return Ok(error_xml(
            StatusCode::INTERNAL_SERVER_ERROR,
            900,
            &format!("{} indexers are not run by Unarr's Prowlarr", row.implementation),
        ));
    };
    let service = state.prowlarr().clone();
    if let Some(till) = service.blocked_until(id, now).await {
        return Ok(blocked_response(till, now));
    }
    if service.at_query_limit(&indexer, now).await {
        let retry = service.retry_after(&indexer, now, false).await;
        let limit = indexer.query_limit.unwrap_or(0);
        return Ok(with_retry_after(
            error_xml(
                StatusCode::TOO_MANY_REQUESTS,
                429,
                &format!(
                    "User configurable Indexer Query Limit of {limit} in last {} hour(s) reached.",
                    indexer.interval_hours()
                ),
            ),
            retry,
        ));
    }
    match t.as_str() {
        "caps" => {
            let caps = service
                .capabilities(&indexer)
                .await
                .map_err(|e| ApiError::ServerException {
                    message: e.message(),
                    exception: "System.Net.Http.HttpRequestException".into(),
                })?;
            Ok(xml_response(StatusCode::OK, caps.to_xml()))
        }
        "search" | "tvsearch" | "music" | "book" | "movie" => {
            nz.host = caller.host().await;
            let mut criteria = Criteria::from_request(&nz, vec![id], false);
            // An application's interactive search (Unarr's Sonarr, Radarr
            // and Lidarr say so): the short wait, the releases as for any
            // application's search.
            criteria.app_interactive = request
                .headers()
                .get(unarr_core::indexers::INTERACTIVE_HEADER)
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"true"));
            let releases = match service.search(&criteria, now).await {
                Ok(r) => r,
                Err(unarr_core::prowlarr::service::SearchError::Failed(e)) => {
                    return Err(ApiError::ServerException {
                        message: e.message(),
                        exception: "System.Net.Http.HttpRequestException".into(),
                    })
                }
                Err(_) => Vec::new(),
            };
            // `ProviderStatusChangedEvent`: the status checks look again.
            state.check_health_after(unarr_core::health::CheckSet::Statuses);
            if let Some(till) = service.blocked_until(id, now).await {
                return Ok(blocked_response(till, now));
            }
            let key = protection_key(&state).await?;
            let served: Vec<Release> = releases
                .into_iter()
                .map(|mut r| {
                    let title = r.title.clone().unwrap_or_default();
                    r.download_url = proxy_link(
                        &state,
                        &key,
                        r.download_url.as_deref(),
                        &caller.server,
                        id,
                        &title,
                    );
                    if let Some(t) = r.torrent.as_mut() {
                        t.magnet_url =
                            proxy_link(&state, &key, t.magnet_url.as_deref(), &caller.server, id, &title);
                    }
                    r
                })
                .collect();
            let prefer_magnet = indexer.protocol == Protocol::Torrent && indexer.prefer_magnet;
            Ok(xml_response(
                StatusCode::OK,
                release::to_xml(&served, indexer.protocol, prefer_magnet, now),
            ))
        }
        other => Ok(error_xml(
            StatusCode::BAD_REQUEST,
            202,
            &format!("No such function ({other})"),
        )),
    }
}

pub async fn download_by_api_route(
    state: State<AppState>,
    path: Path<String>,
    request: Request,
) -> ApiResult<Response> {
    download(state, path, request).await
}

/// `GET /{id}/download`.
pub async fn download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let Ok(id) = id.parse::<i64>() else {
        return Err(ApiError::NotFound);
    };
    let caller = Caller::from_request(&state, &request);
    let query = pairs(request.uri());
    let get = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let now = state.now();
    let row = indexer_row(&state, id).await?;
    if !row.attributes["enable"].as_bool().unwrap_or(false) {
        return Ok(error_xml(StatusCode::GONE, 410, "Indexer is disabled"));
    }
    let Some(indexer) = NabIndexer::from_provider(&row) else {
        return Ok(error_xml(
            StatusCode::INTERNAL_SERVER_ERROR,
            900,
            &format!("{} indexers are not run by Unarr's Prowlarr", row.implementation),
        ));
    };
    let service = state.prowlarr().clone();
    if let Some(till) = service.blocked_until(id, now).await {
        return Ok(blocked_response(till, now));
    }
    if service.at_grab_limit(&indexer, now).await {
        let retry = service.retry_after(&indexer, now, true).await;
        return Ok(with_retry_after(
            error_xml(
                StatusCode::TOO_MANY_REQUESTS,
                429,
                &format!(
                    "User configurable Indexer Grab Limit of {} in last {} hour(s) reached.",
                    indexer.grab_limit.unwrap_or(0),
                    indexer.interval_hours()
                ),
            ),
            retry,
        ));
    }
    let bad_request = |message: &str| ApiError::ServerException {
        message: message.to_string(),
        exception: "NzbDrone.Core.Exceptions.BadRequestException".into(),
    };
    let (Some(link), Some(file)) = (
        get("link").filter(|l| !l.trim().is_empty()),
        get("file").filter(|f| !f.trim().is_empty()),
    ) else {
        return Err(bad_request("Invalid Prowlarr link"));
    };
    let file = crate::auth::percent_decode(&file);
    let key = protection_key(&state).await?;
    let unprotected = protection::normal_link(&key, &link).filter(|l| !l.trim().is_empty());
    let Some(unprotected) = unprotected else {
        return Err(bad_request("Failed to normalize provided link"));
    };
    match service
        .serve_download(
            &indexer,
            &unprotected,
            &caller.source,
            &caller.host().await,
            &file,
            now,
        )
        .await
    {
        Ok(Downloaded::Redirect(to)) => Ok(redirect_permanent(&to)),
        Ok(Downloaded::File(data)) => {
            let (content_type, extension) = match indexer.protocol {
                Protocol::Torrent => ("application/x-bittorrent", "torrent"),
                Protocol::Usenet => ("application/x-nzb", "nzb"),
            };
            let name = format!("{file}.{extension}");
            let disposition = format!(
                "attachment; filename={}; filename*=UTF-8''{}",
                disposition_filename(&name),
                protection::url_encode(&name).replace('+', "%20")
            );
            let mut response = (StatusCode::OK, data).into_response();
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Ok(v) = HeaderValue::from_str(&disposition) {
                response.headers_mut().insert(header::CONTENT_DISPOSITION, v);
            }
            Ok(response)
        }
        Err(DownloadError::Unavailable(m)) => Ok(error_xml(StatusCode::GONE, 410, &m)),
        Err(DownloadError::TooManyRequests(m, retry)) => Ok(with_retry_after(
            error_xml(StatusCode::TOO_MANY_REQUESTS, 429, &m),
            retry.map_or(0, |r| r.num_seconds()),
        )),
        Err(DownloadError::Failed(m)) => Ok(error_xml(StatusCode::INTERNAL_SERVER_ERROR, 500, &m)),
    }
}

/// `RedirectPermanent`: a 301 with the location.
fn redirect_permanent(to: &str) -> Response {
    let mut response = StatusCode::MOVED_PERMANENTLY.into_response();
    if let Ok(v) = HeaderValue::from_str(to) {
        response.headers_mut().insert(header::LOCATION, v);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the original's `File()` writes it: a token bare, the rest quoted.
    #[test]
    fn a_file_name_is_quoted_only_when_it_is_not_a_token() {
        assert_eq!(
            disposition_filename("The.Pitt.S01E01.1080p-FLUX.torrent"),
            "The.Pitt.S01E01.1080p-FLUX.torrent"
        );
        assert_eq!(
            disposition_filename("Nightmare Alley 2021.torrent"),
            "\"Nightmare Alley 2021.torrent\""
        );
        // A header cannot carry these: replaced, and the value still sent.
        assert_eq!(disposition_filename("Amélie\u{1}.torrent"), "Am_lie_.torrent");
        assert!(HeaderValue::from_str(&disposition_filename("Amélie\u{1}.torrent")).is_ok());
    }

    #[test]
    fn the_server_url_is_the_requests() {
        let headers = HeaderMap::new();
        assert_eq!(
            server_url(&headers, Some("127.0.0.1:9696")),
            "http://127.0.0.1:9696"
        );
        assert_eq!(server_url(&headers, Some("prowlarr")), "http://prowlarr:");
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        assert_eq!(
            server_url(&headers, Some("example.org")),
            "https://example.org:443"
        );
    }

    #[test]
    fn the_loopback_is_localhost() {
        assert_eq!(host_name("127.0.0.1".parse().unwrap()), "localhost");
    }
}
