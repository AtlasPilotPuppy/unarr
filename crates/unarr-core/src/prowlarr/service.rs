//! Prowlarr's indexer layer at work, for Newznab and Torznab indexers:
//! capabilities fetched and kept (`NewznabCapabilitiesProvider`), a search
//! sent and read with the indexer's status kept (`HttpIndexerBase`), the
//! search across indexers (`ReleaseSearchService`), the limits
//! (`IndexerLimitService`), the history of queries and grabs
//! (`HistoryService`), a release fetched through Prowlarr (`Download`) and
//! the connection test.
//!
//! The Cardigann definitions run in `service::cardigann` (5c), Knaben in
//! `service::knaben`, the other native classes in `service::native` (5d).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::caps::Capabilities;
use super::release::{self, FeedError, Protocol, Release};
use super::search::{request_url, Criteria, NabSettings};

mod cardigann;
mod knaben;
mod native;
mod net;
use super::cardigann::http as cardigann_http;
use crate::db::Db;
use crate::indexers::status::{self as status_rules, Policy};
use crate::model::{Provider, ProviderKind};
use crate::store;
use crate::store::prowlarr::{HistoryEventType, HistoryRow};
use crate::sync::Recover;
pub use net::ProxyContext;

/// Capabilities are kept a week, keyed by the settings.
const CAPS_TTL: StdDuration = StdDuration::from_secs(7 * 24 * 3600);
/// A release found by Prowlarr's own search can be grabbed for half an hour.
const RELEASE_TTL: StdDuration = StdDuration::from_secs(30 * 60);
/// The most searches the search cache keeps: a household's load.
const SEARCH_CACHE_ENTRIES: usize = 256;
/// The search cache's lifetime a new `Service` starts with, in seconds:
/// none (off) unless the daemon sets it (`--search-cache-minutes`).
static DEFAULT_SEARCH_TTL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long a `Service` made from now on keeps an indexer's answer to a
/// search; zero turns the cache off.
pub fn set_default_search_cache(ttl: StdDuration) {
    DEFAULT_SEARCH_TTL.store(ttl.as_secs(), std::sync::atomic::Ordering::Relaxed);
}

/// The calls a `Service` made from now on sends to one FlareSolverr proxy
/// at a time (`--prowlarr-flaresolverr-concurrency`).
static DEFAULT_SOLVER_CONCURRENCY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Not in the original (#157): how many calls a `Service` made from now
/// on sends to one FlareSolverr proxy at a time; zero is the default, one.
pub fn set_default_solver_concurrency(calls: usize) {
    DEFAULT_SOLVER_CONCURRENCY.store(calls.max(1), std::sync::atomic::Ordering::Relaxed);
}
/// `IndexerBaseSettings.MinQueryTimeout`, `MaxQueryTimeout`.
const MIN_QUERY_TIMEOUT: i64 = 2;
const MAX_QUERY_TIMEOUT: i64 = 600;
const MAX_REDIRECTS: usize = 5;
/// The largest NZB or torrent file a download reads: past it the link is
/// refused rather than held in memory.
const MAX_DOWNLOAD_BYTES: usize = crate::http::MAX_RESPONSE_BYTES;

/// A Newznab or Torznab indexer as the search reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct NabIndexer {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    pub protocol: Protocol,
    pub enable: bool,
    pub priority: i64,
    pub redirect: bool,
    pub tags: Vec<i64>,
    pub download_client_id: i64,
    pub settings: NabSettings,
    /// The stored settings, the key of the capabilities' cache.
    pub settings_json: Value,
    pub query_limit: Option<i64>,
    pub grab_limit: Option<i64>,
    /// 0 a day, 1 an hour.
    pub limits_unit: i64,
    pub query_timeout: Option<i64>,
    pub prefer_magnet: bool,
    /// What runs the indexer.
    pub engine: IndexerEngine,
}

/// The implementation behind an indexer.
#[derive(Debug, Clone, PartialEq)]
pub enum IndexerEngine {
    /// Newznab or Torznab.
    Nab,
    /// A Cardigann definition, by its file, with the indexer's settings.
    Cardigann {
        definition: String,
        settings: super::cardigann::engine::Settings,
    },
    /// The native Knaben indexer.
    Knaben,
    /// Another native class (`prowlarr::natives`), by its implementation.
    Native,
}

impl NabIndexer {
    /// A stored Newznab or Torznab indexer; `None` for the others.
    pub fn from_provider(p: &Provider) -> Option<NabIndexer> {
        let (protocol, engine) = match p.implementation.as_str() {
            "Newznab" => (Protocol::Usenet, IndexerEngine::Nab),
            "Torznab" => (Protocol::Torrent, IndexerEngine::Nab),
            "Cardigann" => (
                Protocol::Torrent,
                IndexerEngine::Cardigann {
                    definition: p.settings["definitionFile"].as_str().unwrap_or("").to_string(),
                    settings: super::cardigann::engine::Settings::from_value(&p.settings),
                },
            ),
            "Knaben" => (Protocol::Torrent, IndexerEngine::Knaben),
            other => (
                super::natives::site(other, &p.settings)?.spec().protocol,
                IndexerEngine::Native,
            ),
        };
        let a = &p.attributes;
        let base = &p.settings["baseSettings"];
        Some(NabIndexer {
            id: p.id,
            name: p.name.clone(),
            implementation: p.implementation.clone(),
            protocol,
            enable: a["enable"].as_bool().unwrap_or(false),
            priority: a["priority"].as_i64().unwrap_or(25),
            redirect: a["redirect"].as_bool().unwrap_or(false),
            tags: p.tags.clone(),
            download_client_id: a["downloadClientId"].as_i64().unwrap_or(0),
            settings: NabSettings::from_value(&p.settings),
            settings_json: p.settings.clone(),
            query_limit: base["queryLimit"].as_i64(),
            grab_limit: base["grabLimit"].as_i64(),
            limits_unit: base["limitsUnit"].as_i64().unwrap_or(0),
            query_timeout: base["queryTimeout"].as_i64(),
            prefer_magnet: p.settings["torrentBaseSettings"]["preferMagnetUrl"]
                .as_bool()
                .unwrap_or(false),
            engine,
        })
    }

    /// `IndexerLimitService.CalculateIntervalLimitHours`.
    pub fn interval_hours(&self) -> i64 {
        if self.limits_unit == 1 {
            1
        } else {
            24
        }
    }
}

/// An answer an indexer gave: what the history keeps of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub url: String,
    pub status: u16,
    pub elapsed_ms: i64,
    pub content_type: Option<String>,
    pub retry_after: Option<Duration>,
    pub body: String,
}

/// One query of a search (`IndexerQueryResult`): the answer, when one came,
/// and the releases read from it.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub answer: Option<Answer>,
    pub results: usize,
}

/// What a search of one indexer brought (`IndexerPageableQueryResult`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fetched {
    pub releases: Vec<Release>,
    pub queries: Vec<Query>,
    /// The search type the indexer was asked for.
    pub search_type: Option<String>,
    /// Every request was answered and read (the indexer's success was
    /// recorded): only such a fetch is kept by the search cache.
    pub complete: bool,
}

/// Indexers' answers to searches, kept a while (a deviation: the original
/// asks the indexer again each time). By indexer, then by what the
/// criteria ask of it.
#[derive(Default)]
struct SearchCache {
    ttl: StdDuration,
    entries: HashMap<(i64, String), (Fetched, Instant)>,
    /// Bumped on each change of the indexer proxies or of Settings >
    /// General's outbound settings ([`Service::proxies_changed`]), and on
    /// each change of the Cardigann definitions: part of the key, so that
    /// what was fetched before misses.
    proxies: u64,
    definitions: u64,
}

/// Why a request to an indexer failed.
#[derive(Debug, Clone, PartialEq)]
pub enum FetchError {
    /// No answer: the connection, the name, TLS (`HttpRequestException`).
    Transport(String),
    /// No answer in time (`TaskCanceledException`).
    Timeout(String),
    /// An answer, but an error (`HttpException`, `TooManyRequestsException`,
    /// `IndexerException`, an `<error>` of the feed).
    Answered(Box<Answer>, AnswerError),
    /// The answer could not be read (`XmlException` and the like).
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnswerError {
    TooManyRequests,
    Server,
    UnexpectedStatus,
    Html,
    Feed(FeedError),
    /// `IndexerException` of the engine, with its message.
    Indexer(String),
    /// `CloudFlareProtectionException`.
    Cloudflare,
}

impl FetchError {
    pub fn message(&self) -> String {
        match self {
            FetchError::Transport(m) | FetchError::Timeout(m) | FetchError::Unreadable(m) => m.clone(),
            FetchError::Answered(a, e) => match e {
                AnswerError::TooManyRequests | AnswerError::Server => {
                    format!(
                        "HTTP request failed: [{}:{}] [GET] at [{}]",
                        a.status,
                        crate::indexers::reason_phrase(a.status),
                        crate::http::redact(&a.url)
                    )
                }
                AnswerError::UnexpectedStatus => format!(
                    "Indexer API call resulted in an unexpected StatusCode [{}]",
                    crate::indexers::reason_phrase(a.status).replace(' ', "")
                ),
                AnswerError::Html => {
                    "Indexer responded with html content. Site is likely blocked or unavailable.".into()
                }
                AnswerError::Feed(f) => f.message(),
                AnswerError::Indexer(m) => m.clone(),
                AnswerError::Cloudflare => format!(
                    "Unable to access {}, blocked by CloudFlare Protection.",
                    reqwest::Url::parse(&a.url)
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_string))
                        .unwrap_or_default()
                ),
            },
        }
    }
}

/// Why a search across indexers ended without releases.
#[derive(Debug, Clone, PartialEq)]
pub enum SearchError {
    /// `SearchFailedException`: an interactive search whose indexers are
    /// none of them enabled.
    Unavailable(String),
    /// An exception the search let out (an indexer's capabilities that
    /// could not be fetched).
    Failed(FetchError),
}

/// The outcome of a served download.
#[derive(Debug, Clone, PartialEq)]
pub enum Downloaded {
    /// Sent elsewhere: the indexer's own link, or a magnet.
    Redirect(String),
    /// The file itself.
    File(Vec<u8>),
}

/// Why a served download failed, as `NewznabController.GetDownload` answers.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadError {
    /// 410 (`ReleaseUnavailableException`).
    Unavailable(String),
    /// 429, with how long to wait.
    TooManyRequests(String, Option<Duration>),
    /// 500, with the message.
    Failed(String),
}

/// A grab to a download client failed.
#[derive(Debug, Clone, PartialEq)]
pub enum GrabError {
    /// No client for the protocol (`DownloadClientUnavailableException`).
    NoClient(String),
    /// The client refused the release (409).
    Rejected(String),
    /// The release could not be fetched from the indexer (409).
    Download(String),
    /// Anything else (500).
    Other(String),
}

/// How long a request of an interactive search, Prowlarr's own or an
/// application's ([`Criteria::short_timeout`]), waits for an indexer that
/// sets no Query Timeout of its own, where the originals wait `HttpClient`'s
/// 100 seconds: one site that does not answer held every interactive
/// search for a minute, the other indexers' releases ready since its
/// first second. Behind a FlareSolverr proxy it holds for the request to
/// the site only: the solve keeps its own waits (`execute_proxied_with`).
pub const INTERACTIVE_TIMEOUT: StdDuration = StdDuration::from_secs(15);

/// Prowlarr's indexer layer: one per Prowlarr personality.
pub struct Service {
    db: Db,
    http: reqwest::Client,
    no_redirect: reqwest::Client,
    /// Where the tests' mock answers for the indexers' hosts.
    upstream: RwLock<Option<String>>,
    caps: Mutex<HashMap<String, (Arc<Capabilities>, Instant)>>,
    releases: Mutex<HashMap<String, (Release, Instant)>>,
    searches: Mutex<SearchCache>,
    /// `RateLimit` between two requests to one host, and when each host
    /// was last asked.
    rate_limit: RwLock<StdDuration>,
    /// How long a request of an interactive search waits for an indexer
    /// ([`INTERACTIVE_TIMEOUT`]; the tests take less).
    interactive_timeout: RwLock<StdDuration>,
    last_request: Mutex<HashMap<String, Instant>>,
    /// The client each protocol's last grab went to, for the turn.
    last_client: Mutex<HashMap<String, i64>>,
    /// FlareSolverr's user agent, per host it solved (its `UserAgent`
    /// cache).
    solver_agents: Mutex<HashMap<String, String>>,
    /// Not in the original (#157): the turns of each FlareSolverr proxy,
    /// by its host, and how many calls one sends at a time.
    solver_queues: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
    solver_concurrency: RwLock<usize>,
    /// The last solution of each solver (by its host) for each site host,
    /// and when it came: a call that waited its turn takes one that came
    /// meanwhile rather than solving again (#157).
    solver_solutions: Mutex<HashMap<(String, String), SolverSolution>>,
    /// Where the definitions are read from, and those parsed for the
    /// engine (`GetCachedDefinition`), until the next update.
    definitions: RwLock<Option<Arc<super::definitions::Definitions>>>,
    parsed: Mutex<HashMap<String, Arc<super::cardigann::model::Definition>>>,
    /// Settings > General's handle, whose certificate checks the clients
    /// of an indexer proxy follow.
    outbound: RwLock<Option<crate::outbound::Handle>>,
    /// The clients of each HTTP or SOCKS indexer proxy, by its address:
    /// one that follows redirects and one that does not.
    proxied: Mutex<HashMap<String, (reqwest::Client, reqwest::Client)>>,
    /// `.invalid` hosts the tests' mock answers all the same, as the
    /// recording's mock did (it was the original's proxy for them).
    routed_invalid: RwLock<Vec<String>>,
    /// Told of each grab (`IndexerDownloadEvent`): the notifications.
    grab_listener: RwLock<Option<GrabListener>>,
    /// The service itself, once shared ([`Service::shared`]): a solver's
    /// call that has started runs on a task of its own, which outlives
    /// the search that gave up on it (#165).
    me: std::sync::OnceLock<std::sync::Weak<Service>>,
}

/// A solver's cookies and user agent for a host, and when they came.
pub(crate) type SolverSolution = (Instant, Vec<(String, String)>, String);

/// What hears of a grab, before the grab is answered: the original's
/// handler of `IndexerDownloadEvent` runs in the request.
pub type GrabListener = Arc<
    dyn Fn(super::notifications::GrabEvent) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

impl Service {
    pub fn new(db: Db, http: reqwest::Client, no_redirect: reqwest::Client) -> Service {
        Service {
            db,
            http,
            no_redirect,
            upstream: RwLock::new(None),
            caps: Mutex::new(HashMap::new()),
            releases: Mutex::new(HashMap::new()),
            searches: Mutex::new(SearchCache {
                ttl: StdDuration::from_secs(DEFAULT_SEARCH_TTL.load(std::sync::atomic::Ordering::Relaxed)),
                entries: HashMap::new(),
                proxies: 0,
                definitions: 0,
            }),
            rate_limit: RwLock::new(StdDuration::from_secs(2)),
            interactive_timeout: RwLock::new(INTERACTIVE_TIMEOUT),
            last_request: Mutex::new(HashMap::new()),
            last_client: Mutex::new(HashMap::new()),
            solver_agents: Mutex::new(HashMap::new()),
            solver_queues: Mutex::new(HashMap::new()),
            solver_solutions: Mutex::new(HashMap::new()),
            solver_concurrency: RwLock::new(
                DEFAULT_SOLVER_CONCURRENCY.load(std::sync::atomic::Ordering::Relaxed),
            ),
            definitions: RwLock::new(None),
            parsed: Mutex::new(HashMap::new()),
            outbound: RwLock::new(None),
            proxied: Mutex::new(HashMap::new()),
            routed_invalid: RwLock::new(Vec::new()),
            grab_listener: RwLock::new(None),
            me: std::sync::OnceLock::new(),
        }
    }

    /// [`Service::new`], shared: the way the service is meant to be held.
    /// Only a shared service lets a solver's call that has started outlive
    /// the search that gave up on it (#165); an unshared one (some unit
    /// tests) cuts it with the search.
    pub fn shared(db: Db, http: reqwest::Client, no_redirect: reqwest::Client) -> Arc<Service> {
        let service = Arc::new(Service::new(db, http, no_redirect));
        let _ = service.me.set(Arc::downgrade(&service));
        service
    }

    /// The service as shared ([`Service::shared`]), if it is.
    pub(crate) fn me(&self) -> Option<Arc<Service>> {
        self.me.get().and_then(std::sync::Weak::upgrade)
    }

    /// What hears of each grab.
    pub fn set_grab_listener(&self, listener: GrabListener) {
        *self.grab_listener.write().recover() = Some(listener);
    }

    /// An `.invalid` host the tests' mock answers (see `set_upstream`).
    pub fn route_invalid_host(&self, host: &str) {
        self.routed_invalid.write().recover().push(host.to_string());
    }

    /// Settings > General's handle (the certificate checks).
    pub fn set_outbound(&self, outbound: crate::outbound::Handle) {
        *self.outbound.write().recover() = Some(outbound);
        self.proxies_changed();
    }

    /// An indexer proxy was saved or deleted: its clients are made anew,
    /// and the searches kept before miss.
    pub fn proxies_changed(&self) {
        self.proxied.lock().recover().clear();
        self.searches.lock().recover().proxies += 1;
    }

    /// The definitions changed: the searches of Cardigann indexers kept
    /// before miss.
    pub(crate) fn definitions_changed(&self) {
        self.searches.lock().recover().definitions += 1;
    }

    /// The clients of an HTTP or SOCKS proxy, made on first use.
    pub(crate) fn proxied(&self, address: &str) -> Result<(reqwest::Client, reqwest::Client), FetchError> {
        if let Some(c) = self.proxied.lock().recover().get(address) {
            return Ok(c.clone());
        }
        let outbound = self.outbound.read().recover().clone().unwrap_or_default();
        let clients = crate::http::proxied_clients(&outbound, crate::Personality::Prowlarr, address)
            .map_err(|e| FetchError::Transport(format!("Invalid proxy: {e}")))?;
        self.proxied
            .lock()
            .recover()
            .insert(address.to_string(), clients.clone());
        Ok(clients)
    }

    /// The HTTP or SOCKS proxy of a Newznab or Torznab indexer's tags,
    /// the first that shares one (`GetProxies`).
    pub(crate) async fn nab_proxy(&self, indexer: &NabIndexer) -> Result<Option<String>, FetchError> {
        let ctx = ProxyContext {
            indexer_id: indexer.id,
            indexer_name: indexer.name.clone(),
            tags: indexer.tags.clone(),
            rate_limit: StdDuration::ZERO,
        };
        Ok(self.proxies_for(&ctx).await?.0)
    }

    /// The tests' mock answers for every indexer host
    /// (`http://<mock>/<host>/<path>`); the loopback and `.invalid` hosts
    /// are left alone.
    pub fn set_upstream(&self, base: Option<String>) {
        *self.upstream.write().recover() = base.map(|b| b.trim_end_matches('/').to_string());
    }

    /// The interval between two requests to one host (2 seconds, as the
    /// original; the tests take none).
    pub fn set_rate_limit(&self, interval: StdDuration) {
        *self.rate_limit.write().recover() = interval;
    }

    /// How long a request of an interactive search waits
    /// ([`INTERACTIVE_TIMEOUT`]; the tests take less).
    pub fn set_interactive_timeout(&self, timeout: StdDuration) {
        *self.interactive_timeout.write().recover() = timeout;
    }

    /// How many calls one FlareSolverr proxy is sent at a time (zero is
    /// one); the calls already waiting keep the queue they joined.
    pub fn set_solver_concurrency(&self, calls: usize) {
        *self.solver_concurrency.write().recover() = calls.max(1);
        self.solver_queues.lock().recover().clear();
    }

    /// The queue of the FlareSolverr proxy at `host`, made on first use.
    pub(crate) fn solver_queue(&self, host: &str) -> Arc<tokio::sync::Semaphore> {
        let calls = *self.solver_concurrency.read().recover();
        self.solver_queues
            .lock()
            .recover()
            .entry(host.trim_end_matches('/').to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(calls)))
            .clone()
    }

    pub(crate) fn interactive_timeout(&self) -> StdDuration {
        *self.interactive_timeout.read().recover()
    }

    fn target(&self, url: &str) -> String {
        let Some(base) = self.upstream.read().recover().clone() else {
            return url.to_string();
        };
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return url.to_string();
        };
        let host = parsed.host_str().unwrap_or("");
        let routed = self.routed_invalid.read().recover().iter().any(|h| h == host);
        if host == "127.0.0.1"
            || host == "localhost"
            || host == "::1"
            || (host.ends_with(".invalid") && !routed)
        {
            return url.to_string();
        }
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        // The mock knows a host by its name alone: a port written in the
        // link (BitHDTV's `UriBuilder` writes `:443`) is left out.
        let rest = match rest.split_once('/') {
            Some((authority, tail)) if authority.contains(':') => {
                format!("{}/{tail}", authority.split(':').next().unwrap_or(authority))
            }
            _ => rest.to_string(),
        };
        format!("{base}/{rest}")
    }

    async fn wait_turn(&self, url: &str) {
        self.wait_turn_at_least(url, StdDuration::ZERO).await;
    }

    /// The turn of a host, waiting at least `minimum` since its last
    /// request (a definition's `requestDelay`); none when the tests take
    /// no rate limit.
    async fn wait_turn_at_least(&self, url: &str, minimum: StdDuration) {
        let interval = *self.rate_limit.read().recover();
        let interval = if interval.is_zero() {
            interval
        } else {
            interval.max(minimum)
        };
        if interval.is_zero() {
            return;
        }
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        let wait = {
            let mut last = self.last_request.lock().recover();
            let now = Instant::now();
            let next = last.get(&host).map(|t| *t + interval).filter(|t| *t > now);
            last.insert(host, next.unwrap_or(now));
            next.map(|t| t - now)
        };
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
    }

    /// One `GET` to an indexer, its errors kept as an answer when one came.
    async fn get(
        &self,
        url: &str,
        timeout: Option<StdDuration>,
        accept_rss: bool,
        proxy: Option<&str>,
    ) -> Result<Answer, FetchError> {
        self.wait_turn(url).await;
        net::trace_request("GET", url);
        let started = Instant::now();
        let client = match proxy {
            Some(address) => self.proxied(address)?.0,
            None => self.http.clone(),
        };
        let mut request = client.get(self.target(url));
        if accept_rss {
            request = request.header(
                reqwest::header::ACCEPT,
                "application/rss+xml, text/rss+xml, application/xml, text/xml",
            );
        }
        if let Some(t) = timeout {
            request = request.timeout(t);
        }
        let response = request.send().await.map_err(|e| transport_error(&e, url))?;
        let status = response.status().as_u16();
        let version = response.version();
        let header = |name: reqwest::header::HeaderName| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let content_type = header(reqwest::header::CONTENT_TYPE);
        let retry_after = header(reqwest::header::RETRY_AFTER).and_then(|v| retry_after_seconds(&v));
        let body = crate::http::read_text(response, crate::http::MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| match e {
                crate::http::BodyError::Transport(e) => transport_error(&e, url),
                other => FetchError::Unreadable(other.to_string()),
            })?;
        let elapsed_ms = started.elapsed().as_millis() as i64;
        net::trace_response(
            "GET",
            url,
            status,
            version,
            content_type.as_deref(),
            body.as_bytes(),
            elapsed_ms,
        );
        Ok(Answer {
            url: url.to_string(),
            status,
            elapsed_ms,
            content_type,
            retry_after,
            body,
        })
    }

    /// `NewznabCapabilitiesProvider.GetCapabilities`: the site's `t=caps`,
    /// kept a week. An `<error>` gives the defaults, as there.
    pub async fn capabilities(&self, indexer: &NabIndexer) -> Result<Arc<Capabilities>, FetchError> {
        match &indexer.engine {
            IndexerEngine::Nab => {}
            IndexerEngine::Cardigann { .. } => {
                return self
                    .cardigann_capabilities(indexer)
                    .map_err(FetchError::Unreadable)
            }
            IndexerEngine::Knaben => return Ok(Arc::new(knaben::capabilities())),
            IndexerEngine::Native => return self.native_capabilities(indexer),
        }
        let key = indexer.settings_json.to_string();
        if let Some((caps, at)) = self.caps.lock().recover().get(&key) {
            if at.elapsed() < CAPS_TTL {
                return Ok(caps.clone());
            }
        }
        let proxy = self.nab_proxy(indexer).await?;
        let answer = self
            .get(&indexer.settings.caps_url(), None, true, proxy.as_deref())
            .await?;
        if answer.status >= 400 {
            return Err(FetchError::Answered(
                Box::new(answer),
                AnswerError::UnexpectedStatus,
            ));
        }
        let caps = match Capabilities::parse_xml(&answer.body) {
            Ok(c) => c,
            Err((Some(_), _)) => Capabilities::default(),
            Err((None, message)) => return Err(FetchError::Unreadable(message)),
        };
        let caps = Arc::new(caps);
        self.caps
            .lock()
            .recover()
            .insert(key, (caps.clone(), Instant::now()));
        Ok(caps)
    }

    /// Forget the capabilities kept (an indexer was saved).
    pub fn clear_capabilities(&self) {
        self.caps.lock().recover().clear();
    }

    /// `HttpIndexerBase.Fetch` and `FetchReleases`: the request the
    /// criteria make, sent and read, the indexer's status kept.
    pub async fn fetch(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Result<Fetched, FetchError> {
        match &indexer.engine {
            IndexerEngine::Nab => {}
            IndexerEngine::Cardigann { .. } => return self.fetch_cardigann(indexer, criteria, now).await,
            IndexerEngine::Knaben => return self.fetch_knaben(indexer, criteria, now).await,
            IndexerEngine::Native => return self.fetch_native(indexer, criteria, now).await,
        }
        // The original fetches them inside `FetchReleases`' `try`: their
        // failure is the indexer's.
        let caps = match self.capabilities(indexer).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("{}: {}", indexer.name, e.message());
                self.record_failure(indexer.id, back_off(&e), now).await;
                return Err(e);
            }
        };
        if criteria.unsupported_by(&caps) {
            tracing::debug!(
                "Search skipped due to unsupported capabilities used: {}",
                indexer.name
            );
            return Ok(Fetched::default());
        }
        let (url, search_type) = request_url(&indexer.settings, &caps, criteria);
        let mut out = Fetched {
            search_type: Some(search_type),
            ..Fetched::default()
        };
        let timeout = indexer
            .query_timeout
            .filter(|t| *t > 0)
            .map(|t| StdDuration::from_secs(t.clamp(MIN_QUERY_TIMEOUT, MAX_QUERY_TIMEOUT) as u64));
        // A search someone waits for: the short wait, unless the indexer
        // sets its own (no FlareSolverr on this path, `nab_proxy`).
        let short = (timeout.is_none() && criteria.short_timeout()).then(|| self.interactive_timeout());
        match self
            .fetch_page(indexer, &caps, &url, timeout.or(short), short.is_some())
            .await
        {
            Ok((answer, releases)) => {
                self.update_cookies(indexer.id, now).await;
                out.queries.push(Query {
                    answer: Some(answer),
                    results: releases.len(),
                });
                out.releases = releases
                    .into_iter()
                    .filter(|r| valid(r, criteria.interactive, &indexer.name))
                    .collect();
                out.complete = true;
                self.record_success(indexer.id).await;
            }
            Err(e) => {
                if let FetchError::Answered(answer, kind) = &e {
                    if !matches!(kind, AnswerError::Feed(FeedError::Auth(_))) {
                        out.queries.push(Query {
                            answer: Some((**answer).clone()),
                            results: 0,
                        });
                    }
                }
                tracing::warn!("{} {}: {}", indexer.name, crate::http::redact(&url), e.message());
                self.record_search_failure(indexer, criteria, &e, now).await;
            }
        }
        let privacy = "private";
        let mut seen = std::collections::HashSet::new();
        for r in &mut out.releases {
            r.complete(indexer.id, &indexer.name, privacy, indexer.priority);
        }
        out.releases.retain(|r| seen.insert(r.guid.clone()));
        Ok(out)
    }

    /// `FetchPage` and `FetchIndexerResponse`: one request and its releases.
    async fn fetch_page(
        &self,
        indexer: &NabIndexer,
        caps: &Capabilities,
        url: &str,
        timeout: Option<StdDuration>,
        short: bool,
    ) -> Result<(Answer, Vec<Release>), FetchError> {
        let interval = *self.rate_limit.read().recover();
        let proxy = self.nab_proxy(indexer).await?;
        let get = || async {
            match self.get(url, timeout, true, proxy.as_deref()).await {
                // The short wait of an interactive search, worded with the
                // time it waited.
                Err(FetchError::Timeout(_)) if short => {
                    Err(cardigann::timed_out(timeout.unwrap_or(INTERACTIVE_TIMEOUT)))
                }
                outcome => outcome,
            }
        };
        // An interactive search's request that times out is asked once
        // more (`Service::execute_with_retries`).
        let mut answer = match get().await {
            Err(FetchError::Timeout(_)) if short => {
                tracing::debug!(
                    "No answer from {} in time, asking again",
                    crate::http::redact(url)
                );
                tokio::time::sleep(interval).await;
                get().await?
            }
            outcome => outcome?,
        };
        // Two more tries on a server error or a time-out, the delay
        // growing from the rate limit.
        for attempt in 0..2u32 {
            if !(answer.status >= 500 || answer.status == 408) {
                break;
            }
            tokio::time::sleep(interval * 2u32.pow(attempt)).await;
            answer = get().await?;
        }
        if answer.status == 429 {
            return Err(FetchError::Answered(
                Box::new(answer),
                AnswerError::TooManyRequests,
            ));
        }
        if answer.status >= 500 {
            return Err(FetchError::Answered(Box::new(answer), AnswerError::Server));
        }
        let is_xml = answer.content_type.as_deref().is_some_and(|c| c.contains("xml"));
        if answer.status >= 400 && !is_xml {
            return Err(FetchError::Answered(
                Box::new(answer),
                AnswerError::UnexpectedStatus,
            ));
        }
        match release::parse_feed(&answer.body, indexer.protocol, url, caps) {
            Ok(releases) => Ok((answer, releases)),
            Err(FeedError::Xml(m)) => Err(FetchError::Unreadable(m)),
            Err(e) => Err(FetchError::Answered(Box::new(answer), AnswerError::Feed(e))),
        }
    }

    async fn status(&self, id: i64) -> store::provider_status::ProviderStatus {
        self.db
            .call(move |c| store::provider_status::provider_status(c, ProviderKind::Indexer, id))
            .await
            .unwrap_or_default()
    }

    /// The indexer's status read, changed and written back in one call to
    /// the database, so two failures at once both count.
    async fn update_status(
        &self,
        id: i64,
        change: impl FnOnce(&mut store::provider_status::ProviderStatus) -> bool + Send + 'static,
    ) {
        let saved = self
            .db
            .call(move |c| {
                let mut status = store::provider_status::provider_status(c, ProviderKind::Indexer, id)?;
                if change(&mut status) {
                    store::provider_status::upsert_provider_status(c, ProviderKind::Indexer, id, &status)?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = saved {
            tracing::warn!("indexer {id}: status not saved: {e:#}");
        }
    }

    /// `RecordSuccess`.
    pub async fn record_success(&self, id: i64) {
        self.update_status(id, status_rules::record_success).await;
    }

    /// `RecordFailure`, escalating; `minimum` is the back-off a limit asks.
    pub async fn record_failure(&self, id: i64, minimum: Duration, now: DateTime<Utc>) {
        self.record_failure_escalating(id, minimum, true, now).await
    }

    /// A search's failure. A time-out under the short wait of an
    /// interactive search does not move the back-off up: an indexer that
    /// always answers after it would climb to hours on interactive
    /// searches alone, and be blocked for RSS and automatic ones too.
    pub(crate) async fn record_search_failure(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        e: &FetchError,
        now: DateTime<Utc>,
    ) {
        self.record_failure_escalating(indexer.id, back_off(e), escalates(indexer, criteria, e), now)
            .await
    }

    async fn record_failure_escalating(
        &self,
        id: i64,
        minimum: Duration,
        escalate: bool,
        now: DateTime<Utc>,
    ) {
        let policy = Policy::indexer(Some(crate::time::process_start()));
        self.update_status(id, move |status| {
            status_rules::record_failure_with(status, now, minimum, escalate, &policy);
            true
        })
        .await;
    }

    /// `UpdateCookies(request.Cookies, Now + 30 days)`: what every answer
    /// leaves in the status row, no cookie for these indexers.
    async fn update_cookies(&self, id: i64, now: DateTime<Utc>) {
        let until = now + Duration::days(30);
        let _ = self
            .db
            .call(move |c| store::prowlarr::set_indexer_cookies(c, id, Some("{}"), Some(until)))
            .await;
    }

    /// The indexer is left alone for now (`GetBlockedProviders`): until when.
    pub async fn blocked_until(&self, id: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let status = self.status(id).await;
        status.disabled_till.filter(|t| *t > now)
    }

    // --- limits

    async fn count_since(&self, indexer: &NabIndexer, now: DateTime<Utc>, events: &'static [i64]) -> i64 {
        let (id, since) = (indexer.id, now - Duration::hours(indexer.interval_hours()));
        self.db
            .call(move |c| store::prowlarr::count_history_since(c, id, since, events))
            .await
            .unwrap_or(0)
    }

    /// `AtQueryLimit`.
    pub async fn at_query_limit(&self, indexer: &NabIndexer, now: DateTime<Utc>) -> bool {
        match indexer.query_limit {
            Some(limit) if indexer.id > 0 && limit > 0 => {
                self.count_since(indexer, now, &[2, 3]).await >= limit
            }
            _ => false,
        }
    }

    /// `AtDownloadLimit`.
    pub async fn at_grab_limit(&self, indexer: &NabIndexer, now: DateTime<Utc>) -> bool {
        match indexer.grab_limit {
            Some(limit) if indexer.id > 0 && limit > 0 => self.count_since(indexer, now, &[1]).await >= limit,
            _ => false,
        }
    }

    /// `CalculateRetryAfter{Query,Download}Limit`: seconds until the oldest
    /// of the last `limit` events leaves the window.
    pub async fn retry_after(&self, indexer: &NabIndexer, now: DateTime<Utc>, grabs: bool) -> i64 {
        let Some(limit) = (if grabs {
            indexer.grab_limit
        } else {
            indexer.query_limit
        })
        .filter(|l| *l > 0) else {
            return 0;
        };
        let events: &'static [i64] = if grabs { &[1] } else { &[2, 3] };
        let hours = indexer.interval_hours();
        let (id, since) = (indexer.id, now - Duration::hours(hours));
        let first = self
            .db
            .call(move |c| store::prowlarr::first_history_since(c, id, since, events, limit))
            .await
            .ok()
            .flatten();
        first
            .and_then(|h| h.instant())
            .map(|t| ((t + Duration::hours(hours)) - now).num_milliseconds() as f64 / 1000.0)
            .map(|s| s.round() as i64)
            .unwrap_or(0)
    }

    // --- history

    async fn append_history(&self, row: HistoryRow) {
        if let Err(e) = self
            .db
            .call(move |c| store::prowlarr::append_history(c, &row))
            .await
        {
            tracing::warn!("history not saved: {e:#}");
        }
    }

    /// `HistoryService.HandleAsync(IndexerQueryEvent)`.
    pub async fn record_query(
        &self,
        indexer_id: i64,
        criteria: &Criteria,
        search_type: &str,
        query: &Query,
        cached: bool,
        now: DateTime<Utc>,
    ) {
        let mut data = BTreeMap::new();
        for (key, value) in criteria.history_fields() {
            if let Some(v) = value {
                data.insert(key.to_string(), v);
            }
        }
        let answer = query.answer.as_ref();
        // A cached answer took no time (`ElapsedTime` 0, `Cached` 1).
        data.insert(
            "elapsedTime".into(),
            if cached {
                "0".into()
            } else {
                answer.map(|a| a.elapsed_ms.to_string()).unwrap_or_default()
            },
        );
        data.insert("query".into(), criteria.search_term.clone().unwrap_or_default());
        data.insert("queryType".into(), search_type.to_string());
        data.insert(
            "categories".into(),
            criteria
                .categories
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
        data.insert("source".into(), criteria.source.clone());
        data.insert("host".into(), criteria.host.clone());
        data.insert(
            "queryResults".into(),
            if answer.is_some() || query.results > 0 {
                query.results.to_string()
            } else {
                String::new()
            },
        );
        data.insert("url".into(), answer.map(|a| a.url.clone()).unwrap_or_default());
        data.insert("cached".into(), if cached { "1" } else { "0" }.into());
        let event = if criteria.is_rss() {
            HistoryEventType::IndexerRss
        } else {
            HistoryEventType::IndexerQuery
        };
        self.append_history(HistoryRow {
            id: 0,
            indexer_id,
            date: store::prowlarr::history_date(now),
            data,
            event_type: Some(event.number()),
            download_id: None,
            successful: answer.is_some_and(|a| a.status == 200),
        })
        .await;
    }

    /// `HistoryService.HandleAsync(IndexerDownloadEvent)`.
    pub async fn record_grab(&self, indexer_id: i64, grab: &Grab<'_>, successful: bool, now: DateTime<Utc>) {
        let mut data = BTreeMap::new();
        data.insert("source".into(), grab.source.to_string());
        data.insert("host".into(), grab.host.to_string());
        data.insert(
            "grabMethod".into(),
            if grab.redirect { "Redirect" } else { "Proxy" }.to_string(),
        );
        data.insert("grabTitle".into(), grab.title.to_string());
        data.insert("url".into(), grab.url.to_string());
        if grab.elapsed_ms > 0 {
            data.insert("elapsedTime".into(), grab.elapsed_ms.to_string());
        }
        if let Some(info) = grab.info_url.filter(|u| !u.trim().is_empty()) {
            data.insert("infoUrl".into(), info.to_string());
        }
        if let Some(client) = grab.download_client {
            data.insert("downloadClient".into(), client.to_string());
            data.insert("downloadClientName".into(), client.to_string());
        }
        if let Some(published) = grab.published {
            data.insert("publishedDate".into(), crate::time::format_utc(published));
        }
        self.append_history(HistoryRow {
            id: 0,
            indexer_id,
            date: store::prowlarr::history_date(now),
            data,
            event_type: Some(HistoryEventType::ReleaseGrabbed.number()),
            // The original keeps the client's id in the event, not the row.
            download_id: None,
            successful,
        })
        .await;
        let listener = self.grab_listener.read().recover().clone();
        if let Some(listener) = listener {
            let indexer = self
                .db
                .call(move |c| store::providers::get_provider(c, ProviderKind::Indexer, indexer_id))
                .await
                .ok()
                .flatten();
            let release = grab.release;
            listener(super::notifications::GrabEvent {
                indexer_id,
                indexer_tags: indexer.as_ref().map(|p| p.tags.clone()).unwrap_or_default(),
                successful,
                source: grab.source.to_string(),
                host: grab.host.to_string(),
                redirect: grab.redirect,
                trigger: super::notifications::GrabTrigger::of_source(grab.source),
                download_client: grab.download_client.map(str::to_string),
                download_client_type: grab.download_client_type.map(str::to_string),
                download_id: grab.download_id.map(str::to_string),
                title: grab.title.to_string(),
                indexer: indexer.map(|p| p.name).unwrap_or_default(),
                size: release.and_then(|r| r.size),
                categories: release
                    .map(|r| r.categories.iter().filter_map(|c| c.name.clone()).collect())
                    .unwrap_or_default(),
                genres: release.map(|r| r.genres.clone()).unwrap_or_default(),
                flags: release
                    .map(|r| r.flags.iter().map(|f| f.0.to_string()).collect())
                    .unwrap_or_default(),
                publish_date: release.and_then(|r| r.publish_date),
            })
            .await;
        }
    }

    // --- the search across indexers

    /// The indexers of the personality, by id.
    pub async fn indexers(&self) -> anyhow::Result<Vec<Provider>> {
        let mut all = self
            .db
            .call(|c| store::providers::list_providers(c, ProviderKind::Indexer))
            .await?;
        all.sort_by_key(|p| p.id);
        Ok(all)
    }

    /// `ReleaseSearchService.Dispatch` and `DispatchIndexer`: the enabled
    /// indexers the criteria name (by id, `-1` for Usenet, `-2` for
    /// torrents) and that have one of their categories, searched together;
    /// each one's releases filtered by category, age and size, each query
    /// written to the history. `Err` when an interactive search names
    /// indexers none of which is enabled.
    pub async fn search(
        self: &Arc<Self>,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Result<Vec<Release>, SearchError> {
        let all = self
            .indexers()
            .await
            .map_err(|e| SearchError::Failed(FetchError::Unreadable(e.to_string())))?;
        // `IndexerFactory.Enabled()`: the enabled ones not in a back-off.
        let blocked: std::collections::HashSet<i64> = self
            .db
            .call(|c| store::provider_status::provider_statuses(c, ProviderKind::Indexer))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, s)| s.disabled_till.is_some_and(|t| t > now))
            .map(|(id, _)| id)
            .collect();
        let enabled: Vec<&Provider> = all
            .iter()
            .filter(|p| p.attributes["enable"].as_bool().unwrap_or(false))
            .filter(|p| {
                let out = blocked.contains(&p.id);
                if out {
                    tracing::debug!("Temporarily ignoring indexer {} due to recent failures.", p.name);
                }
                !out
            })
            .collect();
        let mut chosen: Vec<&Provider> = enabled.clone();
        if !criteria.indexer_ids.is_empty() {
            chosen.retain(|p| {
                let protocol = protocol_of(p);
                criteria.indexer_ids.contains(&p.id)
                    || (criteria.indexer_ids.contains(&-1) && protocol == Some(Protocol::Usenet))
                    || (criteria.indexer_ids.contains(&-2) && protocol == Some(Protocol::Torrent))
            });
            if criteria.interactive && chosen.is_empty() {
                return Err(SearchError::Unavailable(
                    "Search failed due to all selected indexers being unavailable".into(),
                ));
            }
        }
        // `ProviderFactory.Active()`: an indexer whose settings do not
        // validate is left out.
        let nab: Vec<NabIndexer> = chosen
            .iter()
            .filter(|p| super::validators::settings_valid(p))
            .filter_map(|p| NabIndexer::from_provider(p))
            .collect();
        let mut searched = Vec::new();
        for indexer in nab {
            if !criteria.categories.is_empty() {
                // Capabilities that cannot be fetched end the search, as
                // the original's exception does.
                let caps = self.capabilities(&indexer).await.map_err(SearchError::Failed)?;
                if caps.categories.supported(&criteria.categories).is_empty() {
                    continue;
                }
            }
            searched.push(indexer);
        }
        // Every indexer at once, their releases in the indexers' order.
        let mut tasks = tokio::task::JoinSet::new();
        for (n, indexer) in searched.into_iter().enumerate() {
            let (service, criteria) = (self.clone(), criteria.clone());
            tasks.spawn(async move { (n, service.dispatch_one(&indexer, &criteria, now).await) });
        }
        let mut results = Vec::new();
        while let Some(done) = tasks.join_next().await {
            match done {
                Ok(r) => results.push(r),
                Err(e) => tracing::error!("an indexer's search failed: {e}"),
            }
        }
        results.sort_by_key(|(n, _)| *n);
        let mut releases: Vec<Release> = results.into_iter().flat_map(|(_, r)| r).collect();
        // `DeDupeReleases`: one per guid, the indexer of the best priority.
        let mut order: Vec<Option<String>> = Vec::new();
        let mut best: HashMap<Option<String>, Release> = HashMap::new();
        for r in releases.drain(..) {
            match best.get(&r.guid) {
                None => {
                    order.push(r.guid.clone());
                    best.insert(r.guid.clone(), r);
                }
                Some(kept) if r.indexer_priority < kept.indexer_priority => {
                    best.insert(r.guid.clone(), r);
                }
                Some(_) => {}
            }
        }
        Ok(order.into_iter().filter_map(|g| best.remove(&g)).collect())
    }

    /// `DispatchIndexer`.
    async fn dispatch_one(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Vec<Release> {
        if self.at_query_limit(indexer, now).await {
            return Vec::new();
        }
        let key = self.search_key(indexer, criteria);
        let hit = key.as_ref().and_then(|k| self.cached_search(indexer.id, k));
        let cached = hit.is_some();
        let fetched = match hit {
            Some(f) => {
                tracing::debug!("{}: answered from the search cache", indexer.name);
                Ok(f)
            }
            None => self.fetch(indexer, criteria, now).await,
        };
        let fetched = match fetched {
            Ok(f) => {
                if let Some(k) = key.filter(|_| !cached) {
                    self.keep_search(indexer.id, k, f.clone());
                }
                f
            }
            Err(e) => {
                tracing::error!("Error while searching for {}: {}", indexer.name, e.message());
                let empty = Query {
                    answer: None,
                    results: 0,
                };
                self.record_query(indexer.id, criteria, &criteria.search_type, &empty, false, now)
                    .await;
                return Vec::new();
            }
        };
        let mut releases = fetched.releases;
        if !criteria.categories.is_empty() {
            if let Ok(caps) = self.capabilities(indexer).await {
                let expanded = caps.categories.expand_query_categories(&criteria.categories);
                releases.retain(|r| {
                    r.categories.is_empty() || r.categories.iter().any(|c| expanded.contains(&c.id))
                });
            }
        }
        // An age past what a date holds: older than any release, so none
        // is old enough and all are recent enough.
        let cutoff = |days: i64| Duration::try_days(days).and_then(|d| now.checked_sub_signed(d));
        if let Some(days) = criteria.min_age.filter(|d| *d > 0) {
            match cutoff(days as i64) {
                Some(cutoff) => releases.retain(|r| r.publish_date.is_none_or(|d| d <= cutoff)),
                None => releases.retain(|r| r.publish_date.is_none()),
            }
        }
        if let Some(days) = criteria.max_age.filter(|d| *d > 0) {
            if let Some(cutoff) = cutoff(days as i64) {
                releases.retain(|r| r.publish_date.is_some_and(|d| d >= cutoff));
            }
        }
        if let Some(min) = criteria.min_size.filter(|s| *s > 0) {
            releases.retain(|r| r.size.is_some_and(|s| s >= min));
        }
        if let Some(max) = criteria.max_size.filter(|s| *s > 0) {
            releases.retain(|r| r.size.is_some_and(|s| s <= max));
        }
        let search_type = fetched
            .search_type
            .clone()
            .unwrap_or_else(|| criteria.search_type.clone());
        for query in &fetched.queries {
            self.record_query(indexer.id, criteria, &search_type, query, cached, now)
                .await;
        }
        releases
    }

    // --- the search cache

    /// How long an indexer's answer to a search is kept; zero turns the
    /// cache off and empties it.
    pub fn set_search_cache(&self, ttl: StdDuration) {
        let mut cache = self.searches.lock().recover();
        cache.ttl = ttl;
        cache.entries.clear();
    }

    /// What the cache keys a search by, `None` when it is not kept: the
    /// cache is off, or the search is an RSS fetch. The indexer's stored
    /// settings, name and priority (baked into its releases) are in it, so
    /// an edit, even one saved while a search runs, misses what was kept
    /// before; so is every criterion that can change the answer, but who
    /// asked (`source`, `host`) and which indexers (the key carries one).
    /// What else the fetch reads is in it too: the indexer's tags and the
    /// proxies' generation (the proxy of its tags), and for a Cardigann
    /// indexer the definitions' generation.
    fn search_key(&self, indexer: &NabIndexer, criteria: &Criteria) -> Option<String> {
        let (proxies, definitions) = {
            let cache = self.searches.lock().recover();
            if cache.ttl.is_zero() || criteria.is_rss() {
                return None;
            }
            let definitions = match indexer.engine {
                IndexerEngine::Cardigann { .. } => Some(cache.definitions),
                _ => None,
            };
            (cache.proxies, definitions)
        };
        // An application's interactive search waits less, and asks for
        // the same releases: its answer is the automatic search's.
        let asked = Criteria {
            source: String::new(),
            host: String::new(),
            indexer_ids: Vec::new(),
            app_interactive: false,
            ..criteria.clone()
        };
        Some(format!(
            "{} {} {} {} {:?} {proxies} {definitions:?} {asked:?}",
            indexer.implementation, indexer.name, indexer.priority, indexer.settings_json, indexer.tags
        ))
    }

    fn cached_search(&self, indexer_id: i64, key: &str) -> Option<Fetched> {
        let cache = self.searches.lock().recover();
        let ttl = cache.ttl;
        cache
            .entries
            .get(&(indexer_id, key.to_string()))
            .filter(|(_, at)| at.elapsed() < ttl)
            .map(|(f, _)| f.clone())
    }

    /// Keep a fetch that every request of was answered and read; an error,
    /// a time-out, a partial answer or a skipped search is not kept.
    /// The answers' bodies are not kept: a hit's history reads only their
    /// URL, status and count.
    fn keep_search(&self, indexer_id: i64, key: String, mut fetched: Fetched) {
        if !fetched.complete || fetched.queries.is_empty() {
            return;
        }
        for answer in fetched.queries.iter_mut().filter_map(|q| q.answer.as_mut()) {
            answer.body = String::new();
        }
        let mut cache = self.searches.lock().recover();
        let ttl = cache.ttl;
        if ttl.is_zero() {
            return;
        }
        cache.entries.retain(|_, (_, at)| at.elapsed() < ttl);
        while cache.entries.len() >= SEARCH_CACHE_ENTRIES {
            let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            cache.entries.remove(&oldest);
        }
        cache.entries.insert((indexer_id, key), (fetched, Instant::now()));
    }

    /// `CacheManager.ClearExpired` (`ClearExpiredCacheCommand`, every
    /// five minutes): the expired entries of the caches that expire
    /// dropped, the capabilities', the searches' and the releases kept for
    /// a grab, so that they do not stay in memory while nobody searches.
    pub fn clear_expired(&self) {
        self.clear_expired_at(Instant::now());
    }

    /// [`Service::clear_expired`] as of `now`.
    fn clear_expired_at(&self, now: Instant) {
        let live = |at: &Instant, ttl: StdDuration| now.saturating_duration_since(*at) < ttl;
        self.caps.lock().recover().retain(|_, (_, at)| live(at, CAPS_TTL));
        self.releases
            .lock()
            .recover()
            .retain(|_, (_, at)| live(at, RELEASE_TTL));
        let mut searches = self.searches.lock().recover();
        let ttl = searches.ttl;
        searches.entries.retain(|_, (_, at)| live(at, ttl));
    }

    // --- the releases of Prowlarr's own search

    /// Keep the releases of a Prowlarr search for a grab, half an hour.
    pub fn remember(&self, releases: &[Release]) {
        let mut cache = self.releases.lock().recover();
        cache.retain(|_, (_, at)| at.elapsed() < RELEASE_TTL);
        let now = Instant::now();
        for release in releases {
            let key = format!(
                "{}_{}",
                release.indexer_id,
                release.guid.as_deref().unwrap_or_default()
            );
            cache.insert(key, (release.clone(), now));
        }
    }

    /// A release of Prowlarr's search, by indexer and guid.
    pub fn remembered(&self, indexer_id: i64, guid: &str) -> Option<Release> {
        let key = format!("{indexer_id}_{guid}");
        self.releases
            .lock()
            .recover()
            .get(&key)
            .filter(|(_, at)| at.elapsed() < RELEASE_TTL)
            .map(|(r, _)| r.clone())
    }

    // --- downloads

    /// `HttpIndexerBase.Download`: the file at an indexer's link, following
    /// up to five redirects; a magnet comes back as its own text.
    pub async fn download_file(
        &self,
        indexer: &NabIndexer,
        link: &str,
    ) -> Result<(Vec<u8>, i64), DownloadError> {
        if link.starts_with("magnet:") {
            return Ok((link.as_bytes().to_vec(), 0));
        }
        let started = Instant::now();
        let mut url = link.to_string();
        let mut chain = vec![url.clone()];
        let client = match self.nab_proxy(indexer).await {
            Ok(Some(address)) => {
                self.proxied(&address)
                    .map_err(|e| DownloadError::Failed(e.message()))?
                    .1
            }
            Ok(None) => self.no_redirect.clone(),
            Err(e) => return Err(DownloadError::Failed(e.message())),
        };
        loop {
            self.wait_turn(&url).await;
            let response = client
                .get(self.target(&url))
                .send()
                .await
                .map_err(|e| DownloadError::Failed(transport_error(&e, &url).message()))?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        DownloadError::Failed(
                            "Remote website tried to redirect without providing a location.".into(),
                        )
                    })?;
                if location.starts_with("magnet:") {
                    return Ok((location.into_bytes(), 0));
                }
                url = reqwest::Url::parse(&url)
                    .and_then(|base| base.join(&location))
                    .map(|u| u.to_string())
                    .unwrap_or(location);
                chain.push(url.clone());
                if chain.len() > MAX_REDIRECTS {
                    return Err(DownloadError::Failed(format!(
                        "Too many download redirections were attempted for {}",
                        chain
                            .iter()
                            .map(|u| crate::http::redact(u))
                            .collect::<Vec<_>>()
                            .join(" -> ")
                    )));
                }
                continue;
            }
            let html = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|c| c.to_ascii_lowercase().contains("text/html"));
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(retry_after_seconds);
            let data = crate::http::read_body(response, MAX_DOWNLOAD_BYTES)
                .await
                .map_err(|e| match e {
                    crate::http::BodyError::Transport(e) => {
                        DownloadError::Failed(transport_error(&e, &url).message())
                    }
                    crate::http::BodyError::TooLarge { limit } => DownloadError::Failed(format!(
                        "Download failed: the file is larger than {} MiB",
                        limit / (1024 * 1024)
                    )),
                })?;
            if status == 404 {
                return Err(DownloadError::Unavailable("Download failed".into()));
            }
            if status == 429 {
                return Err(DownloadError::TooManyRequests(
                    "Download failed".into(),
                    retry_after,
                ));
            }
            if status >= 400 || html {
                return Err(DownloadError::Failed("Download failed".into()));
            }
            if indexer.protocol == Protocol::Torrent
                && !data.starts_with(b"magnet:")
                && crate::torrent::info_hash(&data).is_none()
            {
                return Err(DownloadError::Failed(
                    "Invalid torrent file contents. Reason: the file is not a torrent".into(),
                ));
            }
            return Ok((data, started.elapsed().as_millis() as i64));
        }
    }

    /// `NewznabController.GetDownload` past its checks: a Usenet indexer,
    /// or one set to redirect, sends the client to the indexer's link;
    /// another one's file is fetched and served. The grab is written to
    /// the history either way.
    pub async fn serve_download(
        &self,
        indexer: &NabIndexer,
        link: &str,
        source: &str,
        host: &str,
        title: &str,
        now: DateTime<Utc>,
    ) -> Result<Downloaded, DownloadError> {
        let mut grab = Grab {
            source,
            host,
            title,
            url: link,
            redirect: false,
            elapsed_ms: 0,
            info_url: None,
            download_client: None,
            published: None,
            release: None,
            download_client_type: None,
            download_id: None,
        };
        if indexer.protocol == Protocol::Usenet || indexer.redirect {
            grab.redirect = true;
            self.record_grab(indexer.id, &grab, true, now).await;
            return Ok(Downloaded::Redirect(link.to_string()));
        }
        let fetched = match &indexer.engine {
            IndexerEngine::Nab => self.download_file(indexer, link).await,
            IndexerEngine::Cardigann { .. } => self.download_cardigann(indexer, link, now).await,
            IndexerEngine::Native => self.download_native(indexer, link, now).await,
            IndexerEngine::Knaben => {
                let mut request = cardigann_http::Request::new(cardigann_http::Method::Get, link);
                request.allow_auto_redirect = false;
                self.download_request(indexer, &mut request, StdDuration::from_secs(2), now)
                    .await
            }
        };
        match fetched {
            Ok((data, elapsed)) => {
                self.record_success(indexer.id).await;
                grab.elapsed_ms = elapsed;
                self.record_grab(indexer.id, &grab, true, now).await;
                if data.starts_with(b"magnet:") {
                    return Ok(Downloaded::Redirect(String::from_utf8_lossy(&data).into_owned()));
                }
                Ok(Downloaded::File(data))
            }
            Err(e) => {
                match &e {
                    DownloadError::Unavailable(_) => {}
                    DownloadError::TooManyRequests(_, retry) => {
                        self.record_failure(indexer.id, retry.unwrap_or_else(Duration::zero), now)
                            .await;
                    }
                    DownloadError::Failed(_) => self.record_failure(indexer.id, Duration::zero(), now).await,
                }
                self.record_grab(indexer.id, &grab, false, now).await;
                Err(e)
            }
        }
    }

    // --- the test

    /// `IndexerFactory.Test`: the connection test. A stored indexer
    /// (id > 0) remembers how it went: any failure is a failure, recorded
    /// with no minimum back-off, and a pass clears the back-off.
    pub async fn test(&self, indexer: &NabIndexer, now: DateTime<Utc>) -> Vec<String> {
        let failures = self.test_connection(indexer).await;
        if indexer.id > 0 {
            if failures.is_empty() {
                self.record_success(indexer.id).await;
            } else {
                self.record_failure(indexer.id, Duration::zero(), now).await;
            }
        }
        failures
    }

    /// `HttpIndexerBase.TestConnection` and `Newznab.TestCapabilities`:
    /// the failures, worded as the original words them.
    async fn test_connection(&self, indexer: &NabIndexer) -> Vec<String> {
        if indexer.engine == IndexerEngine::Native {
            return self.test_native(indexer).await;
        }
        if indexer.engine != IndexerEngine::Nab {
            return self.test_http(indexer).await;
        }
        self.clear_capabilities();
        let caps = match self.capabilities(indexer).await {
            Ok(c) => c,
            Err(e) => return vec![test_failure(&e)],
        };
        let criteria = Criteria {
            search_type: "search".into(),
            ..Criteria::default()
        };
        let (url, _) = request_url(&indexer.settings, &caps, &criteria);
        match self.fetch_page(indexer, &caps, &url, None, false).await {
            Ok((_, releases)) if releases.is_empty() => {
                return vec!["Query successful, but no results were returned from your indexer. This may be an issue with the indexer, your indexer category settings, or other indexer settings such as search freeleech only etc. See the FAQ for details.".into()];
            }
            Ok(_) => {}
            Err(e) => return vec![test_failure(&e)],
        }
        let any = |list: &[String], names: &[&str]| names.iter().any(|n| list.iter().any(|p| p == n));
        let all = |list: &[String], names: &[&str]| names.iter().all(|n| list.iter().any(|p| p == n));
        if caps.search.iter().any(|p| p == "q")
            || any(&caps.movie, &["q", "imdbId", "tmdbId", "traktId"])
            || (any(&caps.tv, &["q", "tvdbId", "imdbId", "tmdbId", "rId"])
                && all(&caps.tv, &["season", "ep"]))
            || any(&caps.music, &["q", "artist", "album"])
            || any(&caps.book, &["q", "author", "title"])
        {
            return Vec::new();
        }
        vec!["This indexer does not support searching for tv, music, or movies :(. Tell your indexer staff to enable this or force add the indexer by disabling search, adding the indexer and then enabling it again.".into()]
    }
}

/// What a grab writes to the history.
pub struct Grab<'a> {
    pub source: &'a str,
    pub host: &'a str,
    pub title: &'a str,
    pub url: &'a str,
    pub redirect: bool,
    pub elapsed_ms: i64,
    pub info_url: Option<&'a str>,
    pub download_client: Option<&'a str>,
    pub published: Option<DateTime<Utc>>,
    /// A grab from Prowlarr's search: its release, the client's kind and
    /// the id it gave, for the notifications.
    pub release: Option<&'a Release>,
    pub download_client_type: Option<&'a str>,
    pub download_id: Option<&'a str>,
}

/// The protocol of a stored indexer, for those this milestone knows.
pub fn protocol_of(p: &Provider) -> Option<Protocol> {
    match p.attributes["protocol"].as_str() {
        Some("usenet") => return Some(Protocol::Usenet),
        Some("torrent") => return Some(Protocol::Torrent),
        _ => {}
    }
    match p.implementation.as_str() {
        "Newznab" => Some(Protocol::Usenet),
        "Torznab" => Some(Protocol::Torrent),
        other => super::natives::site(other, &p.settings).map(|s| s.spec().protocol),
    }
}

/// `HttpIndexerBase.IsValidRelease`: a title always; a size and a category
/// too unless the search is interactive.
pub(crate) fn valid(r: &Release, interactive: bool, indexer: &str) -> bool {
    if r.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        tracing::error!("Invalid Release from indexer: {indexer}. No title provided.");
        return false;
    }
    if interactive {
        return true;
    }
    if r.size.is_none() {
        tracing::warn!("Invalid Release from indexer: {indexer}. No size provided.");
        return false;
    }
    if r.categories.is_empty() {
        tracing::warn!(
            "Invalid Release: '{}' from indexer: {indexer}. No categories provided.",
            r.title.as_deref().unwrap_or("")
        );
        return false;
    }
    true
}

/// The back-off a failure asks: the indexer's `Retry-After` (an hour when
/// it names none) on a 429, an hour on a request limit, the escalation's
/// otherwise.
/// Whether a search's failure moves the indexer's back-off up: not a
/// time-out under the short wait ([`Service::record_search_failure`]).
fn escalates(indexer: &NabIndexer, criteria: &Criteria, e: &FetchError) -> bool {
    let short = criteria.short_timeout()
        && indexer.query_timeout.filter(|t| *t > 0).is_none()
        && matches!(e, FetchError::Timeout(_));
    !short
}

pub(crate) fn back_off(e: &FetchError) -> Duration {
    match e {
        FetchError::Answered(a, AnswerError::TooManyRequests) => a
            .retry_after
            .filter(|r| *r > Duration::zero())
            .unwrap_or(Duration::hours(1)),
        FetchError::Answered(_, AnswerError::Feed(FeedError::RequestLimit)) => Duration::hours(1),
        _ => Duration::zero(),
    }
}

/// A `Retry-After` in seconds, at most a year: a larger number is the
/// indexer's mistake, not a wait.
fn retry_after_seconds(value: &str) -> Option<Duration> {
    let seconds = value.trim().parse::<i64>().ok()?;
    Duration::try_seconds(seconds.clamp(0, 366 * 24 * 3600))
}

fn transport_error(e: &reqwest::Error, url: &str) -> FetchError {
    match crate::indexers::IndexerError::from_reqwest(e, url) {
        crate::indexers::IndexerError::Timeout(m) => FetchError::Timeout(m),
        other => FetchError::Transport(other.exception_message()),
    }
}

/// The exception a failed `t=caps` lets out of `IndexerFactory.Create` and
/// `Update` (`NewznabCapabilitiesProvider.FetchCapabilities` rethrows what
/// the request or the XML threw): its message and its .NET type, for the
/// save it fails.
pub fn capabilities_exception(e: &FetchError) -> (String, &'static str) {
    match e {
        FetchError::Answered(a, _) => (
            format!(
                "HTTP request failed: [{}:{}] [GET] at [{}]",
                a.status,
                super::applications::status_name(a.status),
                crate::http::redact(&a.url)
            ),
            "NzbDrone.Common.Http.HttpException",
        ),
        FetchError::Timeout(m) => (m.clone(), "System.Threading.Tasks.TaskCanceledException"),
        FetchError::Transport(m) => (m.clone(), "System.Net.Http.HttpRequestException"),
        FetchError::Unreadable(m) => (m.clone(), "System.Xml.XmlException"),
    }
}

/// `TestConnection`'s failure for an error.
pub(crate) fn test_failure(e: &FetchError) -> String {
    match e {
        FetchError::Answered(_, AnswerError::Feed(FeedError::Auth(m))) => {
            format!("Indexer returned result for RSS URL, Credentials appears to be invalid. Response: {m}")
        }
        FetchError::Answered(_, AnswerError::Feed(FeedError::Unsupported(m))) => format!("Indexer feed is not supported: {m}"),
        FetchError::Answered(_, AnswerError::Feed(other)) => format!("Unable to connect to indexer. {}", other.message()),
        FetchError::Answered(_, AnswerError::Indexer(m)) => format!("Unable to connect to indexer. {m}"),
        FetchError::Answered(_, AnswerError::Cloudflare) => e.message(),
        FetchError::Answered(_, AnswerError::Server) => format!(
            "Unable to connect to indexer, indexer's server is unavailable. Try again later. {}",
            e.message()
        ),
        FetchError::Answered(..) => format!(
            "Unable to connect to indexer, check the log above the ValidationFailure for more details. {}",
            e.message()
        ),
        FetchError::Timeout(m) => format!("Unable to connect to indexer, possibly due to a timeout. Try again or check your network settings. {m}"),
        FetchError::Transport(m) => format!("Unable to connect to indexer. This is typically caused by DNS/SSL issues. Check DNS settings, ensure IPv6 is working or disabled, consider using different DNS servers, or try a VPN/proxy if needed. See: 'https://wiki.servarr.com/prowlarr/troubleshooting#dns-ssl-connection-issues' {m}"),
        FetchError::Unreadable(m) => format!("Unable to connect to indexer, check the log above the ValidationFailure for more details. {m}"),
    }
}

impl Service {
    /// `DownloadClientProvider.GetDownloadClient`: the indexer's own client
    /// when it names one, else the enabled ones of the protocol, the best
    /// priority first, in turn.
    pub fn pick_client<'a>(
        &self,
        clients: &'a [crate::downloadclients::DownloadClientDefinition],
        protocol: Protocol,
        indexer: &NabIndexer,
    ) -> Result<&'a crate::downloadclients::DownloadClientDefinition, GrabError> {
        let wanted = match protocol {
            Protocol::Usenet => crate::model::Protocol::Usenet,
            Protocol::Torrent => crate::model::Protocol::Torrent,
        };
        let available: Vec<&crate::downloadclients::DownloadClientDefinition> = clients
            .iter()
            .filter(|c| c.enable && c.protocol() == wanted)
            .collect();
        if available.is_empty() {
            let name = match protocol {
                Protocol::Usenet => "Usenet",
                Protocol::Torrent => "Torrent",
            };
            return Err(GrabError::NoClient(format!(
                "{name} Download client isn't configured yet"
            )));
        }
        if indexer.download_client_id > 0 {
            return available
                .into_iter()
                .find(|c| c.id == indexer.download_client_id)
                .ok_or_else(|| {
                    GrabError::NoClient("Indexer specified download client is not available".into())
                });
        }
        let best = available.iter().map(|c| c.priority).min().unwrap_or(1);
        let mut first: Vec<&crate::downloadclients::DownloadClientDefinition> =
            available.into_iter().filter(|c| c.priority == best).collect();
        first.sort_by_key(|c| c.id);
        let mut last = self.last_client.lock().recover();
        let previous = last.get(protocol.as_str()).copied().unwrap_or(0);
        let chosen = first
            .iter()
            .find(|c| c.id > previous)
            .copied()
            .unwrap_or(first[0]);
        last.insert(protocol.as_str().to_string(), chosen.id);
        Ok(chosen)
    }

    /// `DownloadService.SendReportToClient`: the release to the client,
    /// its link (redirect) or its file fetched through the indexer, the
    /// grab written to the history.
    #[allow(clippy::too_many_arguments)]
    pub async fn grab(
        &self,
        release: &Release,
        indexer: &NabIndexer,
        client: &crate::downloadclients::DownloadClientDefinition,
        context: &crate::downloadclients::ClientContext,
        source: &str,
        host: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<String>, GrabError> {
        use crate::downloadclients::{Client, GrabRequest};
        let redirect = indexer.redirect;
        let info = crate::indexers::ReleaseInfo {
            guid: release.guid.clone().unwrap_or_default(),
            title: release.title.clone().unwrap_or_default(),
            size: release.size.unwrap_or(0),
            download_url: release.download_url.clone(),
            info_url: release.info_url.clone(),
            indexer_id: release.indexer_id,
            indexer: release.indexer.clone(),
            protocol: match release.protocol {
                Protocol::Usenet => crate::model::Protocol::Usenet,
                Protocol::Torrent => crate::model::Protocol::Torrent,
            },
            publish_date: release.publish_date.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
            ..Default::default()
        };
        let request = GrabRequest {
            release: &info,
            recent: true,
            seed: None,
            source: crate::decision::ReleaseSource::InteractiveSearch,
            noun: "release",
        };
        let bound = Client::new(client, context);
        let title = release.title.clone().unwrap_or_default();
        let link = release.download_url.clone().unwrap_or_default();
        let outcome: Result<String, GrabError> = async {
            match release.protocol {
                Protocol::Usenet => {
                    if redirect {
                        // A client that cannot fetch a link gets the file.
                        match bound.add_nzb_link(&request, &link).await {
                            Err(crate::downloadclients::ClientError::NotSupported(_)) => {}
                            other => return other.map_err(client_error),
                        }
                    }
                    let (nzb, _) = self.download_file(indexer, &link).await.map_err(download_error)?;
                    let filename = format!("{}.nzb", clean_file_name(&title));
                    bound
                        .add_nzb(&request, &filename, nzb)
                        .await
                        .map_err(client_error)
                }
                Protocol::Torrent => {
                    let magnet = release
                        .torrent
                        .as_ref()
                        .and_then(|t| t.magnet_url.clone())
                        .filter(|m| !m.trim().is_empty())
                        .or_else(|| link.starts_with("magnet:").then(|| link.clone()));
                    if let Some(magnet) = magnet {
                        let hash = crate::torrent::magnet_info_hash(&magnet).unwrap_or_default();
                        return bound
                            .add_magnet(&request, &hash, &magnet)
                            .await
                            .map_err(client_error);
                    }
                    let (data, _) = self.download_file(indexer, &link).await.map_err(download_error)?;
                    if data.starts_with(b"magnet:") {
                        let magnet = String::from_utf8_lossy(&data).into_owned();
                        let hash = crate::torrent::magnet_info_hash(&magnet).unwrap_or_default();
                        return bound
                            .add_magnet(&request, &hash, &magnet)
                            .await
                            .map_err(client_error);
                    }
                    let hash = crate::torrent::info_hash(&data).unwrap_or_default();
                    let filename = format!("{}.torrent", clean_file_name(&title));
                    bound
                        .add_torrent(&request, &hash, &filename, data)
                        .await
                        .map_err(client_error)
                }
            }
        }
        .await;
        let grab = Grab {
            source,
            host,
            title: &title,
            url: &link,
            redirect,
            elapsed_ms: 0,
            info_url: release.info_url.as_deref(),
            download_client: Some(&client.name),
            published: release.publish_date,
            release: Some(release),
            download_client_type: Some(client.kind.display_name()),
            download_id: match &outcome {
                Ok(id) if !id.is_empty() => Some(id.as_str()),
                _ => None,
            },
        };
        match &outcome {
            Ok(_) => {
                self.record_success(indexer.id).await;
                self.record_grab(indexer.id, &grab, true, now).await;
            }
            Err(GrabError::Download(_)) => {
                self.record_failure(indexer.id, Duration::zero(), now).await;
                self.record_grab(indexer.id, &grab, false, now).await;
            }
            Err(GrabError::Rejected(_)) => self.record_grab(indexer.id, &grab, false, now).await,
            Err(_) => {}
        }
        outcome.map(Some)
    }
}

fn client_error(e: crate::downloadclients::ClientError) -> GrabError {
    match e {
        crate::downloadclients::ClientError::Rejected(m) => GrabError::Rejected(m),
        other => GrabError::Other(other.message().to_string()),
    }
}

fn download_error(e: DownloadError) -> GrabError {
    match e {
        DownloadError::Unavailable(m) | DownloadError::TooManyRequests(m, _) | DownloadError::Failed(m) => {
            GrabError::Download(m)
        }
    }
}

/// `StringUtil.CleanFileName`: the characters a file name cannot hold.
fn clean_file_name(name: &str) -> String {
    let mut out = name.replace(": ", " - ");
    for (bad, good) in [
        ("\\", "+"),
        ("/", "+"),
        ("<", ""),
        (">", ""),
        ("?", "!"),
        ("*", "-"),
        (":", "-"),
        ("|", ""),
        ("\"", ""),
    ] {
        out = out.replace(bad, good);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexer(query_timeout: Option<i64>) -> NabIndexer {
        NabIndexer::from_provider(&Provider {
            kind: ProviderKind::Indexer,
            id: 1,
            name: "i".into(),
            implementation: "Torznab".into(),
            config_contract: "TorznabSettings".into(),
            settings: serde_json::json!({
                "baseUrl": "https://torznab.invalid/",
                "baseSettings": {"queryTimeout": query_timeout},
            }),
            tags: Vec::new(),
            attributes: serde_json::json!({"enable": true}),
        })
        .unwrap()
    }

    /// Only a time-out under the short wait keeps the back-off where it
    /// is: an automatic search's, one under the indexer's own Query
    /// Timeout, and any other error move it up as before.
    #[test]
    fn only_a_short_timeout_leaves_the_back_off_where_it_is() {
        let timeout = FetchError::Timeout("t".into());
        let other = FetchError::Transport("t".into());
        let app = Criteria {
            app_interactive: true,
            ..Criteria::default()
        };
        let own = Criteria {
            interactive: true,
            ..Criteria::default()
        };
        assert!(!escalates(&indexer(None), &app, &timeout));
        assert!(!escalates(&indexer(None), &own, &timeout));
        assert!(escalates(&indexer(None), &Criteria::default(), &timeout));
        assert!(escalates(&indexer(Some(30)), &app, &timeout));
        assert!(escalates(&indexer(None), &app, &other));
    }

    /// `ClearExpiredCache` drops what expired from the search cache and
    /// from the releases kept for a grab, and keeps what has not.
    #[test]
    fn clearing_expired_cache_drops_the_expired_and_keeps_the_live() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let db = Db::open_in_memory_for(crate::Personality::Prowlarr).unwrap();
        let service = Service::new(db, reqwest::Client::new(), reqwest::Client::new());
        // Stored now, swept as of later: an `Instant` cannot go back
        // before the machine's start.
        let stored = Instant::now();
        let later = stored + RELEASE_TTL + StdDuration::from_secs(60);
        let ago = |secs: u64| later - StdDuration::from_secs(secs);
        let release = |guid: &str| Release {
            indexer_id: 1,
            guid: Some(guid.into()),
            ..Release::new(Protocol::Torrent)
        };
        {
            let mut releases = service.releases.lock().recover();
            releases.insert("1_old".into(), (release("old"), stored));
            releases.insert("1_new".into(), (release("new"), ago(60)));
        }
        {
            let mut searches = service.searches.lock().recover();
            searches.ttl = StdDuration::from_secs(600);
            searches
                .entries
                .insert((1, "old".into()), (Fetched::default(), stored));
            searches
                .entries
                .insert((1, "new".into()), (Fetched::default(), ago(60)));
        }
        service.clear_expired_at(later);
        let releases = service.releases.lock().recover();
        assert_eq!(releases.keys().collect::<Vec<_>>(), vec!["1_new"]);
        let searches = service.searches.lock().recover();
        assert_eq!(
            searches.entries.keys().collect::<Vec<_>>(),
            vec![&(1, "new".to_string())]
        );
    }
}
