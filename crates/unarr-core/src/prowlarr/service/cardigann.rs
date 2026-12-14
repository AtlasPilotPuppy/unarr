//! The Cardigann indexers at work: `HttpIndexerBase.FetchReleases` and
//! `FetchIndexerResponse` with the relogin, the request generator's
//! logins (`DoLogin`, `GetConfigurationForSetup`), its download
//! (`DownloadRequest`) and `HttpIndexerBase.Download`.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};

use super::net::{answer_of, is_cloudflare_protected, ProxyContext};
use super::{
    valid, AnswerError, DownloadError, FetchError, Fetched, IndexerEngine, NabIndexer, Query, Service,
};
use crate::prowlarr::caps::Capabilities;
use crate::prowlarr::cardigann::dom::Document;
use crate::prowlarr::cardigann::engine::{Engine, EngineError, SearchRequest};
use crate::prowlarr::cardigann::http::{
    self, cookie_header_to_pairs, name_value_add, Method, Request, Response,
};
use crate::prowlarr::cardigann::model::Definition;
use crate::prowlarr::cardigann::{budget, css, magnet};
use crate::prowlarr::definitions::Definitions;
use crate::prowlarr::search::Criteria;
use crate::store;
use crate::sync::Recover;

/// `HttpIndexerBase.RateLimit`.
const RATE_LIMIT: StdDuration = StdDuration::from_secs(2);

/// What the login of a form shows the UI (`Captcha`).
#[derive(Debug, Clone, PartialEq)]
pub struct Captcha {
    pub content_type: Option<String>,
    pub image: Vec<u8>,
}

fn engine_error(e: EngineError) -> FetchError {
    FetchError::Unreadable(e.message().to_string())
}

/// `HttpClient`'s timeout when the indexer sets none.
const DEFAULT_TIMEOUT: StdDuration = StdDuration::from_secs(100);

/// The time an indexer's request may take: its query timeout (2 to 600
/// seconds), else `HttpClient`'s 100. A page's parsing gets as long.
pub(crate) fn request_timeout(indexer: &NabIndexer) -> StdDuration {
    indexer
        .query_timeout
        .filter(|t| *t > 0)
        .map(|t| StdDuration::from_secs(t.clamp(2, 600) as u64))
        .unwrap_or(DEFAULT_TIMEOUT)
}

/// What a step past the request's timeout fails with, worded as the
/// original's `HttpClient` words its own.
pub(crate) fn timed_out(timeout: StdDuration) -> FetchError {
    FetchError::Timeout(format!(
        "The request was canceled due to the configured HttpClient.Timeout of {} seconds elapsing.",
        timeout.as_secs()
    ))
}

/// A CPU-bound step of an indexer's request (a page's tree, its
/// selectors, filters and templates), off the runtime's workers and
/// under the request's timeout: the loops a page can lengthen stop at the
/// deadline ([`budget`]), and the request waits no longer than it in any
/// case, so a test or a search ends with a timeout as the original's does,
/// whatever the site served.
pub(crate) async fn bounded<T: Send + 'static>(
    timeout: StdDuration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, FetchError> {
    let deadline = std::time::Instant::now() + timeout;
    let step = tokio::task::spawn_blocking(move || {
        budget::within(deadline, || {
            let out = f();
            (out, budget::passed())
        })
    });
    // A little past the deadline: the step's own check comes first.
    match tokio::time::timeout(timeout + StdDuration::from_secs(1), step).await {
        Ok(Ok((out, false))) => Ok(out),
        Ok(Ok((_, true))) | Err(_) => Err(timed_out(timeout)),
        Ok(Err(e)) => Err(FetchError::Unreadable(format!("The parser failed: {e}"))),
    }
}

impl Service {
    /// Where the definitions come from (the personality's catalogue); the
    /// parsed ones are forgotten.
    pub fn set_definitions(&self, defs: Arc<Definitions>) {
        *self.definitions.write().recover() = Some(defs);
        self.parsed.lock().recover().clear();
        self.definitions_changed();
    }

    /// Forget the parsed definitions (`_cache.Clear()` after an update).
    pub fn clear_definitions(&self) {
        self.parsed.lock().recover().clear();
        self.definitions_changed();
    }

    /// `GetCachedDefinition`.
    pub fn definition(&self, file: &str) -> Result<Arc<Definition>, String> {
        if file.trim().is_empty() {
            return Err("Value cannot be null. (Parameter 'fileKey')".into());
        }
        if let Some(d) = self.parsed.lock().recover().get(file) {
            return Ok(d.clone());
        }
        let defs = self
            .definitions
            .read()
            .recover()
            .clone()
            .unwrap_or_else(|| Arc::new(Definitions::embedded()));
        let text = defs.text(file).map_err(|e| e.to_string())?;
        let def = Arc::new(Definition::parse(file, &text)?);
        self.parsed.lock().recover().insert(file.to_string(), def.clone());
        Ok(def)
    }

    /// The engine of a Cardigann indexer.
    pub fn engine(&self, indexer: &NabIndexer) -> Result<Engine, String> {
        let IndexerEngine::Cardigann { definition, settings } = &indexer.engine else {
            return Err("not a Cardigann indexer".into());
        };
        let def = self.definition(definition)?;
        Ok(Engine::new(
            def,
            settings.clone(),
            crate::prowlarr::cardigann::dates_now(),
        ))
    }

    /// `Cardigann.RateLimit`: the definition's delay when longer.
    fn rate_of(engine: &Engine) -> StdDuration {
        match engine.def.request_delay {
            // A delay past what a duration holds (`1e20`, `inf`) keeps
            // the limit rather than failing.
            Some(d) if d > RATE_LIMIT.as_secs_f64() => {
                StdDuration::try_from_secs_f64(d).unwrap_or(RATE_LIMIT)
            }
            _ => RATE_LIMIT,
        }
    }

    pub(crate) fn context(indexer: &NabIndexer, rate: StdDuration) -> ProxyContext {
        ProxyContext {
            indexer_id: indexer.id,
            indexer_name: indexer.name.clone(),
            tags: indexer.tags.clone(),
            rate_limit: rate,
        }
    }

    /// `GetIndexerCookies`, `null` past their expiry.
    pub(crate) async fn stored_cookies(&self, id: i64, now: DateTime<Utc>) -> Option<Vec<(String, String)>> {
        let (cookies, until) = self
            .db
            .call(move |c| store::prowlarr::indexer_cookies(c, id))
            .await
            .ok()?;
        if until.is_none_or(|u| u < now) {
            return None;
        }
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(cookies.as_deref()?).ok()?;
        Some(
            map.into_iter()
                .map(|(k, v)| (k, v.as_str().unwrap_or("").to_string()))
                .collect(),
        )
    }

    /// `UpdateCookies`: the cookies and their expiry, or none.
    pub(crate) async fn store_cookies(
        &self,
        id: i64,
        cookies: Option<&[(String, String)]>,
        until: Option<DateTime<Utc>>,
    ) {
        let text = cookies.map(|c| {
            let map: serde_json::Map<String, serde_json::Value> = c
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            serde_json::Value::Object(map).to_string()
        });
        let until = if cookies.is_some() { until } else { None };
        let _ = self
            .db
            .call(move |c| store::prowlarr::set_indexer_cookies(c, id, text.as_deref(), until))
            .await;
    }

    /// The capabilities of a Cardigann indexer: its definition's.
    pub fn cardigann_capabilities(&self, indexer: &NabIndexer) -> Result<Arc<Capabilities>, String> {
        let engine = self.engine(indexer)?;
        let mut caps = Capabilities::default();
        let modes = engine.def.caps.as_ref().and_then(|c| c.modes.clone());
        caps.parse_modes(modes.as_ref())?;
        caps.supports_raw_search = engine.def.caps.as_ref().is_some_and(|c| c.allowrawsearch);
        caps.categories = engine.categories.clone();
        Ok(Arc::new(caps))
    }

    /// `FetchReleases` for a Cardigann indexer.
    pub(crate) async fn fetch_cardigann(
        &self,
        indexer: &NabIndexer,
        criteria: &Criteria,
        now: DateTime<Utc>,
    ) -> Result<Fetched, FetchError> {
        let mut out = Fetched {
            search_type: Some(criteria.search_type.clone()),
            ..Fetched::default()
        };
        // `SupportsPagination` is false: a page past the first is empty.
        if criteria.offset.is_some_and(|o| o > 0) {
            return Ok(out);
        }
        let engine = match self.engine(indexer) {
            Ok(e) => e,
            Err(e) => {
                tracing::error!("An error occurred while processing indexer feed: {e}");
                self.record_failure(indexer.id, Duration::zero(), now).await;
                return Ok(out);
            }
        };
        let caps = self
            .cardigann_capabilities(indexer)
            .map_err(FetchError::Unreadable)?;
        if criteria.unsupported_by(&caps) {
            tracing::debug!(
                "Search skipped due to unsupported capabilities used: {}",
                indexer.name
            );
            return Ok(out);
        }
        match self
            .cardigann_pages(&engine, indexer, criteria, &mut out, now)
            .await
        {
            Ok(releases) => {
                out.releases = releases
                    .into_iter()
                    .filter(|r| valid(r, criteria.interactive, &indexer.name))
                    .collect();
                out.complete = true;
                self.record_success(indexer.id).await;
            }
            Err(e) => {
                if let FetchError::Answered(answer, _) = &e {
                    out.queries.push(Query {
                        answer: Some((**answer).clone()),
                        results: 0,
                    });
                }
                tracing::warn!("{}: {}", indexer.name, e.message());
                self.record_search_failure(indexer, criteria, &e, now).await;
            }
        }
        let privacy = privacy_of(engine.def.kind.as_deref());
        let mut seen = std::collections::HashSet::new();
        for r in &mut out.releases {
            r.complete(indexer.id, &indexer.name, privacy, indexer.priority);
        }
        out.releases.retain(|r| seen.insert(r.guid.clone()));
        let kept = std::mem::take(&mut out.releases);
        out.releases = engine.filter_by_query(kept, criteria);
        Ok(out)
    }

    /// The pages of a search: one request per search path, until a page
    /// holds fewer releases than the first (`PageSize` of 1).
    async fn cardigann_pages(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        criteria: &Criteria,
        out: &mut Fetched,
        now: DateTime<Utc>,
    ) -> Result<Vec<crate::prowlarr::release::Release>, FetchError> {
        let mut vars = engine.query_vars(criteria).map_err(engine_error)?;
        let mapped = engine.prepare_search(&mut vars).map_err(engine_error)?;
        let mut seen = Vec::new();
        let mut page_size = 1usize;
        let mut releases = Vec::new();
        for path in engine.def.search_paths() {
            let Some(request) = engine
                .search_request(&path, &mapped, &mut vars, &mut seen)
                .map_err(engine_error)?
            else {
                continue;
            };
            let (answer, page) = self
                .cardigann_page(
                    engine,
                    indexer,
                    &request,
                    &mut vars,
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
            releases.extend(page);
            if !full {
                break;
            }
        }
        Ok(releases)
    }

    /// `FetchPage` and `FetchIndexerResponse`; `short` for a search
    /// someone waits for (`Service::execute_with_retries`).
    async fn cardigann_page(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        search: &SearchRequest,
        vars: &mut crate::prowlarr::cardigann::template::Vars,
        short: bool,
        now: DateTime<Utc>,
    ) -> Result<(super::Answer, Vec<crate::prowlarr::release::Release>), FetchError> {
        let rate = Self::rate_of(engine);
        let ctx = Self::context(indexer, rate);
        let mut request = search.request.clone();
        // `Cardigann.GetCookies`: a definition's `cookie` setting, else the
        // cookies the indexer keeps.
        let cookies = match engine.settings.extra.get("cookie").and_then(|v| v.as_str()) {
            Some(c) => Some(cookie_header_to_pairs(c)),
            None => self.stored_cookies(indexer.id, now).await,
        };
        if let Some(cookies) = cookies {
            request.set_cookies(&cookies);
            request.cookie_scope = Some(site_host(engine));
        }
        request.suppress_http_error = true;
        if let Some(t) = indexer.query_timeout.filter(|t| *t > 0) {
            request.timeout = Some(StdDuration::from_secs(t.clamp(2, 600) as u64));
        }
        let timeout = request_timeout(indexer);
        let mut response = self.execute_with_retries(&request, &ctx, short).await?;
        let needed = {
            let (engine, response) = (engine.clone(), response.clone());
            bounded(timeout, move || engine.login_needed(&response)).await?
        };
        if needed {
            tracing::trace!("Attempting to re-auth based on indexer search response");
            let cookies = self.cardigann_login(engine, indexer, now).await?;
            // `ModifyRequest`: the request's cookies are the login's.
            request.cookies = cookies
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| (k, Some(v)))
                .collect();
            response = self.execute_proxied(request.clone(), &ctx).await?;
        }
        if is_cloudflare_protected(&response) {
            return Err(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::Cloudflare,
            ));
        }
        if response.has_http_error() {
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
        let kept: Vec<(String, String)> = response
            .request
            .cookies
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
            .collect();
        self.store_cookies(indexer.id, Some(&kept), Some(now + Duration::days(30)))
            .await;
        let answer = answer_of(&response);
        // The parser walks a page the site chose: off the runtime's
        // workers, under the request's timeout.
        let parsed = {
            let engine = engine.clone();
            let search = search.clone();
            let mut owned = vars.clone();
            let (parsed, back) = bounded(timeout, move || {
                let parsed = engine.parse(&response, &search, &mut owned);
                (parsed, owned)
            })
            .await?;
            *vars = back;
            parsed
        };
        match parsed {
            Ok(releases) => Ok((answer, releases)),
            Err((e, forget)) => {
                if forget {
                    self.store_cookies(indexer.id, None, None).await;
                }
                match e {
                    EngineError::Indexer(m) => {
                        Err(FetchError::Answered(Box::new(answer), AnswerError::Indexer(m)))
                    }
                    other => Err(engine_error(other)),
                }
            }
        }
    }

    /// `DoLogin`: the cookies the login leaves, kept for 30 days.
    pub(crate) async fn cardigann_login(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        now: DateTime<Utc>,
    ) -> Result<Option<Vec<(String, String)>>, FetchError> {
        let Some(login) = engine.def.login.clone() else {
            return Ok(None);
        };
        let rate = Self::rate_of(engine);
        let ctx = Self::context(indexer, rate);
        let vars = engine.base_vars().map_err(engine_error)?;
        let headers = engine
            .custom_headers(
                login.headers.as_ref().or(engine.def.search.headers.as_ref()),
                Some(&vars),
            )
            .map_err(engine_error)?;
        let site = engine.site_link();
        let method = login.method.clone().unwrap_or_else(|| "form".into());
        let path = engine
            .apply(login.path.as_deref().unwrap_or(""), Some(&vars), None)
            .map_err(engine_error)?;
        let until = Some(now + Duration::days(30));
        let new_request = |method: Method, url: String| {
            let mut r = Request::new(method, url);
            r.encoding = engine.encoding;
            for (k, v) in &headers {
                r.set_header(k, Some(v));
            }
            r
        };
        let inputs = |r: &mut Vec<(String, String)>| -> Result<(), FetchError> {
            for (k, v) in login.inputs.iter().flatten() {
                let value = engine
                    .apply(v.as_deref().unwrap_or(""), None, None)
                    .map_err(engine_error)?;
                r.push((k.clone(), value));
            }
            Ok(())
        };
        let cookies = match method.as_str() {
            "post" => {
                let mut pairs = Vec::new();
                inputs(&mut pairs)?;
                let url = engine.resolve(&path, None).map_err(engine_error)?;
                self.store_cookies(indexer.id, None, None).await;
                let mut r = new_request(Method::Post, url);
                r.allow_auto_redirect = true;
                r.suppress_http_error = true;
                r.set_form(&pairs);
                if let Some(c) = &login.cookies {
                    let joined: Vec<String> = c.iter().map(|c| c.clone().unwrap_or_default()).collect();
                    r.set_cookies(&cookie_header_to_pairs(&joined.join("; ")));
                }
                r.set_header("Referer", Some(&site));
                let response = self.execute_proxied(r, &ctx).await?;
                self.check_login_error(engine, indexer, &response, login.error.as_deref())
                    .await?;
                response.cookies
            }
            "form" => self.form_login(engine, indexer, &login, &headers, &path).await?,
            "cookie" => {
                self.store_cookies(indexer.id, None, None).await;
                let cookie = engine.settings.text("cookie").unwrap_or_default();
                cookie_header_to_pairs(&cookie)
            }
            "get" | "oneurl" => {
                let url = if method == "get" {
                    let mut query: Vec<(String, String)> = Vec::new();
                    let mut pairs = Vec::new();
                    inputs(&mut pairs)?;
                    for (k, v) in pairs {
                        name_value_add(&mut query, &k, &v);
                    }
                    engine
                        .resolve(
                            &format!("{path}?{}", http::query_string(&query, encoding_rs::UTF_8, "&")),
                            None,
                        )
                        .map_err(engine_error)?
                } else {
                    let one = login
                        .inputs
                        .iter()
                        .flatten()
                        .find(|(k, _)| k == "oneurl")
                        .and_then(|(_, v)| v.clone())
                        .ok_or_else(|| {
                            FetchError::Unreadable(
                                "The given key 'oneurl' was not present in the dictionary.".into(),
                            )
                        })?;
                    let one = engine.apply(&one, None, None).map_err(engine_error)?;
                    engine
                        .resolve(&format!("{path}{one}"), None)
                        .map_err(engine_error)?
                };
                self.store_cookies(indexer.id, None, None).await;
                let mut r = new_request(Method::Get, url);
                r.suppress_http_error = true;
                r.set_header("Referer", Some(&site));
                let response = self.execute_proxied(r, &ctx).await?;
                self.check_login_error(engine, indexer, &response, login.error.as_deref())
                    .await?;
                response.cookies
            }
            other => {
                return Err(FetchError::Unreadable(format!(
                    "Login method {other} not implemented"
                )))
            }
        };
        self.store_cookies(indexer.id, Some(&cookies), until).await;
        Ok(Some(cookies))
    }

    /// `CheckForError`, under the request's timeout.
    async fn check_login_error(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        response: &Response,
        errors: Option<&[crate::prowlarr::cardigann::model::ErrorBlock]>,
    ) -> Result<(), FetchError> {
        if response.status == 401 {
            return Err(FetchError::Answered(
                Box::new(answer_of(response)),
                AnswerError::UnexpectedStatus,
            ));
        }
        let Some(errors) = errors.map(<[_]>::to_vec) else {
            return Ok(());
        };
        let (engine, content) = (engine.clone(), response.content());
        bounded(request_timeout(indexer), move || {
            let mut doc = Document::parse_html(&content);
            let top = doc.document_element().unwrap_or(doc.root());
            for e in &errors {
                let selector = e.selector.as_deref().unwrap_or("");
                let sel = css::Selector::parse(selector).map_err(FetchError::Unreadable)?;
                if let Some(found) = css::query_selector(&doc, doc.root(), &sel) {
                    let mut message = doc.text_content(found);
                    if let Some(m) = &e.message {
                        message = engine
                            .handle_selector(m, &mut doc, top, None, true)
                            .map_err(engine_error)?
                            .unwrap_or_default();
                    }
                    return Err(FetchError::Unreadable(format!("Error: {}", message.trim())));
                }
            }
            Ok(())
        })
        .await?
    }

    /// `GetConfigurationForSetup`: the login page, its cookies, and the
    /// captcha it shows.
    pub(crate) async fn landing(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        automatic: bool,
    ) -> Result<(Response, Vec<(String, String)>, Option<Captcha>), FetchError> {
        let login = engine.def.login.clone().unwrap_or_default();
        let ctx = Self::context(indexer, Self::rate_of(engine));
        let vars = engine.base_vars().map_err(engine_error)?;
        let headers = engine
            .custom_headers(
                login.headers.as_ref().or(engine.def.search.headers.as_ref()),
                Some(&vars),
            )
            .map_err(engine_error)?;
        let path = engine
            .apply(login.path.as_deref().unwrap_or(""), Some(&vars), None)
            .map_err(engine_error)?;
        let url = engine.resolve(&path, None).map_err(engine_error)?;
        let mut r = Request::new(Method::Get, url.clone());
        r.encoding = engine.encoding;
        r.allow_auto_redirect = engine.def.followredirect;
        if let Some(c) = &login.cookies {
            let joined: Vec<String> = c.iter().map(|c| c.clone().unwrap_or_default()).collect();
            r.set_cookies(&cookie_header_to_pairs(&joined.join("; ")));
        }
        for (k, v) in &headers {
            r.set_header(k, Some(v));
        }
        r.set_header("Referer", Some(&engine.site_link()));
        let landing = self.execute_proxied(r, &ctx).await?;
        let mut cookies = landing.cookies.clone();
        let mut captcha = None;
        if let Some(c) = &login.captcha {
            if c.kind.as_deref() != Some("image") {
                return Err(FetchError::Unreadable(format!(
                    "Captcha type \"{}\" is not implemented",
                    c.kind.as_deref().unwrap_or("")
                )));
            }
            let doc = Document::parse_html(&landing.content());
            let sel =
                css::Selector::parse(c.selector.as_deref().unwrap_or("")).map_err(FetchError::Unreadable)?;
            match css::query_selector(&doc, doc.root(), &sel) {
                Some(img) => {
                    let src = doc.attr(img, "src").unwrap_or("").to_string();
                    let image_url = engine.resolve(&src, Some(&url)).map_err(engine_error)?;
                    let mut r = Request::new(Method::Get, image_url);
                    r.encoding = engine.encoding;
                    r.set_cookies(&cookies);
                    for (k, v) in &headers {
                        r.set_header(k, Some(v));
                    }
                    r.set_header("Referer", Some(&url));
                    let image = self.execute_proxied(r, &ctx).await?;
                    if !image.cookies.is_empty() {
                        cookies = image.cookies.clone();
                    }
                    captcha = Some(Captcha {
                        content_type: image.content_type().map(str::to_string),
                        image: image.data,
                    });
                }
                None => tracing::debug!("CardigannIndexer: No captcha image found"),
            }
        }
        if captcha.is_some() && automatic {
            return Err(FetchError::Unreadable(
                "Found captcha during automatic login, aborting".into(),
            ));
        }
        Ok((landing, cookies, captcha))
    }

    /// The `form` login.
    async fn form_login(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        login: &crate::prowlarr::cardigann::model::Login,
        headers: &[(String, String)],
        path: &str,
    ) -> Result<Vec<(String, String)>, FetchError> {
        let ctx = Self::context(indexer, Self::rate_of(engine));
        let login_url = engine.resolve(path, None).map_err(engine_error)?;
        let (landing, mut cookies, _) = self.landing(engine, indexer, true).await?;
        // The landing page's form, read under the request's timeout.
        let plan = {
            let (engine, login, login_url) = (engine.clone(), login.clone(), login_url.clone());
            let content = landing.content();
            bounded(request_timeout(indexer), move || {
                form_plan(&engine, &login, &login_url, &content)
            })
            .await??
        };
        let FormPlan {
            submit_url,
            mut pairs,
            simple_captcha,
            captcha,
            multipart,
        } = plan;
        let put = put_pair;
        // simpleCaptcha, solved as the original solves it.
        if simple_captcha {
            let url = engine
                .resolve("simpleCaptcha.php?numImages=1", None)
                .map_err(engine_error)?;
            let mut r = Request::new(Method::Get, url);
            r.encoding = engine.encoding;
            r.set_cookies(&cookies);
            for (k, v) in headers {
                r.set_header(k, Some(v));
            }
            r.set_header("Referer", Some(&login_url));
            let answer = self.execute_proxied(r, &ctx).await?;
            let parsed: serde_json::Value =
                serde_json::from_slice(&answer.data).map_err(|e| FetchError::Unreadable(e.to_string()))?;
            let hash = parsed["images"][0]["hash"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| parsed["images"][0]["hash"].to_string());
            put(&mut pairs, "captchaSelection".into(), hash);
            put(&mut pairs, "submitme".into(), "X".into());
        }
        if let Some((input, text)) = captcha {
            put(&mut pairs, input, text);
        }

        let mut r = Request::new(Method::Post, submit_url);
        r.encoding = engine.encoding;
        r.allow_auto_redirect = true;
        r.set_cookies(&cookies);
        for (k, v) in headers {
            r.set_header(k, Some(v));
        }
        if multipart {
            let boundary = format!("---------------------------{}", Utc::now().timestamp_micros());
            let mut parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| {
                    format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}")
                })
                .collect();
            parts.push(format!("--{boundary}--"));
            r.body = Some((
                format!("multipart/form-data; boundary={boundary}"),
                parts.join("\r\n").into_bytes(),
            ));
            r.set_header("Referer", Some(&engine.site_link()));
        } else {
            r.suppress_http_error = true;
            r.set_form(&pairs);
            r.set_header("Referer", Some(&login_url));
        }
        let result = self.execute_proxied(r, &ctx).await?;
        cookies = result.cookies.clone();
        self.check_login_error(engine, indexer, &result, login.error.as_deref())
            .await?;
        Ok(cookies)
    }

    /// `RequestAction("checkCaptcha")`: the captcha of a form login.
    pub async fn cardigann_captcha(&self, indexer: &NabIndexer) -> Result<Option<Captcha>, String> {
        let engine = self.engine(indexer)?;
        if engine.def.login.as_ref().and_then(|l| l.method.as_deref()) != Some("form") {
            return Ok(None);
        }
        self.landing(&engine, indexer, false)
            .await
            .map(|(_, _, c)| c)
            .map_err(|e| e.message())
    }

    /// `CardigannRequestGenerator.DownloadRequest`: the request a link is
    /// fetched with, after the definition's `download` block.
    pub(crate) async fn cardigann_download_request(
        &self,
        engine: &Engine,
        indexer: &NabIndexer,
        link: &str,
        now: DateTime<Utc>,
    ) -> Result<Request, String> {
        let cookies = self.stored_cookies(indexer.id, now).await.unwrap_or_default();
        let rate = Self::rate_of(engine);
        let ctx = Self::context(indexer, rate);
        let mut vars = engine.base_vars().map_err(|e| e.message().to_string())?;
        engine.add_uri_vars(&mut vars, link, ".DownloadUri");
        let download = engine.def.download.clone();
        let headers = engine
            .custom_headers(
                download
                    .as_ref()
                    .and_then(|d| d.headers.as_ref())
                    .or(engine.def.search.headers.as_ref()),
                Some(&vars),
            )
            .map_err(|e| e.message().to_string())?;
        let make = |url: &str, method: Method| {
            let mut r = Request::new(method, url);
            r.encoding = engine.encoding;
            r.set_cookies(&cookies);
            r.cookie_scope = Some(site_host(engine));
            for (k, v) in &headers {
                r.set_header(k, Some(v));
            }
            r
        };
        let method = if download.as_ref().and_then(|d| d.method.as_deref()) == Some("post") {
            Method::Post
        } else {
            Method::Get
        };
        let Some(download) = download else {
            return Ok(make(link, method));
        };
        let mut page_request = make(link, Method::Get);
        page_request.allow_auto_redirect = true;
        let mut response: Option<Response> = None;
        if let Some(before) = &download.before {
            let mut block = before.request.clone();
            if let Some(ps) = &before.pathselector {
                let page = self
                    .execute_proxied(page_request.clone(), &ctx)
                    .await
                    .map_err(|e| e.message())?;
                block.path = engine
                    .match_selector(&page.content(), ps, &vars)
                    .map_err(|e| e.message().to_string())?;
            }
            response = Some(
                self.handle_request(engine, &ctx, &block, &vars, &cookies, link)
                    .await?,
            );
        }
        if let Some(infohash) = &download.infohash {
            let attempt = async {
                let page = match (&response, infohash.usebeforeresponse && download.before.is_some()) {
                    (Some(r), true) => r.clone(),
                    _ => self
                        .execute_proxied(page_request.clone(), &ctx)
                        .await
                        .map_err(|e| e.message())?,
                };
                let field = |f: &Option<crate::prowlarr::cardigann::model::SelectorField>| {
                    f.clone().unwrap_or_default()
                };
                let hash = engine
                    .match_selector(&page.content(), &field(&infohash.hash), &vars)
                    .map_err(|e| e.message().to_string())?
                    .ok_or_else(|| "InfoHash selectors didn't match hash.".to_string())?;
                let title = engine
                    .match_selector(&page.content(), &field(&infohash.title), &vars)
                    .map_err(|e| e.message().to_string())?
                    .ok_or_else(|| "InfoHash selectors didn't match title.".to_string())?;
                let magnet = magnet::build_public_magnet_link(&hash, &title)?;
                Ok::<String, String>(magnet)
            };
            match attempt.await {
                Ok(m) => return Ok(make(&m, method)),
                Err(_) => tracing::error!(
                    "CardigannIndexer ({}): Exception with InfoHash block",
                    engine.def.id.as_deref().unwrap_or("")
                ),
            }
        } else if let Some(selectors) = download.selectors.as_ref().filter(|s| !s.is_empty()) {
            for selector in selectors {
                let attempt = async {
                    let page = match (&response, selector.usebeforeresponse && download.before.is_some()) {
                        (Some(r), true) => r.clone(),
                        _ => {
                            let r = self
                                .execute_proxied(page_request.clone(), &ctx)
                                .await
                                .map_err(|e| e.message())?;
                            response = Some(r.clone());
                            r
                        }
                    };
                    let Some(href) = engine
                        .match_selector(&page.content(), selector, &vars)
                        .map_err(|e| e.message().to_string())?
                    else {
                        return Ok(None);
                    };
                    let target = engine
                        .resolve(&href, Some(link))
                        .map_err(|e| e.message().to_string())?;
                    if !target.starts_with("magnet:") && engine.def.test_link_torrent {
                        let mut test = make(&target, Method::Get);
                        test.allow_auto_redirect = true;
                        let tested = self.execute_proxied(test, &ctx).await.map_err(|e| e.message())?;
                        let first = tested.content().chars().next();
                        response = Some(tested);
                        if first.is_some_and(|c| c != 'd') {
                            tracing::debug!("Download selector's torrent file is invalid, retrying with next available selector");
                            return Ok(None);
                        }
                    }
                    Ok::<Option<String>, String>(Some(target))
                };
                match attempt.await {
                    Ok(Some(target)) => return Ok(make(&target, method)),
                    Ok(None) => {}
                    Err(e) => tracing::error!("An exception occurred while trying a download selector, retrying with next available selector: {e}"),
                }
            }
            return Err(format!("Download selectors didn't match for {link}"));
        }
        Ok(make(link, method))
    }

    /// `HandleRequest`: a `before` request.
    async fn handle_request(
        &self,
        engine: &Engine,
        ctx: &ProxyContext,
        block: &crate::prowlarr::cardigann::model::SearchPath,
        vars: &crate::prowlarr::cardigann::template::Vars,
        cookies: &[(String, String)],
        referer: &str,
    ) -> Result<Response, String> {
        let path = engine
            .apply(block.path.as_deref().unwrap_or(""), Some(vars), None)
            .map_err(|e| e.message().to_string())?;
        let mut url = engine.resolve(&path, None).map_err(|e| e.message().to_string())?;
        let post = block
            .method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("post"));
        let mut query: Vec<(String, String)> = Vec::new();
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (k, v) in block.inputs.iter().flatten() {
            let value = engine
                .apply(v.as_deref().unwrap_or(""), Some(vars), None)
                .map_err(|e| e.message().to_string())?;
            if post {
                if pairs.iter().any(|(n, _)| n == k) {
                    return Err(format!(
                        "An item with the same key has already been added. Key: {k}"
                    ));
                }
                pairs.push((k.clone(), value));
            } else {
                name_value_add(&mut query, k, &value);
            }
        }
        if !query.is_empty() {
            if !url.contains('?') {
                url.push('?');
            }
            url.push_str(&http::query_string(
                &query,
                engine.encoding,
                block.queryseparator.as_deref().unwrap_or("&"),
            ));
        }
        let mut r = Request::new(if post { Method::Post } else { Method::Get }, url);
        r.encoding = engine.encoding;
        if post {
            r.set_form(&pairs);
        }
        r.set_cookies(cookies);
        r.cookie_scope = Some(site_host(engine));
        let headers = engine
            .custom_headers(
                engine
                    .def
                    .download
                    .as_ref()
                    .and_then(|d| d.headers.as_ref())
                    .or(engine.def.search.headers.as_ref()),
                Some(vars),
            )
            .map_err(|e| e.message().to_string())?;
        for (k, v) in headers {
            r.set_header(&k, Some(&v));
        }
        r.set_header("Referer", Some(referer));
        self.execute_proxied(r, ctx).await.map_err(|e| e.message())
    }

    /// `HttpIndexerBase.Download` for a Cardigann indexer: the request of
    /// its definition, a magnet as its text, redirects followed by hand.
    pub(crate) async fn download_cardigann(
        &self,
        indexer: &NabIndexer,
        link: &str,
        now: DateTime<Utc>,
    ) -> Result<(Vec<u8>, i64), DownloadError> {
        let engine = self.engine(indexer).map_err(DownloadError::Failed)?;
        let mut request = self
            .cardigann_download_request(&engine, indexer, link, now)
            .await
            .map_err(DownloadError::Failed)?;
        self.download_request(indexer, &mut request, Self::rate_of(&engine), now)
            .await
    }

    /// The download of a request, as `HttpIndexerBase.Download` does it.
    pub(crate) async fn download_request(
        &self,
        indexer: &NabIndexer,
        request: &mut Request,
        rate: StdDuration,
        now: DateTime<Utc>,
    ) -> Result<(Vec<u8>, i64), DownloadError> {
        self.download_attempt(indexer, request, rate, now)
            .await
            .map_err(|(e, _)| e)
    }

    /// [`Self::download_request`], with the status of an answer that
    /// failed it (AnimeZ logs in again on a 401).
    pub(crate) async fn download_attempt(
        &self,
        indexer: &NabIndexer,
        request: &mut Request,
        rate: StdDuration,
        now: DateTime<Utc>,
    ) -> Result<(Vec<u8>, i64), (DownloadError, Option<u16>)> {
        let _ = now;
        if request.url.starts_with("magnet:") {
            return Ok((request.url.clone().into_bytes(), 0));
        }
        let ctx = Self::context(indexer, rate);
        request.allow_auto_redirect = false;
        request.suppress_http_error = false;
        let mut chain = vec![request.url.clone()];
        let mut response = self
            .execute_proxied(request.clone(), &ctx)
            .await
            .map_err(with_status)?;
        while matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            let next = response.redirect_url();
            if next.trim().is_empty() {
                return Err((DownloadError::Failed("Download failed".into()), None));
            }
            if next.starts_with("magnet:") {
                return Ok((next.into_bytes(), 0));
            }
            request.url = next.clone();
            chain.push(next);
            if chain.len() > 5 {
                return Err((DownloadError::Failed("Download failed".into()), None));
            }
            response = self
                .execute_proxied(request.clone(), &ctx)
                .await
                .map_err(with_status)?;
        }
        if response.has_http_error() {
            return Err(with_status(FetchError::Answered(
                Box::new(answer_of(&response)),
                AnswerError::UnexpectedStatus,
            )));
        }
        if response
            .content_type()
            .is_some_and(|c| c.to_ascii_lowercase().contains("text/html"))
        {
            return Err((DownloadError::Failed("Download failed".into()), None));
        }
        if crate::torrent::info_hash(&response.data).is_none() {
            return Err((
                DownloadError::Failed(
                    "Invalid torrent file contents. Reason: the file is not a torrent".into(),
                ),
                None,
            ));
        }
        Ok((response.data.clone(), response.elapsed_ms))
    }
}

fn with_status(e: FetchError) -> (DownloadError, Option<u16>) {
    let status = match &e {
        FetchError::Answered(a, _) => Some(a.status),
        _ => None,
    };
    (download_error(e), status)
}

fn download_error(e: FetchError) -> DownloadError {
    match e {
        FetchError::Answered(a, _) if a.status == 404 => DownloadError::Unavailable("Download failed".into()),
        FetchError::Answered(a, _) if a.status == 429 => {
            DownloadError::TooManyRequests("Download failed".into(), a.retry_after)
        }
        _ => DownloadError::Failed("Download failed".into()),
    }
}

/// What the landing page of a `form` login gives the request that logs in.
struct FormPlan {
    submit_url: String,
    pairs: Vec<(String, String)>,
    /// A `simpleCaptcha` script on the page, solved as the original does.
    simple_captcha: bool,
    /// The captcha's input and the text the settings give it.
    captcha: Option<(String, String)>,
    multipart: bool,
}

/// A name's value set, in its first place.
fn put_pair(pairs: &mut Vec<(String, String)>, k: String, v: String) {
    match pairs.iter_mut().find(|(n, _)| *n == k) {
        Some(slot) => slot.1 = v,
        None => pairs.push((k, v)),
    }
}

/// The form of a `form` login read from its landing page (`DoLogin`): the
/// form's inputs, the definition's, its selector inputs, where it posts.
fn form_plan(
    engine: &Engine,
    login: &crate::prowlarr::cardigann::model::Login,
    login_url: &str,
    content: &str,
) -> Result<FormPlan, FetchError> {
    let config = |m: String| FetchError::Unreadable(m);
    let mut doc = Document::parse_html(content);
    let form_selector = login.form.clone().unwrap_or_else(|| "form".into());
    let form_sel = css::Selector::parse(&form_selector).map_err(config)?;
    let form = css::query_selector(&doc, doc.root(), &form_sel).ok_or_else(|| {
        config(format!(
            "Login failed: No form found on {login_url} using form selector {form_selector}"
        ))
    })?;
    let input_sel = css::Selector::parse("input").map_err(config)?;
    let mut submit = doc.attr(form, "action").unwrap_or("").to_string();
    if let Some(p) = &login.submitpath {
        submit = p.clone();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    let put = put_pair;
    for input in css::query_selector_all(&doc, form, &input_sel) {
        let Some(name) = doc.attr(input, "name").map(str::to_string) else {
            continue;
        };
        if doc.is_disabled(input) {
            continue;
        }
        let kind = doc.input_type(input);
        if (kind == "checkbox" || kind == "radio") && !doc.is_checked(input) {
            continue;
        }
        let value = doc.attr(input, "value").unwrap_or("").to_string();
        put(&mut pairs, name, value);
    }
    for (key, value) in login.inputs.iter().flatten() {
        let value = engine
            .apply(value.as_deref().unwrap_or(""), None, None)
            .map_err(engine_error)?;
        let mut name = key.clone();
        if login.selectors {
            let sel = css::Selector::parse(key).map_err(config)?;
            let element = css::query_selector(&doc, doc.root(), &sel)
                .ok_or_else(|| config(format!("Login failed: No input found using selector {key}")))?;
            name = doc.attr(element, "name").unwrap_or("").to_string();
        }
        put(&mut pairs, name, value);
    }
    let top = doc.document_element().unwrap_or(doc.root());
    for (key, sel) in login.selectorinputs.iter().flatten() {
        match engine.handle_selector(sel, &mut doc, top, None, !sel.optional) {
            Ok(None) if sel.optional => {}
            Ok(v) => put(&mut pairs, key.clone(), v.unwrap_or_default()),
            Err(e) => {
                return Err(FetchError::Unreadable(format!(
                    "Error while parsing selector input={key}, selector={}: {}",
                    sel.selector.as_deref().unwrap_or(""),
                    e.message()
                )))
            }
        }
    }
    let mut query: Vec<(String, String)> = Vec::new();
    for (key, sel) in login.getselectorinputs.iter().flatten() {
        match engine.handle_selector(sel, &mut doc, top, None, !sel.optional) {
            Ok(None) if sel.optional => {}
            Ok(v) => match query.iter_mut().find(|(n, _)| n == key) {
                Some(slot) => slot.1 = v.unwrap_or_default(),
                None => query.push((key.clone(), v.unwrap_or_default())),
            },
            Err(e) => {
                return Err(FetchError::Unreadable(format!(
                    "Error while parsing get selector input={key}, selector={}: {}",
                    sel.selector.as_deref().unwrap_or(""),
                    e.message()
                )))
            }
        }
    }
    if !query.is_empty() {
        submit.push('?');
        submit.push_str(&http::query_string(&query, encoding_rs::UTF_8, "&"));
    }
    let submit_url = engine.resolve(&submit, Some(login_url)).map_err(engine_error)?;
    let simple_captcha =
        css::select_first(&doc, doc.root(), "script[src*=\"simpleCaptcha\"]").is_ok_and(|f| f.is_some());
    let mut captcha_pair = None;
    if let Some(captcha) = &login.captcha {
        if let Some(text) = engine.settings.text("CAPTCHA").filter(|t| !t.trim().is_empty()) {
            let mut input = captcha.input.clone().unwrap_or_default();
            if login.selectors {
                let sel = css::Selector::parse(&input).map_err(config)?;
                let element = css::query_selector(&doc, doc.root(), &sel)
                    .ok_or_else(|| config(format!("Login failed: No captcha input found using {input}")))?;
                input = doc.attr(element, "name").unwrap_or("").to_string();
            }
            captcha_pair = Some((input, text));
        }
    }
    let multipart = doc.attr(form, "enctype") == Some("multipart/form-data");
    Ok(FormPlan {
        submit_url,
        pairs,
        simple_captcha,
        captcha: captcha_pair,
        multipart,
    })
}

/// The privacy of a definition's `type`.
pub fn privacy_of(kind: Option<&str>) -> &'static str {
    match kind {
        Some("private") => "private",
        Some("public") => "public",
        _ => "semiPrivate",
    }
}

impl Service {
    /// `HttpIndexerBase.TestConnection` for the indexers the engine and
    /// Knaben run: the first request of a search with no term, which has
    /// to bring releases.
    pub(crate) async fn test_http(&self, indexer: &NabIndexer) -> Vec<String> {
        let now = Utc::now();
        let criteria = Criteria {
            search_type: "search".into(),
            ..Criteria::default()
        };
        let outcome = match &indexer.engine {
            IndexerEngine::Knaben => self.knaben_page(indexer, &criteria).await.map(|(_, r)| r.len()),
            _ => {
                let attempt = async {
                    let engine = self.engine(indexer).map_err(FetchError::Unreadable)?;
                    let mut vars = engine.query_vars(&criteria).map_err(engine_error)?;
                    let mapped = engine.prepare_search(&mut vars).map_err(engine_error)?;
                    let mut seen = Vec::new();
                    for path in engine.def.search_paths() {
                        if let Some(request) = engine
                            .search_request(&path, &mapped, &mut vars, &mut seen)
                            .map_err(engine_error)?
                        {
                            let (_, page) = self
                                .cardigann_page(&engine, indexer, &request, &mut vars, false, now)
                                .await?;
                            return Ok(Some(page.len()));
                        }
                    }
                    Ok::<Option<usize>, FetchError>(None)
                };
                match attempt.await {
                    Ok(None) => {
                        return vec!["No rss feed query available. This may be an issue with the indexer or your indexer category settings.".into()]
                    }
                    Ok(Some(n)) => Ok(n),
                    Err(e) => Err(e),
                }
            }
        };
        match outcome {
            Ok(0) => vec!["Query successful, but no results were returned from your indexer. This may be an issue with the indexer, your indexer category settings, or other indexer settings such as search freeleech only etc. See the FAQ for details.".into()],
            Ok(_) => Vec::new(),
            Err(e) => vec![super::test_failure(&e)],
        }
    }
}

/// The host of the definition's site, the scope of the cookies it keeps.
fn site_host(engine: &Engine) -> String {
    reqwest::Url::parse(&engine.site_link())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_with_delay(delay: &str) -> Engine {
        let yml = format!(
            "id: slow\nname: Slow\nlinks: [https://slow.example/]\nrequestDelay: {delay}\n\
             caps:\n  categories:\n    1: Movies\n  modes:\n    search: [q]\n\
             search:\n  paths:\n    - path: /\n  rows:\n    selector: tr\n  fields:\n    title:\n      selector: a\n"
        );
        let def = Definition::parse("slow", &yml).unwrap();
        Engine::new(
            Arc::new(def),
            Default::default(),
            crate::prowlarr::cardigann::dates_now(),
        )
    }

    /// A step that would run for good stops at its deadline: the request
    /// fails with the timeout and the thread is not left spinning.
    #[tokio::test]
    async fn a_step_past_its_deadline_times_out_and_stops() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let started = std::time::Instant::now();
        let outcome = bounded(StdDuration::from_millis(200), move || {
            while !budget::expired() {
                std::hint::spin_loop();
            }
            flag.store(true, Ordering::SeqCst);
        })
        .await;
        assert!(
            matches!(&outcome, Err(FetchError::Timeout(m)) if m.contains("HttpClient.Timeout")),
            "{outcome:?}"
        );
        assert!(started.elapsed() < StdDuration::from_secs(2));
        assert!(stopped.load(Ordering::SeqCst), "the step's own loop ended");

        // A step that ignores the deadline: the request still ends.
        let started = std::time::Instant::now();
        let outcome = bounded(StdDuration::from_millis(200), || {
            std::thread::sleep(StdDuration::from_secs(3));
        })
        .await;
        assert!(matches!(outcome, Err(FetchError::Timeout(_))));
        assert!(started.elapsed() < StdDuration::from_secs(2));

        // In time: its value.
        assert_eq!(bounded(StdDuration::from_secs(5), || 7).await.unwrap(), 7);
    }

    #[test]
    fn a_request_delay_past_any_duration_keeps_the_rate_limit() {
        assert_eq!(
            Service::rate_of(&engine_with_delay("5")),
            StdDuration::from_secs(5)
        );
        assert_eq!(Service::rate_of(&engine_with_delay("1")), RATE_LIMIT);
        assert_eq!(Service::rate_of(&engine_with_delay("1e20")), RATE_LIMIT);
        assert_eq!(Service::rate_of(&engine_with_delay("1e400")), RATE_LIMIT);
    }

    #[tokio::test]
    async fn a_search_sent_to_the_login_page_forgets_the_stored_cookies() {
        use axum::http::{header, StatusCode};
        use axum::response::IntoResponse;
        let app = axum::Router::new().route(
            "/browse",
            axum::routing::get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/login.php?returnto=browse")],
                )
                    .into_response()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let yml = format!(
            "id: gated\nname: Gated\nlinks: [{base}]\n\
             caps:\n  categories:\n    1: Movies\n  modes:\n    search: [q]\n\
             search:\n  paths:\n    - path: browse\n  rows:\n    selector: tr\n  fields:\n    title:\n      selector: a\n"
        );
        let engine = Engine::new(
            Arc::new(Definition::parse("gated", &yml).unwrap()),
            Default::default(),
            crate::prowlarr::cardigann::dates_now(),
        );
        let provider = crate::model::Provider {
            kind: crate::model::ProviderKind::Indexer,
            id: 9,
            name: "Gated".into(),
            implementation: "Cardigann".into(),
            config_contract: "CardigannSettings".into(),
            settings: serde_json::json!({"definitionFile": "gated", "extraFieldData": {}}),
            tags: Vec::new(),
            attributes: serde_json::json!({"enable": true}),
        };
        let indexer = NabIndexer::from_provider(&provider).unwrap();
        let db = crate::Db::open_in_memory_for(crate::Personality::Prowlarr).unwrap();
        let http = crate::http::Clients::new(crate::Personality::Prowlarr);
        let service = Service::new(db, http.client, http.no_redirect);
        service.set_rate_limit(StdDuration::ZERO);
        let now = Utc::now();
        service
            .store_cookies(
                9,
                Some(&[("session".into(), "s3cr3t".into())]),
                Some(now + Duration::days(1)),
            )
            .await;
        assert!(service.stored_cookies(9, now).await.is_some());

        let mut vars = engine.query_vars(&Default::default()).unwrap();
        let mapped = engine.prepare_search(&mut vars).unwrap();
        let path = engine.def.search_paths()[0].clone();
        let search = engine
            .search_request(&path, &mapped, &mut vars, &mut Vec::new())
            .unwrap()
            .unwrap();
        let err = service
            .cardigann_page(&engine, &indexer, &search, &mut vars, false, now)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, FetchError::Answered(_, AnswerError::Indexer(m)) if m.starts_with("We are being redirected to the login page")),
            "{err:?}"
        );
        assert_eq!(
            service.stored_cookies(9, now).await,
            None,
            "the cookies are forgotten"
        );
    }
}
