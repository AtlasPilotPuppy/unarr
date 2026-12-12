//! The native indexers at work: `HttpIndexerBase.FetchReleases` (tiers
//! and pages), `FetchIndexerResponse` with the relogin, `ExecuteAuth`,
//! `Download` and `TestConnection`, around the sites of
//! `prowlarr::natives`.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};

use super::net::{answer_of, is_cloudflare_protected, ProxyContext};
use super::{
    back_off, valid, Answer, AnswerError, DownloadError, FetchError, Fetched, NabIndexer, Query, Service,
};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::http::{Request, Response};
use crate::prowlarr::natives::{self, Login, LoginState, ParseError, Side, Site};
use crate::prowlarr::release::{FeedError, Release};
use crate::prowlarr::search::Criteria;
use crate::store::prowlarr::{HistoryEventType, HistoryRow};

/// The cookies a request or a login leaves are kept 30 days.
const COOKIE_DAYS: i64 = 30;

fn parse_error(answer: Answer, e: ParseError) -> FetchError {
    match e {
        ParseError::Indexer(m) => FetchError::Answered(Box::new(answer), AnswerError::Indexer(m)),
        ParseError::Auth(m) => FetchError::Answered(Box::new(answer), AnswerError::Feed(FeedError::Auth(m))),
        ParseError::RequestLimit(_) => {
            FetchError::Answered(Box::new(answer), AnswerError::Feed(FeedError::RequestLimit))
        }
        ParseError::Unsupported(m) => {
            FetchError::Answered(Box::new(answer), AnswerError::Feed(FeedError::Unsupported(m)))
        }
        ParseError::TooManyRequests => FetchError::Answered(Box::new(answer), AnswerError::TooManyRequests),
        ParseError::Other(m) => FetchError::Unreadable(m),
    }
}

/// An error outside an answer (a login's).
fn bare_error(e: ParseError) -> FetchError {
    match e {
        ParseError::Auth(m) => FetchError::Answered(
            Box::new(Answer {
                url: String::new(),
                status: 0,
                elapsed_ms: 0,
                content_type: None,
                retry_after: None,
                body: String::new(),
            }),
            AnswerError::Feed(FeedError::Auth(m)),
        ),
        other => FetchError::Unreadable(other.message()),
    }
}

/// The site's cookies go only to the host of its link and that host's
/// subdomains, a redirect elsewhere included (DESIGN.md section 25, as
/// for the Cardigann indexers).
pub(crate) fn scoped(site: &dyn Site, mut request: Request) -> Request {
    if request.cookie_scope.is_none() {
        request.cookie_scope = reqwest::Url::parse(site.base_url())
            .ok()
            .and_then(|u| u.host_str().map(str::to_string));
    }
    request
}

/// Whether an error leaves its answer in the history
/// (`result.Queries.Add(new IndexerQueryResult { Response = ex.Response })`).
fn keeps_answer(e: &FetchError) -> bool {
    match e {
        FetchError::Answered(a, kind) => {
            a.status != 0
                && !matches!(
                    kind,
                    AnswerError::Feed(FeedError::Auth(_) | FeedError::Unsupported(_))
                )
        }
        _ => false,
    }
}

impl Service {
    /// The site of a native indexer.
    pub(crate) fn native_site(indexer: &NabIndexer) -> Option<Box<dyn Site>> {
        natives::site(&indexer.implementation, &indexer.settings_json)
    }

    pub fn native_capabilities(&self, indexer: &NabIndexer) -> Result<Arc<Capabilities>, FetchError> {
        let site = Self::native_site(indexer).ok_or_else(|| {
            FetchError::Unreadable(format!("{} is not a native indexer", indexer.implementation))
        })?;
        Ok(Arc::new(site.capabilities()))
    }

    fn native_context(indexer: &NabIndexer, site: &dyn Site) -> ProxyContext {
        Self::context(indexer, site.spec().rate_limit)
    }

    /// `FetchReleases` for a native indexer.
    pub(crate) async fn fetch_native(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Result<Fetched, FetchError> {
        let mut out = Fetched {
            search_type: Some(criteria.search_type.clone()),
            ..Fetched::default()
        };
        let Some(site) = Self::native_site(indexer) else {
            return Ok(out);
        };
        let spec = site.spec().clone();
        if !spec.supports_search && !spec.supports_rss {
            return Ok(out);
        }
        if !spec.supports_pagination && criteria.offset.is_some_and(|o| o > 0) {
            return Ok(out);
        }
        let caps = site.capabilities();
        if criteria.unsupported_by(&caps) {
            tracing::debug!(
                "Search skipped due to unsupported capabilities used: {}",
                indexer.name
            );
            return Ok(out);
        }
        if let Some(t) = site.search_type(criteria, &caps) {
            out.search_type = Some(t);
        }
        let chain = site.requests(criteria, &caps);
        let mut releases: Vec<Release> = Vec::new();
        let outcome: Result<(), FetchError> = async {
            for tier in &chain.tiers {
                for pageable in tier {
                    let mut paged = Vec::new();
                    let mut page_size = spec.page_size;
                    for request in pageable {
                        let (answer, page) = self
                            .native_page(
                                site.as_ref(),
                                indexer,
                                &caps,
                                request,
                                criteria.short_timeout(),
                                now,
                            )
                            .await?;
                        if page_size == 1 {
                            page_size = page.len();
                        }
                        out.queries.push(Query {
                            answer: Some(answer),
                            results: page.len(),
                        });
                        let full = page_size != 0 && page.len() >= page_size;
                        paged.extend(page);
                        if !full {
                            break;
                        }
                    }
                    releases.extend(
                        paged
                            .into_iter()
                            .filter(|r| valid(r, criteria.interactive, &indexer.name)),
                    );
                }
                if !releases.is_empty() {
                    break;
                }
            }
            Ok(())
        }
        .await;
        match outcome {
            Ok(()) => {
                out.complete = true;
                self.record_success(indexer.id).await
            }
            Err(e) => {
                if keeps_answer(&e) {
                    if let FetchError::Answered(answer, _) = &e {
                        out.queries.push(Query {
                            answer: Some((**answer).clone()),
                            results: 0,
                        });
                    }
                }
                tracing::warn!("{}: {}", indexer.name, e.message());
                self.record_failure(indexer.id, back_off(&e), now).await;
            }
        }
        let mut seen = std::collections::HashSet::new();
        for r in &mut releases {
            r.complete(indexer.id, &indexer.name, spec.privacy, indexer.priority);
        }
        releases.retain(|r| seen.insert(r.guid.clone()));
        out.releases = site.cleanup(releases, criteria);
        Ok(out)
    }

    /// `FetchPage` and `FetchIndexerResponse`.
    async fn native_page(
        &self,
        site: &dyn Site,
        indexer: &NabIndexer,
        caps: &Capabilities,
        request: &Request,
        short: bool,
        now: DateTime<Utc>,
    ) -> Result<(Answer, Vec<Release>), FetchError> {
        let ctx = Self::native_context(indexer, site);
        let original_url = request.url.clone();
        let mut request = scoped(site, request.clone());
        let cookies = site.cookies(self.stored_cookies(indexer.id, now).await);
        if let Some(c) = &cookies {
            for (k, v) in c {
                request.set_cookie(k, Some(v.clone()));
            }
        }
        request.suppress_http_error = true;
        if request.timeout.is_none() {
            if let Some(t) = indexer.query_timeout.filter(|t| *t > 0) {
                request.timeout = Some(StdDuration::from_secs(t.clamp(2, 600) as u64));
            }
        }
        let mut response = self.execute_with_retries(&request, &ctx, short).await?;
        if site.check_login(&response).map_err(bare_error)? {
            tracing::trace!("Attempting to re-auth based on indexer search response");
            let cookies = self.native_login(site, indexer, now).await?;
            request.url = original_url;
            site.modify_request(&mut request, cookies.as_deref());
            response = self.execute_proxied(request.clone(), &ctx).await?;
        }
        if is_cloudflare_protected(&response) {
            return Err(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::Cloudflare,
            ));
        }
        if response.has_http_error() && !site.suppressed_statuses().contains(&response.status) {
            if response.status == 429 {
                return Err(FetchError::Answered(
                    Box::new(answer_of(&response)),
                    AnswerError::TooManyRequests,
                ));
            }
            if response.has_server_error() {
                return Err(FetchError::Answered(
                    Box::new(answer_of(&response)),
                    AnswerError::Server,
                ));
            }
        }
        // `UpdateCookies(request.HttpRequest.Cookies, ...)`: the cookies the
        // request was sent with.
        let sent: Vec<(String, String)> = request
            .cookies
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
            .collect();
        self.store_cookies(indexer.id, Some(&sent), Some(now + Duration::days(COOKIE_DAYS)))
            .await;
        let answer = answer_of(&response);
        let looked_up = match site.lookup(&response) {
            Some(lookup) => {
                let mut lookup = scoped(site, lookup);
                lookup.suppress_http_error = true;
                Some(self.execute_proxied(lookup, &ctx).await?)
            }
            None => None,
        };
        let mut side = Side::default();
        let mut followed = Vec::new();
        let parsed = match site.follow_ups(&response) {
            Ok(requests) => {
                for request in requests {
                    followed.push(self.execute_proxied(scoped(site, request), &ctx).await?);
                }
                site.parse_followed(&response, caps, &mut side, looked_up.as_ref(), &followed)
            }
            Err(e) => Err(e),
        };
        if side.forget_cookies {
            self.store_cookies(indexer.id, None, None).await;
        }
        if let Some((cookies, days)) = side.set_cookies {
            self.store_cookies(indexer.id, Some(&cookies), Some(now + days))
                .await;
        }
        match parsed {
            Ok(releases) => Ok((answer, releases)),
            Err(e) => Err(parse_error(answer, e)),
        }
    }

    /// `DoLogin`, step by step; the cookies it leaves are kept.
    pub(crate) async fn native_login(
        &self,
        site: &dyn Site,
        indexer: &NabIndexer,
        now: DateTime<Utc>,
    ) -> Result<Option<Vec<(String, String)>>, FetchError> {
        let ctx = Self::native_context(indexer, site);
        let mut answers: Vec<Response> = Vec::new();
        loop {
            let step = site
                .login(&LoginState { answers: &answers })
                .map_err(bare_error)?;
            match step {
                Login::Send { request, auth } => {
                    let mut request = scoped(site, request);
                    let response = if auth {
                        request.encoding = site.spec().encoding;
                        if request.timeout.is_none() {
                            request.timeout = Some(StdDuration::from_secs(15));
                        }
                        let started = std::time::Instant::now();
                        let response = self.execute_proxied(request, &ctx).await;
                        let elapsed = match &response {
                            Ok(r) => r.elapsed_ms,
                            Err(_) => started.elapsed().as_millis() as i64,
                        };
                        let ok = response.as_ref().is_ok_and(|r| !r.has_http_error());
                        self.record_auth(indexer.id, ok, elapsed, now).await;
                        response?
                    } else {
                        self.execute_proxied(request, &ctx).await?
                    };
                    answers.push(response);
                }
                Login::Save(values) => {
                    if indexer.id > 0 {
                        self.save_settings(indexer.id, values).await;
                    }
                }
                Login::Done(cookies) => {
                    if let Some(c) = &cookies {
                        self.store_cookies(indexer.id, Some(c), Some(now + Duration::days(COOKIE_DAYS)))
                            .await;
                    }
                    let kept = match cookies {
                        Some(c) => Some(c),
                        None => self.stored_cookies(indexer.id, now).await,
                    };
                    return Ok(kept);
                }
            }
        }
    }

    /// `IndexerRepository.UpdateSettings`: values laid over the stored
    /// settings of an indexer.
    async fn save_settings(&self, id: i64, values: serde_json::Map<String, serde_json::Value>) {
        let saved = self
            .db
            .call(move |c| {
                let kind = crate::model::ProviderKind::Indexer;
                let Some(mut p) = crate::store::providers::get_provider(c, kind, id)? else {
                    return Ok(false);
                };
                if let Some(obj) = p.settings.as_object_mut() {
                    obj.extend(values);
                }
                crate::store::providers::update_provider(c, &p)
            })
            .await;
        if let Err(e) = saved {
            tracing::warn!("the settings of indexer {id} not saved: {e:#}");
        }
    }

    /// `HistoryService.HandleAsync(IndexerAuthEvent)`.
    async fn record_auth(&self, indexer_id: i64, successful: bool, elapsed_ms: i64, now: DateTime<Utc>) {
        let mut data = std::collections::BTreeMap::new();
        data.insert("elapsedTime".to_string(), elapsed_ms.to_string());
        self.append_history(HistoryRow {
            id: 0,
            indexer_id,
            date: crate::store::prowlarr::history_date(now),
            data,
            event_type: Some(HistoryEventType::IndexerAuth.number()),
            download_id: None,
            successful,
        })
        .await;
    }

    /// `HttpIndexerBase.Download` for a native indexer.
    pub(crate) async fn download_native(
        &self,
        indexer: &NabIndexer,
        link: &str,
        now: DateTime<Utc>,
    ) -> Result<(Vec<u8>, i64), DownloadError> {
        let site =
            Self::native_site(indexer).ok_or_else(|| DownloadError::Failed("Download failed".into()))?;
        let cookies = site.cookies(self.stored_cookies(indexer.id, now).await);
        let mut link = link.to_string();
        if let Some(lookup) = site.download_lookup(&link, cookies.as_deref()) {
            let ctx = Self::native_context(indexer, site.as_ref());
            let answer = self
                .execute_proxied(scoped(site.as_ref(), lookup), &ctx)
                .await
                .map_err(|_| DownloadError::Failed("Download failed".into()))?;
            link = site
                .download_link(&link, &answer)
                .map_err(|e| DownloadError::Failed(e.message()))?;
        }
        let link = link.as_str();
        let request = scoped(
            site.as_ref(),
            site.download_request(link, cookies.as_deref())
                .map_err(|e| DownloadError::Failed(e.message()))?,
        );
        let rate = site.spec().rate_limit;
        match self
            .download_attempt(indexer, &mut request.clone(), rate, now)
            .await
        {
            Ok(done) => Ok(done),
            Err((_, Some(401))) if site.relogin_on_unauthorized_download() => {
                self.native_login(site.as_ref(), indexer, now)
                    .await
                    .map_err(|_| DownloadError::Failed("Download failed".into()))?;
                let cookies = site.cookies(self.stored_cookies(indexer.id, now).await);
                let mut again = scoped(
                    site.as_ref(),
                    site.download_request(link, cookies.as_deref())
                        .map_err(|e| DownloadError::Failed(e.message()))?,
                );
                self.download_request(indexer, &mut again, rate, now).await
            }
            Err((e, _)) => Err(e),
        }
    }

    /// `TestConnection`: the first request of a search with no term (a
    /// term when the class has no RSS), which has to bring releases.
    pub(crate) async fn test_native(&self, indexer: &NabIndexer) -> Vec<String> {
        let now = Utc::now();
        let Some(site) = Self::native_site(indexer) else {
            return vec![
                "Unable to connect to indexer, check the log above the ValidationFailure for more details."
                    .into(),
            ];
        };
        let mut criteria = Criteria {
            search_type: "search".into(),
            ..Criteria::default()
        };
        if !site.spec().supports_rss {
            criteria.search_term = Some("test".into());
        }
        if site.clears_cookies_on_test() {
            self.store_cookies(indexer.id, None, None).await;
        }
        let caps = site.capabilities();
        let chain = site.requests(&criteria, &caps);
        let Some(first) = chain.first() else {
            return vec!["No rss feed query available. This may be an issue with the indexer or your indexer category settings.".into()];
        };
        match self.native_page(site.as_ref(), indexer, &caps, first, false, now).await {
            Ok((_, releases)) if releases.is_empty() => vec!["Query successful, but no results were returned from your indexer. This may be an issue with the indexer, your indexer category settings, or other indexer settings such as search freeleech only etc. See the FAQ for details.".into()],
            Ok(_) => Vec::new(),
            Err(FetchError::Answered(_, AnswerError::Feed(FeedError::RequestLimit))) => Vec::new(),
            Err(e) => vec![super::test_failure(&e)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_native_sites_cookies_stay_on_its_host_and_subdomains() {
        let settings = serde_json::json!({"username": "u", "password": "p"});
        let site = natives::site("TorrentBytes", &settings).expect("the class");
        let base = site.base_url().to_string();
        let mut own = scoped(
            site.as_ref(),
            Request::new(crate::prowlarr::cardigann::http::Method::Get, base.clone()),
        );
        own.set_cookie("uid", Some("1".into()));
        assert_eq!(own.cookie_header().as_deref(), Some("uid=1"));
        // A redirect to another host keeps the scope: no cookie goes there.
        let mut away = own.clone();
        away.url = "https://cdn.other.example/file.torrent".into();
        assert_eq!(away.cookie_header(), None);
        let host = reqwest::Url::parse(&base)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string();
        let mut sub = own.clone();
        sub.url = format!("https://dl.{host}/file.torrent");
        assert_eq!(sub.cookie_header().as_deref(), Some("uid=1"));
    }
}
