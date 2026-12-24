//! Talking to an indexer: capabilities with their cache, feed pages, the
//! connection test with the originals' validation messages, RSS and
//! searches with their paging rules.

use crate::sync::Recover;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::indexers::caps::{parse_caps, Capabilities};
use crate::indexers::request::{caps_url, RequestChain, RequestGenerator, SearchCriteria, MAX_PAGES};
use crate::indexers::rss::{parse_feed, ReleaseInfo};
use crate::indexers::settings::NewznabSettings;
use crate::indexers::{IndexerDefinition, IndexerError, IndexerKind};
use crate::validation::ValidationFailure;
use crate::Personality;

/// Capabilities are kept for a week, keyed by the settings, as the originals do.
const CAPS_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// The originals stop a query after this many releases.
const MAX_RESULTS_PER_QUERY: usize = 1000;
/// `HttpIndexerBase.RateLimit`: between two requests to one indexer.
const RATE_LIMIT: Duration = Duration::from_secs(2);

pub struct IndexerClient {
    http: reqwest::Client,
    caps: Mutex<HashMap<String, (Capabilities, Instant)>>,
    /// Whose indexers these are: Radarr asks for movies and words its
    /// test failures its own way.
    personality: Personality,
    /// [`RATE_LIMIT`], and when each indexer, by its id, has its last turn.
    rate_limit: RwLock<Duration>,
    turns: Mutex<HashMap<i64, tokio::time::Instant>>,
}

/// The process-wide client, on the shared HTTP client.
pub fn shared() -> &'static IndexerClient {
    static CLIENT: OnceLock<IndexerClient> = OnceLock::new();
    CLIENT.get_or_init(|| IndexerClient::new(crate::http::shared().clone()))
}

/// What the last RSS sync of an indexer saw, to know when a sync is complete.
#[derive(Debug, Clone, PartialEq)]
pub struct LastRssRelease {
    pub publish_date: DateTime<Utc>,
    pub download_url: Option<String>,
}

/// An RSS fetch: the releases and whether the pages reached what the last
/// sync had seen.
#[derive(Debug, Clone)]
pub struct RecentFetch {
    pub releases: Vec<ReleaseInfo>,
    pub fully_updated: bool,
}

impl IndexerClient {
    /// Sonarr's client.
    pub fn new(http: reqwest::Client) -> IndexerClient {
        IndexerClient::for_personality(http, Personality::Sonarr)
    }

    /// A personality's client, on that personality's HTTP client.
    pub fn for_personality(http: reqwest::Client, personality: Personality) -> IndexerClient {
        IndexerClient {
            http,
            caps: Mutex::new(HashMap::new()),
            personality,
            rate_limit: RwLock::new(RATE_LIMIT),
            turns: Mutex::new(HashMap::new()),
        }
    }

    /// The interval between two requests to one indexer (2 seconds, as the
    /// originals; the tests take none).
    pub fn set_rate_limit(&self, interval: Duration) {
        *self.rate_limit.write().recover() = interval;
    }

    /// `RateLimitService.WaitAndPulse`, by the indexer's id as the originals
    /// key it: two indexers never wait for each other. Unarr's own Prowlarr is
    /// not waited for: it spaces the requests to the sites itself, and answers
    /// from its cache at once.
    async fn wait_turn(&self, definition: &IndexerDefinition) {
        let interval = *self.rate_limit.read().recover();
        if interval.is_zero() || super::is_own_prowlarr(&definition.settings.api_key) {
            return;
        }
        let turn = {
            let mut turns = self.turns.lock().recover();
            let now = tokio::time::Instant::now();
            let turn = turns
                .get(&definition.id)
                .map_or(now, |last| (*last + interval).max(now));
            turns.insert(definition.id, turn);
            turn
        };
        tokio::time::sleep_until(turn).await;
    }

    pub fn personality(&self) -> Personality {
        self.personality
    }

    fn movies(&self) -> bool {
        self.personality == Personality::Radarr
    }

    /// `GetRecentRequests`, the personality's.
    fn recent_requests(&self, generator: &RequestGenerator<'_>) -> RequestChain {
        if self.movies() {
            crate::movies::request::recent_requests(generator)
        } else if self.personality == Personality::Lidarr {
            crate::music::request::recent_requests(generator)
        } else {
            generator.recent_requests()
        }
    }

    /// `GET` a URL as the originals' indexer requests do (`Accept: rss`);
    /// an interactive search's says so ([`super::INTERACTIVE_HEADER`]).
    async fn get(
        &self,
        url: &str,
        interactive: bool,
    ) -> Result<(reqwest::StatusCode, Option<String>, String), IndexerError> {
        let mut request = self.http.get(url).header(
            reqwest::header::ACCEPT,
            "application/rss+xml, text/rss+xml, application/xml, text/xml",
        );
        if interactive {
            request = request.header(super::INTERACTIVE_HEADER, "true");
        }
        let response = request
            .send()
            .await
            .map_err(|e| IndexerError::from_reqwest(&e, url))?;
        let status = response.status();
        // `HttpClient` throws on a 429 before anything reads the body: an
        // indexer may explain its limit in XML.
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(IndexerError::Http {
                status: status.as_u16(),
                url: url.to_string(),
                retry_after: crate::http::retry_after(response.headers(), Utc::now()),
            });
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = crate::http::read_text(response, crate::http::MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| match e {
                crate::http::BodyError::Transport(e) => IndexerError::from_reqwest(&e, url),
                too_large => IndexerError::Feed(format!("{too_large} ({})", crate::http::redact(url))),
            })?;
        Ok((status, content_type, body))
    }

    /// `NewznabCapabilitiesProvider.GetCapabilities`.
    pub async fn capabilities(&self, settings: &NewznabSettings) -> Result<Capabilities, IndexerError> {
        let key = settings.to_value().to_string();
        if let Some((caps, at)) = self.caps.lock().recover().get(&key) {
            if at.elapsed() < CAPS_TTL {
                return Ok(caps.clone());
            }
        }
        let url = caps_url(settings);
        let (status, _, body) = self.get(&url, false).await?;
        if !status.is_success() {
            return Err(IndexerError::Http {
                status: status.as_u16(),
                url: url.clone(),
                retry_after: None,
            });
        }
        let caps = match parse_caps(&body, &url) {
            Ok(caps) => caps,
            // An API key or limit error is a real error; anything else keeps
            // the defaults until the process restarts, as the originals do.
            Err(e @ (IndexerError::ApiKey(_) | IndexerError::RequestLimit(_) | IndexerError::Xml(_))) => {
                return Err(e)
            }
            Err(e) => {
                tracing::error!(url, error = %e, "failed to determine capabilities, using the defaults");
                Capabilities::default()
            }
        };
        self.caps
            .lock()
            .recover()
            .insert(key, (caps.clone(), Instant::now()));
        Ok(caps)
    }

    /// Forget cached capabilities (tests, settings changes).
    pub fn clear_capabilities(&self) {
        self.caps.lock().recover().clear();
    }

    /// One feed page.
    pub async fn fetch_page(&self, url: &str, kind: IndexerKind) -> Result<Vec<ReleaseInfo>, IndexerError> {
        self.fetch_page_for(url, kind, false).await
    }

    /// One feed page, of an interactive search or not.
    async fn fetch_page_for(
        &self,
        url: &str,
        kind: IndexerKind,
        interactive: bool,
    ) -> Result<Vec<ReleaseInfo>, IndexerError> {
        let (status, content_type, body) = self.get(url, interactive).await?;
        if !status.is_success() {
            if status.is_server_error() {
                return Err(IndexerError::Http {
                    status: status.as_u16(),
                    url: url.to_string(),
                    retry_after: None,
                });
            }
            let is_xml = content_type.as_deref().is_some_and(|c| c.contains("xml"));
            if !is_xml {
                return Err(IndexerError::Http {
                    status: status.as_u16(),
                    url: url.to_string(),
                    retry_after: None,
                });
            }
        }
        if content_type.as_deref().is_some_and(|c| c.contains("text/html")) {
            return Err(IndexerError::Feed(
                "Indexer responded with html content. Site is likely blocked or unavailable.".into(),
            ));
        }
        let mut releases = parse_feed(&body, kind, url)?;
        // Radarr 7 decodes the HTML entities left in a title; Sonarr's pin
        // does not.
        if self.personality == Personality::Radarr {
            for r in &mut releases {
                r.title = super::rss::html_decode(&r.title);
            }
        }
        Ok(releases)
    }

    fn generator<'a>(&self, settings: &'a NewznabSettings, caps: &'a Capabilities) -> RequestGenerator<'a> {
        RequestGenerator {
            settings,
            caps,
            page_size: caps.page_size_for(self.personality),
            max_pages: MAX_PAGES,
        }
    }

    /// The connection test the originals run before saving: fetch the first
    /// RSS page, then check the capabilities support searching.
    pub async fn test(&self, kind: IndexerKind, settings: &NewznabSettings) -> Vec<ValidationFailure> {
        let mut failures = Vec::new();
        if let Some(f) = self.test_connection(kind, settings).await {
            failures.push(f);
        }
        if crate::validation::has_errors(&failures) {
            return failures;
        }
        if kind == IndexerKind::Torznab {
            if let Some(f) = jackett_all(settings) {
                failures.push(f);
            }
        }
        if let Some(f) = self.test_capabilities(settings).await {
            failures.push(f);
        }
        failures
    }

    async fn test_connection(
        &self,
        kind: IndexerKind,
        settings: &NewznabSettings,
    ) -> Option<ValidationFailure> {
        let caps = match self.capabilities(settings).await {
            Ok(caps) => caps,
            Err(e) => return Some(e.into_test_failure(self.personality)),
        };
        let generator = self.generator(settings, &caps);
        let chain = self.recent_requests(&generator);
        let Some(first) = chain.iter().flatten().next().and_then(|pages| pages.first()) else {
            return Some(ValidationFailure::error(
                "",
                if self.movies() {
                    "No rss feed query available. This may be an issue with the indexer or your indexer category settings."
                } else {
                    "No RSS feed query available. This may be an issue with the indexer or your indexer category settings."
                },
            ));
        };
        match self.fetch_page(first, kind).await {
            Ok(releases) if releases.is_empty() => Some(ValidationFailure::error(
                "",
                "Query successful, but no results in the configured categories were returned from your indexer. This may be an issue with the indexer or your indexer category settings.",
            )),
            Ok(_) => None,
            Err(e) => Some(e.into_test_failure(self.personality)),
        }
    }

    async fn test_capabilities(&self, settings: &NewznabSettings) -> Option<ValidationFailure> {
        match self.capabilities(settings).await {
            Ok(caps) if self.movies() => {
                // Radarr's `Newznab.TestCapabilities`.
                let supported: Vec<i64> = caps
                    .categories
                    .iter()
                    .flat_map(|c| std::iter::once(c.id).chain(c.subcategories.iter().map(|s| s.id)))
                    .collect();
                if !settings.categories.is_empty()
                    && settings.categories.iter().all(|c| !supported.contains(c))
                {
                    return Some(ValidationFailure::error(
                        "",
                        "This indexer does not support any of the selected categories! (You may need to turn on advanced settings to see them)",
                    ));
                }
                if caps.supports_search_param("q")
                    || ["q", "tmdbid", "imdbid"]
                        .iter()
                        .any(|p| caps.supports_movie_param(p))
                {
                    return None;
                }
                Some(ValidationFailure::error(
                    "",
                    "This indexer does not support searching for movies :(. Tell your indexer staff to enable this or force add the indexer by disabling search, adding the indexer and then enabling it again.",
                ))
            }
            Ok(caps) => {
                if caps.supports_search_param("q") {
                    return None;
                }
                if caps.supported_tv_search_parameters.is_some()
                    && ["q", "tvdbid", "rid"].iter().any(|p| caps.supports_tv_param(p))
                    && ["season", "ep"].iter().all(|p| caps.supports_tv_param(p))
                {
                    return None;
                }
                Some(ValidationFailure::error(
                    "",
                    "Indexer does not support required search parameters",
                ))
            }
            Err(e) => Some(ValidationFailure::error(
                "",
                &format!(
                    "Unable to connect to indexer: {}. Check the log surrounding this error for details",
                    e.exception_message()
                ),
            )),
        }
    }

    /// Fetch the pages of a request chain as `HttpIndexerBase.FetchReleases`
    /// does: tier by tier until one yields releases, stopping a query on a
    /// short page or at the result cap; for RSS, stopping once the pages
    /// reach the last release seen.
    async fn fetch_chain(
        &self,
        definition: &IndexerDefinition,
        chain: &RequestChain,
        page_size: i64,
        last_rss: Option<&LastRssRelease>,
        is_recent: bool,
        interactive: bool,
    ) -> Result<RecentFetch, IndexerError> {
        // Only Unarr's own Prowlarr is told (`INTERACTIVE_HEADER`).
        let interactive = interactive && super::is_own_prowlarr(&definition.settings.api_key);
        let mut releases: Vec<ReleaseInfo> = Vec::new();
        let mut fully_updated = false;
        let now = Utc::now();
        for tier in chain {
            for pageable in tier {
                let mut paged: Vec<ReleaseInfo> = Vec::new();
                for url in pageable {
                    self.wait_turn(definition).await;
                    let page = self.fetch_page_for(url, definition.kind, interactive).await?;
                    let page_len = page.len();
                    paged.extend(page.iter().cloned());
                    if is_recent && !page.is_empty() {
                        match last_rss {
                            None => {
                                fully_updated = true;
                                break;
                            }
                            Some(last) => {
                                let oldest = page.iter().map(|r| r.publish_date).min().unwrap();
                                if oldest < last.publish_date
                                    || page.iter().any(|r| {
                                        r.download_url.is_some() && r.download_url == last.download_url
                                    })
                                {
                                    fully_updated = true;
                                    break;
                                }
                                if paged.len() >= MAX_RESULTS_PER_QUERY
                                    && oldest < now - chrono::Duration::hours(24)
                                {
                                    fully_updated = false;
                                    break;
                                }
                            }
                        }
                    } else if paged.len() >= MAX_RESULTS_PER_QUERY {
                        break;
                    }
                    if page_size == 0 || (page_len as i64) < page_size {
                        break;
                    }
                }
                releases.extend(paged.into_iter().filter(|r| {
                    !r.title.trim().is_empty()
                        && r.download_url.as_deref().is_some_and(|u| !u.trim().is_empty())
                }));
            }
            if !releases.is_empty() {
                break;
            }
        }
        Ok(RecentFetch {
            releases: cleanup(self.personality, definition, releases),
            fully_updated,
        })
    }

    /// `FetchRecent`: the RSS feed.
    pub async fn fetch_recent(
        &self,
        definition: &IndexerDefinition,
        last_rss: Option<&LastRssRelease>,
    ) -> Result<RecentFetch, IndexerError> {
        let caps = self.capabilities(&definition.settings).await?;
        let generator = self.generator(&definition.settings, &caps);
        let chain = self.recent_requests(&generator);
        self.fetch_chain(
            definition,
            &chain,
            caps.page_size_for(self.personality),
            last_rss,
            true,
            false,
        )
        .await
    }

    /// `Fetch(MovieSearchCriteria)`: Radarr's search.
    pub async fn search_movie(
        &self,
        definition: &IndexerDefinition,
        criteria: &crate::movies::request::MovieSearchCriteria,
        interactive: bool,
    ) -> Result<Vec<ReleaseInfo>, IndexerError> {
        let caps = self.capabilities(&definition.settings).await?;
        let generator = self.generator(&definition.settings, &caps);
        let chain = crate::movies::request::search_requests(&generator, criteria);
        Ok(self
            .fetch_chain(
                definition,
                &chain,
                caps.page_size_for(self.personality),
                None,
                false,
                interactive,
            )
            .await?
            .releases)
    }

    /// `Fetch(AlbumSearchCriteria)` and `Fetch(ArtistSearchCriteria)`:
    /// Lidarr's searches.
    pub async fn search_music(
        &self,
        definition: &IndexerDefinition,
        criteria: &crate::music::request::MusicSearchCriteria,
        interactive: bool,
    ) -> Result<Vec<ReleaseInfo>, IndexerError> {
        let caps = self.capabilities(&definition.settings).await?;
        let generator = self.generator(&definition.settings, &caps);
        let chain = crate::music::request::search_requests(&generator, criteria);
        Ok(self
            .fetch_chain(
                definition,
                &chain,
                caps.page_size_for(self.personality),
                None,
                false,
                interactive,
            )
            .await?
            .releases)
    }

    /// `Fetch(criteria)`: a search; an interactive one says so to Unarr's
    /// Prowlarr ([`super::INTERACTIVE_HEADER`]).
    pub async fn search(
        &self,
        definition: &IndexerDefinition,
        criteria: &SearchCriteria,
        interactive: bool,
    ) -> Result<Vec<ReleaseInfo>, IndexerError> {
        let caps = self.capabilities(&definition.settings).await?;
        let generator = self.generator(&definition.settings, &caps);
        let chain = generator.search_requests(criteria);
        Ok(self
            .fetch_chain(
                definition,
                &chain,
                caps.page_size_for(self.personality),
                None,
                false,
                interactive,
            )
            .await?
            .releases)
    }
}

/// `IndexerBase.CleanupReleases`: distinct by GUID, indexer details filled
/// in, the indexer's multi languages applied to `MULTi` releases. Lidarr's
/// has no languages and prefixes each GUID with the indexer's id.
fn cleanup(
    personality: Personality,
    definition: &IndexerDefinition,
    releases: Vec<ReleaseInfo>,
) -> Vec<ReleaseInfo> {
    let mut seen = std::collections::HashSet::new();
    releases
        .into_iter()
        .filter(|r| seen.insert(r.guid.clone()))
        .map(|mut r| {
            if personality == Personality::Lidarr {
                r.guid = format!("{}_{}", definition.id, r.guid);
            } else if r.languages.is_empty()
                && !definition.settings.multi_languages.is_empty()
                && crate::parser::language::has_multiple_languages(&r.title)
            {
                r.languages = definition.settings.multi_languages.clone();
            }
            r.indexer_id = definition.id;
            r.indexer = definition.name.clone();
            r.protocol = definition.kind.protocol();
            r.indexer_priority = definition.priority;
            r.season_search_maximum_single_episode_age = definition.season_search_maximum_single_episode_age;
            r
        })
        .collect()
}

/// `Torznab.JackettAll`.
fn jackett_all(settings: &NewznabSettings) -> Option<ValidationFailure> {
    let all = |s: &str| s.contains("/torznab/all") || s.contains("/api/v2.0/indexers/all/results/torznab");
    if all(&settings.api_path) || all(&settings.base_url) {
        return Some(ValidationFailure::error(
            "ApiPath",
            "Jackett's all endpoint is not supported, please add indexers individually",
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(id: i64, api_key: &str, base_url: &str) -> IndexerDefinition {
        IndexerDefinition {
            id,
            name: "i".into(),
            kind: IndexerKind::Torznab,
            settings: NewznabSettings {
                base_url: base_url.into(),
                api_path: "/api".into(),
                api_key: api_key.into(),
                categories: vec![5000],
                ..NewznabSettings::default()
            },
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            priority: 25,
            download_client_id: 0,
            season_search_maximum_single_episode_age: 0,
            tags: Vec::new(),
        }
    }

    /// `HttpIndexerBase.RateLimit`: two seconds between two requests to one
    /// indexer, none between two indexers, nor to Unarr's own Prowlarr.
    #[tokio::test(start_paused = true)]
    async fn the_requests_to_one_indexer_are_spaced() {
        super::super::set_own_prowlarr_key(None, "own-prowlarr-of-the-pace");
        let client = IndexerClient::new(crate::http::build(Duration::from_secs(5)));
        let (a, b) = (definition(1, "a", ""), definition(2, "b", ""));
        let own = definition(3, "own-prowlarr-of-the-pace", "");
        let start = tokio::time::Instant::now();
        client.wait_turn(&a).await;
        client.wait_turn(&b).await;
        for _ in 0..5 {
            client.wait_turn(&own).await;
        }
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        client.wait_turn(&a).await;
        client.wait_turn(&a).await;
        let waited = start.elapsed();
        assert!(
            (Duration::from_secs(4)..Duration::from_secs(5)).contains(&waited),
            "{waited:?}"
        );
    }

    /// A 429 is a request limit whatever its body says, with the time it asks
    /// for when it does.
    #[tokio::test]
    async fn a_request_limit_explained_in_xml_is_one() {
        use axum::http::StatusCode;
        const LIMIT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><error code="429" description="Daily limit reached (25/25)"/>"#;
        let answer = |content_type: &'static str, retry_after: Option<&'static str>| {
            axum::routing::get(move || async move {
                let mut headers = axum::http::HeaderMap::new();
                headers.insert("content-type", content_type.parse().unwrap());
                if let Some(seconds) = retry_after {
                    headers.insert("retry-after", seconds.parse().unwrap());
                }
                (StatusCode::TOO_MANY_REQUESTS, headers, LIMIT)
            })
        };
        let app = axum::Router::new()
            .route("/xml", answer("application/xml", None))
            .route("/html", answer("text/html", Some("6")));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = IndexerClient::new(crate::http::build(Duration::from_secs(5)));
        for (path, retry_after) in [("xml", None), ("html", Some(chrono::Duration::seconds(6)))] {
            let url = format!("http://{addr}/{path}");
            assert_eq!(
                client.fetch_page(&url, IndexerKind::Newznab).await,
                Err(IndexerError::Http {
                    status: 429,
                    url,
                    retry_after
                })
            );
        }
    }

    /// An interactive search tells only Unarr's own Prowlarr, by its API
    /// key: another indexer never sees a header the original does not send.
    #[tokio::test]
    async fn only_unarrs_prowlarr_is_told_a_search_is_interactive() {
        use std::sync::{Arc, Mutex};
        const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?><caps><searching><search available="yes" supportedParams="q"/><tv-search available="yes" supportedParams="q,season,ep"/></searching><categories><category id="5000" name="TV"/></categories></caps>"#;
        const EMPTY: &str =
            r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel></channel></rss>"#;
        /// Each search request's API key, and whether it was told.
        type Seen = Arc<Mutex<Vec<(String, bool)>>>;
        let seen: Seen = Arc::default();
        let app = axum::Router::new()
            .route(
                "/api",
                axum::routing::get(
                    |axum::extract::State(seen): axum::extract::State<Seen>,
                     uri: axum::http::Uri,
                     headers: axum::http::HeaderMap| async move {
                        let query = uri.query().unwrap_or("").to_string();
                        if query.contains("t=caps") {
                            return ([("content-type", "application/xml")], CAPS);
                        }
                        let key = query
                            .split('&')
                            .find_map(|p| p.strip_prefix("apikey="))
                            .unwrap_or("")
                            .to_string();
                        seen.lock()
                            .unwrap()
                            .push((key, headers.contains_key(super::super::INTERACTIVE_HEADER)));
                        ([("content-type", "application/rss+xml")], EMPTY)
                    },
                ),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        super::super::set_own_prowlarr_key(None, "own-prowlarr-key");
        let client = IndexerClient::new(crate::http::build(std::time::Duration::from_secs(5)));
        client.set_rate_limit(Duration::ZERO);
        let criteria = SearchCriteria {
            series: crate::indexers::request::SeriesIds::default(),
            scene_titles: vec!["Doc".into()],
            mode: crate::indexers::request::SearchMode::Default,
            kind: crate::indexers::request::SearchKind::Season { season: 2 },
        };
        for (key, interactive, told) in [
            ("own-prowlarr-key", true, true),
            ("own-prowlarr-key", false, false),
            ("someone-else", true, false),
        ] {
            let definition = definition(1, key, &format!("http://{addr}"));
            seen.lock().unwrap().clear();
            client.search(&definition, &criteria, interactive).await.unwrap();
            let seen = seen.lock().unwrap().clone();
            assert!(!seen.is_empty(), "{key} {interactive}");
            assert!(
                seen.iter().all(|(k, t)| k == key && *t == told),
                "{key} {interactive}: {seen:?}"
            );
        }
    }

    /// `BasicRssParserFixture.should_decode_html_entities_in_item_title`
    /// (Radarr 7): an entity left in a title once the XML is read is
    /// decoded for Radarr; Sonarr's pin keeps it.
    #[tokio::test]
    async fn radarr_decodes_the_html_entities_of_a_title() {
        const FEED: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>Series.&amp;amp;.Title.S02E19.EAC3.5.1.1080p.WEBRip.x265-iVy</title>
      <guid>1</guid>
      <pubDate>Mon, 02 Mar 2026 17:40:06 +0000</pubDate>
      <enclosure url="http://my.indexer.com/get/1.nzb" length="1000" type="application/x-nzb" />
    </item>
  </channel>
</rss>"#;
        let app = axum::Router::new().route(
            "/api",
            axum::routing::get(|| async { ([("content-type", "application/rss+xml")], FEED) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = format!("http://{addr}/api");
        let http = crate::http::build(std::time::Duration::from_secs(5));
        for (personality, title) in [
            (
                Personality::Radarr,
                "Series.&.Title.S02E19.EAC3.5.1.1080p.WEBRip.x265-iVy",
            ),
            (
                Personality::Sonarr,
                "Series.&amp;.Title.S02E19.EAC3.5.1.1080p.WEBRip.x265-iVy",
            ),
        ] {
            let client = IndexerClient::for_personality(http.clone(), personality);
            let releases = client.fetch_page(&url, IndexerKind::Newznab).await.unwrap();
            assert_eq!(releases.len(), 1, "{personality:?}");
            assert_eq!(releases[0].title, title, "{personality:?}");
        }
        assert_eq!(
            super::super::rss::html_decode("a &#39;b&#x27; &lt;c&gt; &reg; &bogus;"),
            "a 'b' <c> ® &bogus;"
        );
    }
}
