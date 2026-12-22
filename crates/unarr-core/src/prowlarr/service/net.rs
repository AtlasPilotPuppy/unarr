//! The engine's way out (`HttpClient.ExecuteAsync` and
//! `IndexerHttpClient.ExecuteProxiedAsync`): one request at a time, its
//! own cookies, redirects followed when asked, and the indexer proxy of
//! its tags. FlareSolverr is the one proxy of this milestone: the request
//! is tried as it is, and only an answer that Cloudflare guards is handed
//! to the solver, whose cookies and user agent the request is sent again
//! with; the user agent is kept per host for the next requests.

use std::time::{Duration as StdDuration, Instant};

use serde_json::{json, Value};

use super::{transport_error, Answer, AnswerError, FetchError, Service};
use crate::model::ProviderKind;
use crate::prowlarr::cardigann::http::{response_cookies, Method, Request, Response};
use crate::store;
use crate::sync::Recover;

const MAX_REDIRECTS: usize = 5;

/// What an indexer's requests need to pick their proxy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProxyContext {
    pub indexer_id: i64,
    /// For the log only.
    pub indexer_name: String,
    pub tags: Vec<i64>,
    /// The `RateLimit` of the indexer.
    pub rate_limit: StdDuration,
}

/// A FlareSolverr proxy (`FlareSolverrSettings`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Solver {
    host: String,
    request_timeout: i64,
}

/// `CloudFlareDetectionService.IsCloudflareProtected`.
pub fn is_cloudflare_protected(response: &Response) -> bool {
    const NAMES: [&str; 3] = ["cloudflare", "cloudflare-nginx", "ddos-guard"];
    if !response
        .headers_named("Server")
        .any(|v| NAMES.contains(&v.to_ascii_lowercase().as_str()))
    {
        return false;
    }
    if matches!(response.status, 503 | 403) {
        let html = response.content();
        if html.contains("<title>Just a moment...</title>")
            || html.contains("<title>Access denied</title>")
            || html.contains("<title>Attention Required! | Cloudflare</title>")
            || html.trim() == "error code: 1020"
            || html.to_ascii_lowercase().contains("<title>ddos-guard</title>")
        {
            return true;
        }
    }
    response.header("Vary") == Some("Accept-Encoding,User-Agent")
        && response
            .header("Content-Encoding")
            .is_none_or(|v| v.trim().is_empty())
        && response.content().to_lowercase().contains("ddos")
}

/// The answer as the history and the errors keep it.
pub(crate) fn answer_of(response: &Response) -> Answer {
    Answer {
        url: response.request.url.clone(),
        status: response.status,
        elapsed_ms: response.elapsed_ms,
        content_type: response.content_type().map(str::to_string),
        retry_after: response
            .header("Retry-After")
            .and_then(super::retry_after_seconds),
        body: response.content(),
    }
}

/// `HttpResponse.ToString`: the line the original's `HttpClient` traces
/// for an answer, its content after it when it is an error that is not a
/// page; the URL cleansed of its secrets.
pub(crate) fn response_line(
    method: &str,
    url: &str,
    status: u16,
    version: reqwest::Version,
    content_type: Option<&str>,
    data: &[u8],
) -> String {
    let version = match version {
        reqwest::Version::HTTP_09 => "0.9",
        reqwest::Version::HTTP_10 => "1.0",
        reqwest::Version::HTTP_2 => "2.0",
        reqwest::Version::HTTP_3 => "3.0",
        _ => "1.1",
    };
    let mut line = format!(
        "Res: HTTP/{version} [{method}] {}: {status}.{} ({} bytes)",
        crate::http::redact(url),
        status_name(status),
        data.len()
    );
    if status >= 400
        && content_type.is_some_and(|c| !c.trim().is_empty() && !c.eq_ignore_ascii_case("text/html"))
    {
        line.push('\n');
        line.push_str(&String::from_utf8_lossy(data));
    }
    line
}

/// `HttpStatusCode` as .NET names it: the reason phrase in one word.
fn status_name(status: u16) -> String {
    reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .map(|r| r.chars().filter(|c| c.is_ascii_alphanumeric()).collect())
        .unwrap_or_else(|| status.to_string())
}

/// `HttpRequest.ToString`, traced before the request goes out.
pub(crate) fn trace_request(method: &str, url: &str) {
    tracing::trace!(target: "HttpClient", "Req: [{method}] {}", crate::http::redact(url));
}

/// The answer's line after it came, with the time it took.
pub(crate) fn trace_response(
    method: &str,
    url: &str,
    status: u16,
    version: reqwest::Version,
    content_type: Option<&str>,
    data: &[u8],
    elapsed_ms: i64,
) {
    // The line is built only when the event is kept: `trace!` evaluates its
    // arguments after its own check. A separate `enabled!` would be another
    // callsite, whose cached interest can differ from this one's while a
    // scoped subscriber is being set (it lost the line in a parallel test).
    tracing::trace!(
        target: "HttpClient",
        "{} ({elapsed_ms} ms)",
        response_line(method, url, status, version, content_type, data)
    );
}

impl Service {
    /// `target`, also for the `.invalid` hosts the tests give the proxies.
    fn target_any(&self, url: &str) -> String {
        let Some(base) = self.upstream.read().recover().clone() else {
            return url.to_string();
        };
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return url.to_string();
        };
        let host = parsed.host_str().unwrap_or("");
        if host == "127.0.0.1" || host == "localhost" || host == "::1" {
            return url.to_string();
        }
        // The mock is addressed by the host alone, as its proxy side sees it.
        let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
        format!("{base}/{host}{}{query}", parsed.path())
    }

    /// One exchange, no redirect followed; after the host's turn, unless
    /// `turn` is `None` (a request whose `RateLimit` is zero, which
    /// `HttpClient` neither waits for nor counts).
    async fn send_once(
        &self,
        request: &Request,
        turn: Option<StdDuration>,
        any_host: bool,
    ) -> Result<Response, FetchError> {
        if let Some(minimum) = turn {
            self.wait_turn_at_least(&request.url, minimum).await;
        }
        trace_request(request.method.as_str(), &request.url);
        let started = Instant::now();
        let target = if any_host {
            self.target_any(&request.url)
        } else {
            self.target(&request.url)
        };
        let client = match &request.proxy {
            Some(address) => self.proxied(address)?.1,
            None => self.no_redirect.clone(),
        };
        let mut builder = match request.method {
            Method::Get => client.get(&target),
            Method::Post => client.post(&target),
        };
        for (name, value) in &request.headers {
            // A body carries its own content type, as .NET's content
            // headers do: one `Content-Type` goes.
            if request.body.is_some() && name.eq_ignore_ascii_case("content-type") {
                continue;
            }
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(cookie) = request.cookie_header() {
            builder = builder.header(reqwest::header::COOKIE, cookie);
        }
        if let Some((content_type, body)) = &request.body {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, content_type.as_str())
                .body(body.clone());
        }
        if let Some(t) = request.timeout {
            builder = builder.timeout(t);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| transport_error(&e, &request.url))?;
        let status = response.status().as_u16();
        let version = response.version();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str().to_string(), v.to_string())))
            .collect();
        let data = crate::http::read_body(response, crate::http::MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| match e {
                crate::http::BodyError::Transport(e) => transport_error(&e, &request.url),
                other => FetchError::Unreadable(other.to_string()),
            })?;
        let set_cookies: Vec<String> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.clone())
            .collect();
        let cookies = response_cookies(request, &set_cookies, chrono::Utc::now());
        let response = Response {
            request: request.clone(),
            status,
            headers,
            cookies,
            data,
            elapsed_ms: started.elapsed().as_millis() as i64,
        };
        trace_response(
            request.method.as_str(),
            &request.url,
            status,
            version,
            response.content_type(),
            &response.data,
            response.elapsed_ms,
        );
        Ok(response)
    }

    /// `HttpClient.ExecuteAsync`: the redirects followed when the request
    /// allows it (a `POST` becoming a `GET` on 300, 301, 302 and 303), each
    /// carrying the cookies the last answer left; an error status refused
    /// unless the request suppresses it.
    pub(crate) async fn execute(
        &self,
        request: Request,
        minimum: StdDuration,
    ) -> Result<Response, FetchError> {
        self.execute_on(request, Some(minimum), false).await
    }

    async fn execute_on(
        &self,
        mut request: Request,
        turn: Option<StdDuration>,
        any_host: bool,
    ) -> Result<Response, FetchError> {
        let mut response = self.send_once(&request, turn, any_host).await?;
        if request.allow_auto_redirect && response.has_redirect() {
            let mut chain = vec![request.url.clone()];
            let mut gathered: Vec<(String, String)> = Vec::new();
            loop {
                let next = response.redirect_url();
                request.url = next.clone();
                tracing::trace!(target: "HttpClient", "Redirected to {}", crate::http::redact(&next));
                chain.push(next);
                if chain.len() > MAX_REDIRECTS {
                    return Err(FetchError::Unreadable(format!(
                        "Too many automatic redirections were attempted for {}",
                        chain.join(" -> ")
                    )));
                }
                let force_get = match response.status {
                    300..=302 => request.method == Method::Post,
                    303 => request.method != Method::Get,
                    _ => false,
                };
                if force_get {
                    request.method = Method::Get;
                    request.body = None;
                }
                for (k, v) in &response.cookies {
                    if let Some(slot) = gathered.iter_mut().find(|(n, _)| n == k) {
                        slot.1 = v.clone();
                    } else {
                        gathered.push((k.clone(), v.clone()));
                    }
                }
                request.cookies = response
                    .cookies
                    .iter()
                    .map(|(k, v)| (k.clone(), Some(v.clone())))
                    .collect();
                response = self.send_once(&request, turn, any_host).await?;
                // `response.Cookies.Add(responseCookies)`.
                for (k, v) in &gathered {
                    if !response.cookies.iter().any(|(n, _)| n == k) {
                        response.cookies.push((k.clone(), v.clone()));
                    }
                }
                if !response.has_redirect() {
                    break;
                }
            }
        }
        if !request.suppress_http_error && response.has_http_error() {
            let kind = if response.status == 429 {
                AnswerError::TooManyRequests
            } else if response.has_server_error() {
                AnswerError::Server
            } else {
                AnswerError::UnexpectedStatus
            };
            return Err(FetchError::Answered(Box::new(answer_of(&response)), kind));
        }
        Ok(response)
    }

    /// The proxies whose tags meet the indexer's
    /// (`IndexerHttpClient.GetProxies`): the first HTTP or SOCKS one and
    /// the first FlareSolverr; an indexer with no tags has none; an
    /// indexer not saved yet (a test of a new one) with none of its own
    /// takes any FlareSolverr.
    pub(crate) async fn proxies_for(
        &self,
        ctx: &ProxyContext,
    ) -> Result<(Option<String>, Option<Solver>), FetchError> {
        if ctx.indexer_id > 0 && ctx.tags.is_empty() {
            return Ok((None, None));
        }
        let proxies = self
            .db
            .call(|c| store::providers::list_providers(c, ProviderKind::IndexerProxy))
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let tagged = |p: &&crate::model::Provider| p.tags.iter().any(|t| ctx.tags.contains(t));
        // A proxy of the indexer's tags with no address fails the request,
        // as the original's `Uri` would: it never goes out directly.
        let address = match proxies
            .iter()
            .filter(tagged)
            .find(|p| p.implementation != "FlareSolverr")
        {
            Some(p) => Some(
                crate::prowlarr::proxies::address(p)
                    .ok_or_else(|| FetchError::Transport(format!("Invalid proxy: {} has no host", p.name)))?,
            ),
            None => None,
        };
        let solvers: Vec<_> = proxies
            .iter()
            .filter(|p| p.implementation == "FlareSolverr")
            .collect();
        let mut chosen = solvers.iter().find(|p| tagged(p));
        if chosen.is_none() && address.is_none() && ctx.indexer_id == 0 {
            chosen = solvers.first();
        }
        Ok((
            address,
            chosen.map(|chosen| Solver {
                host: chosen.settings["host"].as_str().unwrap_or("").to_string(),
                request_timeout: chosen.settings["requestTimeout"].as_i64().unwrap_or(60),
            }),
        ))
    }

    /// `IndexerHttpClient.ExecuteProxiedAsync`.
    pub(crate) async fn execute_proxied(
        &self,
        request: Request,
        ctx: &ProxyContext,
    ) -> Result<Response, FetchError> {
        self.execute_proxied_with(request, ctx, None, false).await
    }

    /// [`Service::execute_proxied`] with the request to the site, the one
    /// sent before any challenge is seen, waiting `short` at most and,
    /// with `retry`, asked once more after a time-out. The solver's call
    /// and the request sent again with its solution keep their own waits:
    /// a solve under way is never cut short nor run twice.
    async fn execute_proxied_with(
        &self,
        mut request: Request,
        ctx: &ProxyContext,
        short: Option<StdDuration>,
        retry: bool,
    ) -> Result<Response, FetchError> {
        let (address, solver) = self.proxies_for(ctx).await?;
        request.proxy = address;
        let Some(solver) = solver else {
            return self.execute_short(request, ctx, short, retry).await;
        };
        // PreRequest: tried as it is, its errors kept; the solved user
        // agent of the host when the request has none. Not in the original
        // (#155): after a restart, the one the indexer keeps with its
        // cookies, sent with them only.
        request.suppress_http_error = true;
        let host = request.host();
        if request.header("User-Agent").is_none_or(|ua| ua.trim().is_empty()) {
            let kept = self.solver_agents.lock().recover().get(&host).cloned();
            let kept = match kept {
                Some(ua) => Some(ua),
                None if request.cookie_header().is_some() => {
                    self.stored_solver_agent(ctx.indexer_id, &host).await
                }
                None => None,
            };
            if let Some(ua) = kept {
                request.set_header("User-Agent", Some(&ua));
            }
        }
        let response = self.execute_short(request, ctx, short, retry).await?;
        if !is_cloudflare_protected(&response) {
            return Ok(response);
        }
        // PostResponse: solved, then sent again with the solution.
        // Kept under the host the answer came from, after any redirect;
        // not in the original (#155), also under the host asked first, so
        // that a redirect (to `www.`) is not challenged again, and with the
        // indexer's cookies, so that a restart keeps it.
        let mut again = response.request.clone();
        if short.is_some() {
            // The request's own wait: a short one is set only where it had none.
            again.timeout = None;
        }
        let solution = self.solve(&solver, &again, ctx, &host).await?;
        self.keep_solver_agent(ctx.indexer_id, solution_hosts(&again, &host), &solution.1)
            .await;
        again.set_header("User-Agent", Some(&solution.1));
        for (name, value) in solution.0 {
            again.cookies.retain(|(n, _)| *n != name);
            again.cookies.push((name, Some(value)));
        }
        self.execute(again, ctx.rate_limit).await
    }

    /// The solver's user agent, for the next requests to `hosts`: in
    /// memory, and with the indexer's cookies (#155).
    async fn keep_solver_agent(&self, indexer_id: i64, hosts: Vec<String>, agent: &str) {
        {
            let mut agents = self.solver_agents.lock().recover();
            for h in &hosts {
                agents.insert(h.clone(), agent.to_string());
            }
        }
        self.store_solver_agent(indexer_id, hosts, agent).await;
    }

    /// Not in the original (#165): the solution of a solve whose search
    /// gave up before it came, kept as a solve's that went through is: the
    /// user agent ([`Service::keep_solver_agent`]) and the indexer's
    /// cookies, those it keeps still valid and those the request was sent
    /// with overlaid by the solver's, for 30 days (`UpdateCookies` after a
    /// search). The next request of the indexer goes to the site with them.
    async fn keep_cut_solution(
        &self,
        again: &Request,
        ctx: &ProxyContext,
        asked_host: &str,
        solution: &(Vec<(String, String)>, String),
    ) {
        self.keep_solver_agent(ctx.indexer_id, solution_hosts(again, asked_host), &solution.1)
            .await;
        if ctx.indexer_id <= 0 {
            return;
        }
        let now = chrono::Utc::now();
        let mut cookies = self.stored_cookies(ctx.indexer_id, now).await.unwrap_or_default();
        let sent = again
            .cookies
            .iter()
            .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)));
        for (name, value) in sent.chain(solution.0.iter().cloned()) {
            cookies.retain(|(n, _)| *n != name);
            cookies.push((name, value));
        }
        self.store_cookies(
            ctx.indexer_id,
            Some(&cookies),
            Some(now + chrono::Duration::days(30)),
        )
        .await;
    }

    /// Not in the original (#155): the solver's user agent the indexer
    /// keeps for `host`, while the cookies it was solved with last.
    async fn stored_solver_agent(&self, indexer_id: i64, host: &str) -> Option<String> {
        if indexer_id <= 0 {
            return None;
        }
        let stored = self
            .db
            .call(move |c| store::prowlarr::solver_user_agents(c, indexer_id))
            .await
            .ok()?;
        if stored.cookies.is_none() || stored.cookies_expiration.is_none_or(|u| u < chrono::Utc::now()) {
            return None;
        }
        let agents: serde_json::Map<String, Value> = serde_json::from_str(stored.agents.as_deref()?).ok()?;
        agents.get(host)?.as_str().map(str::to_string)
    }

    /// Not in the original (#155): the solver's user agent kept with the
    /// indexer's cookies, under each of `hosts`.
    async fn store_solver_agent(&self, indexer_id: i64, hosts: Vec<String>, agent: &str) {
        if indexer_id <= 0 {
            return;
        }
        let agent = agent.to_string();
        let stored = self
            .db
            .call(move |c| {
                let stored = store::prowlarr::solver_user_agents(c, indexer_id)?;
                let mut agents: serde_json::Map<String, Value> = stored
                    .agents
                    .as_deref()
                    .and_then(|a| serde_json::from_str(a).ok())
                    .unwrap_or_default();
                for h in hosts {
                    agents.insert(h, Value::String(agent.clone()));
                }
                store::prowlarr::set_solver_user_agents(c, indexer_id, &Value::Object(agents).to_string())
            })
            .await;
        if let Err(e) = stored {
            tracing::warn!("Unable to keep the solver's user agent: {e}");
        }
    }

    /// One request to the site, waiting `short` at most when given and,
    /// with `retry`, asked once more after a time-out; a time-out is
    /// worded with the time it waited, not `HttpClient`'s 100 s.
    async fn execute_short(
        &self,
        mut request: Request,
        ctx: &ProxyContext,
        short: Option<StdDuration>,
        retry: bool,
    ) -> Result<Response, FetchError> {
        let Some(timeout) = short else {
            return self.execute(request, ctx.rate_limit).await;
        };
        request.timeout = Some(timeout);
        let mut outcome = self.execute(request.clone(), ctx.rate_limit).await;
        if retry && matches!(outcome, Err(FetchError::Timeout(_))) {
            tracing::debug!(
                "No answer from {} within {} s, asking again",
                crate::http::redact(&request.url),
                timeout.as_secs()
            );
            tokio::time::sleep(self.retry_delay(ctx, 0)).await;
            outcome = self.execute(request, ctx.rate_limit).await;
        }
        outcome.map_err(|e| match e {
            FetchError::Timeout(_) => super::cardigann::timed_out(timeout),
            e => e,
        })
    }

    /// The wait before the `attempt`-th retry: the indexer's rate limit,
    /// doubled each time (the service's limit caps it, so the tests' zero
    /// is none).
    fn retry_delay(&self, ctx: &ProxyContext, attempt: u32) -> StdDuration {
        let interval = *self.rate_limit.read().recover();
        interval.min(ctx.rate_limit) * 2u32.pow(attempt)
    }

    /// `HttpIndexerBase.ExecuteRequestAsync`'s retry: an answer of 5xx or
    /// 408 asked again twice, after the indexer's rate limit, then twice
    /// that.
    ///
    /// A request of a search someone waits for (`short`, from
    /// [`Criteria::short_timeout`](crate::prowlarr::search::Criteria::short_timeout))
    /// waits the service's interactive timeout at most, unless the indexer
    /// sets a Query Timeout of its own (`request.timeout`, which wins).
    /// That holds for the request to the site only: behind a FlareSolverr
    /// proxy, the solver's call and the request sent again with its
    /// solution keep their waits ([`Service::execute_proxied_with`]). The
    /// first request that times out is asked once more after the rate
    /// limit; a second time-out fails the indexer for this search, as any
    /// other error does.
    pub(crate) async fn execute_with_retries(
        &self,
        request: &Request,
        ctx: &ProxyContext,
        short: bool,
    ) -> Result<Response, FetchError> {
        let short = (short && request.timeout.is_none()).then(|| self.interactive_timeout());
        let mut response = self
            .execute_proxied_with(request.clone(), ctx, short, true)
            .await?;
        for attempt in 0..2u32 {
            if !(response.has_server_error() || response.status == 408) {
                break;
            }
            tokio::time::sleep(self.retry_delay(ctx, attempt)).await;
            // The request as it was last sent: the original retries the
            // `HttpRequest` that `PostResponse` gave the solver's cookies
            // and user agent, so a retry meets no challenge again (#153).
            response = self
                .execute_proxied_with(response.request, ctx, short, false)
                .await?;
        }
        Ok(response)
    }

    /// `IndexerProxyBase.Test`: the Servarr service's `/ping` asked
    /// through the proxy (FlareSolverr: asked of the solver).
    pub async fn test_proxy(&self, p: &crate::model::Provider) -> Vec<crate::validation::ValidationFailure> {
        use crate::prowlarr::proxies::{self, ProxyKind};
        let Some(kind) = ProxyKind::of(&p.implementation) else {
            return Vec::new();
        };
        // Neither the solver's request nor the `/ping` has a `RateLimit`:
        // no turn of its host. The solver's waits its queue's (#157).
        let outcome = match kind {
            ProxyKind::FlareSolverr => {
                let solver = Solver {
                    host: p.settings["host"].as_str().unwrap_or("").to_string(),
                    request_timeout: p.settings["requestTimeout"].as_i64().unwrap_or(60),
                };
                let mut ping = Request::new(Method::Get, proxies::PING_URL);
                ping.allow_auto_redirect = true;
                let mut call = match self.solver_call(&solver, &ping).await {
                    Ok(call) => call,
                    Err(e) => return vec![proxies::unable_to_connect(&e.message())],
                };
                call.suppress_http_error = false;
                self.solver_exchange(&solver, call, &p.name).await
            }
            _ => {
                let mut ping = Request::new(Method::Get, proxies::PING_URL);
                ping.proxy = proxies::address(p);
                self.execute_on(ping, None, false).await
            }
        };
        match outcome {
            Ok(response) => {
                let mut failures = Vec::new();
                if kind == ProxyKind::FlareSolverr && response.status != 200 {
                    failures.push(proxies::bad_request(response.status));
                }
                if kind != ProxyKind::FlareSolverr && response.status == 400 {
                    failures.push(proxies::bad_request(response.status));
                }
                if kind == ProxyKind::FlareSolverr
                    && serde_json::from_slice::<Value>(&response.data).is_err()
                    && !response.data.is_empty()
                {
                    failures.push(proxies::unable_to_connect(
                        "Unexpected character encountered while parsing value",
                    ));
                }
                failures
            }
            // `HttpException`'s message names the request as it was made.
            Err(FetchError::Answered(answer, _)) => vec![proxies::unable_to_connect(&format!(
                "HTTP request failed: [{}:{}] [{}] at [{}]",
                answer.status,
                crate::prowlarr::applications::status_name(answer.status),
                if kind == ProxyKind::FlareSolverr {
                    "POST"
                } else {
                    "GET"
                },
                crate::http::redact(&answer.url)
            ))],
            Err(e) => vec![proxies::unable_to_connect(&e.message())],
        }
    }

    /// The solver's request for one of the indexer's
    /// (`GenerateFlareSolverrRequest`).
    async fn solver_call(&self, solver: &Solver, request: &Request) -> Result<Request, FetchError> {
        let failed = |m: String| FetchError::Unreadable(m);
        let max_timeout = solver.request_timeout * 1000;
        // The general proxy, whose address the clearance is bound to; its
        // fields left out when unset, as the original's serializer does.
        let outbound = self
            .db
            .call(|c| crate::outbound::Outbound::load(c))
            .await
            .unwrap_or_default();
        let mut proxy = serde_json::Map::new();
        if let Some((url, username, password)) = outbound.proxy.as_ref().map(|p| p.solver_fields()) {
            proxy.insert("url".into(), Value::String(url));
            if let Some(u) = username {
                proxy.insert("username".into(), Value::String(u));
            }
            if let Some(p) = password {
                proxy.insert("password".into(), Value::String(p));
            }
        }
        let proxy = Value::Object(proxy);
        let body = match request.method {
            Method::Get => {
                json!({"cmd": "request.get", "url": request.url, "proxy": proxy, "maxTimeout": max_timeout})
            }
            Method::Post => {
                let content_type = request.body.as_ref().map(|(c, _)| c.clone()).unwrap_or_default();
                let lower = content_type.to_lowercase();
                if lower.contains("application/x-www-form-urlencoded") {
                    json!({
                        "cmd": "request.post",
                        "url": request.url,
                        "proxy": proxy,
                        "postData": request.content().unwrap_or_default(),
                        "headers": {"contentType": content_type},
                        "maxTimeout": max_timeout,
                    })
                } else if lower.contains("multipart/form-data") || lower.contains("text/html") {
                    return Err(failed(format!("Unimplemented POST Content-Type: {content_type}")));
                } else {
                    return Err(failed(format!("Unsupported POST Content-Type: {content_type}")));
                }
            }
        };
        tracing::debug!(
            "Cloudflare Detected, Applying FlareSolverr Proxy to request {}",
            crate::http::redact(&request.url)
        );
        let mut call = Request::new(Method::Post, format!("{}/v1", solver.host.trim_end_matches('/')));
        call.allow_auto_redirect = true;
        call.suppress_http_error = true;
        call.set_header("Accept", Some("application/json"));
        call.body = Some(("application/json".into(), body.to_string().into_bytes()));
        call.timeout = Some(StdDuration::from_secs((solver.request_timeout + 5).max(1) as u64));
        Ok(call)
    }

    /// Not in the original (#157): a turn of the solver's queue (the
    /// service's concurrency, per solver), and what is left of `limit`
    /// once it came. The wait counts against the call's own timeout: a
    /// call whose turn does not come in time fails as a time-out, and
    /// leaves the queue.
    async fn solver_turn(
        &self,
        solver: &Solver,
        limit: StdDuration,
        who: &str,
    ) -> Result<(tokio::sync::OwnedSemaphorePermit, StdDuration), FetchError> {
        let queue = self.solver_queue(&solver.host);
        let started = Instant::now();
        let turn = match queue.clone().try_acquire_owned() {
            Ok(turn) => turn,
            Err(_) => match tokio::time::timeout(limit, queue.acquire_owned()).await {
                Ok(Ok(turn)) => {
                    tracing::debug!(
                        "{who}: waited {} ms for FlareSolverr's turn",
                        started.elapsed().as_millis()
                    );
                    turn
                }
                _ => {
                    tracing::debug!(
                        "{who}: FlareSolverr's turn did not come within {} s",
                        limit.as_secs()
                    );
                    return Err(super::cardigann::timed_out(limit));
                }
            },
        };
        let left = limit.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Err(super::cardigann::timed_out(limit));
        }
        Ok((turn, left))
    }

    fn call_limit(solver: &Solver, call: &Request) -> StdDuration {
        call.timeout
            .unwrap_or_else(|| StdDuration::from_secs((solver.request_timeout + 5).max(1) as u64))
    }

    /// A call to the solver once its turn came ([`Service::solver_turn`]).
    /// `GenerateFlareSolverrRequest` sets no `RateLimit`, so the call
    /// waits no turn of the solver's host (#147).
    async fn solver_exchange(
        &self,
        solver: &Solver,
        mut call: Request,
        who: &str,
    ) -> Result<Response, FetchError> {
        let (_turn, left) = self
            .solver_turn(solver, Self::call_limit(solver, &call), who)
            .await?;
        call.timeout = Some(left);
        self.execute_on(call, None, true).await
    }

    /// The solver's cookies and user agent for a request. Not in the
    /// original (#157): once its turn came, a solution the same solver
    /// gave for the same host while this one waited is taken instead of
    /// solving again; the turn is held until this one's is kept.
    ///
    /// Not in the original (#165), whose call is cancelled with the
    /// search: once its turn came, the call runs on a task of its own,
    /// under its own timeout, and holds the turn until it ends. The search
    /// waits for it what is left of its time, and fails past it as it did;
    /// a solution that comes after is kept for the indexer's next request
    /// ([`Service::keep_cut_solution`]).
    async fn solve(
        &self,
        solver: &Solver,
        request: &Request,
        ctx: &ProxyContext,
        asked_host: &str,
    ) -> Result<(Vec<(String, String)>, String), FetchError> {
        let who = ctx.indexer_name.as_str();
        let asked = Instant::now();
        let mut call = self.solver_call(solver, request).await?;
        let (turn, left) = self
            .solver_turn(solver, Self::call_limit(solver, &call), who)
            .await?;
        let key = (solver.host.trim_end_matches('/').to_string(), request.host());
        if let Some((_, cookies, agent)) = self
            .solver_solutions
            .lock()
            .recover()
            .get(&key)
            .filter(|(at, _, _)| *at >= asked)
            .cloned()
        {
            tracing::debug!("{who}: FlareSolverr solved {} while it waited, reused", key.1);
            return Ok((cookies, agent));
        }
        let Some(me) = self.me() else {
            // An unshared service: the call is cut with the search.
            call.timeout = Some(left);
            let outcome = self.solver_answer(key, call).await;
            drop(turn);
            return outcome;
        };
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let (again, ctx, asked_host) = (request.clone(), ctx.clone(), asked_host.to_string());
        tokio::spawn(async move {
            let _turn = turn;
            let site = key.1.clone();
            let outcome = me.solver_answer(key, call).await;
            if let Err(Ok(solution)) = tx.send(outcome) {
                tracing::info!(
                    "{}: FlareSolverr solved {site} after the search gave up, kept for its next request",
                    ctx.indexer_name
                );
                me.keep_cut_solution(&again, &ctx, &asked_host, &solution).await;
            }
        });
        match tokio::time::timeout(left, &mut rx).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(FetchError::Transport(
                "FlareSolverr's call ended without an answer".into(),
            )),
            Err(_) => {
                // Closed first: an answer that came meanwhile is taken
                // here, and any later one is kept by the call's task.
                rx.close();
                rx.try_recv().unwrap_or_else(|_| {
                    tracing::debug!(
                        "{who}: no answer from FlareSolverr within {} s, the solve goes on",
                        left.as_secs()
                    );
                    Err(FetchError::Timeout(crate::indexers::HTTP_CLIENT_TIMED_OUT.into()))
                })
            }
        }
    }

    /// The solver's answer to `call`, its solution kept under `key` (the
    /// solver's host and the site's) for the calls that waited (#157).
    async fn solver_answer(
        &self,
        key: (String, String),
        call: Request,
    ) -> Result<(Vec<(String, String)>, String), FetchError> {
        let failed = |m: String| FetchError::Unreadable(m);
        let answer = self.execute_on(call, None, true).await?;
        if answer.status != 200 && answer.status != 500 {
            return Err(failed(format!(
                "HTTP StatusCode not 200 or 500. Status is :{}",
                crate::indexers::reason_phrase(answer.status).replace(' ', "")
            )));
        }
        let parsed: Value = serde_json::from_slice(&answer.data).unwrap_or(Value::Null);
        let solution = &parsed["solution"];
        let cookies: Vec<(String, String)> = solution["cookies"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|c| {
                        Some((
                            c["name"].as_str()?.to_string(),
                            c["value"].as_str().unwrap_or("").to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if cookies.is_empty() {
            return Err(failed("Empty cookies returned by FlareSolverr.".into()));
        }
        let agent = solution["userAgent"].as_str().unwrap_or("").to_string();
        self.solver_solutions
            .lock()
            .recover()
            .insert(key, (Instant::now(), cookies.clone(), agent.clone()));
        Ok((cookies, agent))
    }
}

/// The hosts a solution is kept under: the one the answer came from,
/// after any redirect, and, not in the original (#155), the one asked
/// first, so that a redirect (to `www.`) is not challenged again.
fn solution_hosts(again: &Request, asked_host: &str) -> Vec<String> {
    let mut hosts = vec![again.host()];
    if asked_host != hosts[0] {
        hosts.push(asked_host.to_string());
    }
    hosts
}

#[cfg(test)]
mod tests {
    //! The proxies against a local stand-in: a page Cloudflare guards, a
    //! hop to another host, and a solver whose answer the test picks.

    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response as AxumResponse};
    use axum::routing::{get, post};
    use axum::Router;
    use serde_json::{json, Value};

    use super::*;
    use crate::model::Provider;
    use crate::{Db, Personality};

    const CHALLENGE: &str = "<html><head><title>Just a moment...</title></head></html>";

    #[derive(Default)]
    struct Stand {
        /// The solver's answer: 200 with cookies, 200 without, or this status.
        solver_status: Mutex<u16>,
        solver_empty: Mutex<bool>,
        solver_bodies: Mutex<Vec<Value>>,
        guarded_hits: Mutex<usize>,
        port: Mutex<u16>,
        /// How long the solver takes, and the guarded page once solved.
        solver_delay: Mutex<StdDuration>,
        page_delay: Mutex<StdDuration>,
        stalled_hits: Mutex<usize>,
        /// How many server errors the guarded page answers once solved.
        solved_errors: Mutex<usize>,
    }

    async fn guarded(State(s): State<Arc<Stand>>, headers: HeaderMap) -> AxumResponse {
        *s.guarded_hits.lock().unwrap() += 1;
        let cookie = headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let ua = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if cookie.contains("cf_clearance=solved") && ua == "Solved/1.0" {
            let failing = {
                let mut errors = s.solved_errors.lock().unwrap();
                let failing = *errors > 0;
                *errors = errors.saturating_sub(1);
                failing
            };
            if failing {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            let delay = *s.page_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            return "the page".into_response();
        }
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [
                (header::SERVER, "cloudflare"),
                (header::CONTENT_TYPE, "text/html"),
            ],
            CHALLENGE,
        )
            .into_response()
    }

    async fn hop(State(s): State<Arc<Stand>>) -> AxumResponse {
        let port = *s.port.lock().unwrap();
        (
            StatusCode::FOUND,
            [(header::LOCATION, format!("http://localhost:{port}/guarded"))],
        )
            .into_response()
    }

    async fn echo(headers: HeaderMap) -> String {
        headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    }

    /// Two cookies, each in a `Set-Cookie` of its own.
    async fn two_cookies() -> AxumResponse {
        (
            axum::response::AppendHeaders([
                (
                    header::SET_COOKIE,
                    "XSRF-TOKEN=cookie1; Max-Age=7200; path=/; secure; samesite=lax",
                ),
                (
                    header::SET_COOKIE,
                    "laravel_session=cookie2; Max-Age=7200; path=/; secure; httponly; samesite=lax",
                ),
            ]),
            "the page",
        )
            .into_response()
    }

    async fn hop_echo(State(s): State<Arc<Stand>>) -> AxumResponse {
        let port = *s.port.lock().unwrap();
        (
            StatusCode::FOUND,
            [(header::LOCATION, format!("http://localhost:{port}/echo"))],
        )
            .into_response()
    }

    /// A site that does not answer in time.
    async fn stalled(State(s): State<Arc<Stand>>) -> AxumResponse {
        *s.stalled_hits.lock().unwrap() += 1;
        tokio::time::sleep(StdDuration::from_secs(5)).await;
        "late".into_response()
    }

    async fn solver(State(s): State<Arc<Stand>>, body: String) -> AxumResponse {
        let delay = *s.solver_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        s.solver_bodies
            .lock()
            .unwrap()
            .push(serde_json::from_str(&body).unwrap_or(Value::Null));
        let status = *s.solver_status.lock().unwrap();
        if status != 200 {
            return StatusCode::from_u16(status).unwrap().into_response();
        }
        let cookies = if *s.solver_empty.lock().unwrap() {
            json!([])
        } else {
            json!([{"name": "cf_clearance", "value": "solved"}])
        };
        axum::Json(json!({
            "status": "ok",
            "solution": {"cookies": cookies, "userAgent": "Solved/1.0"},
        }))
        .into_response()
    }

    async fn setup() -> (Arc<Service>, Arc<Stand>, String) {
        let stand = Arc::new(Stand::default());
        *stand.solver_status.lock().unwrap() = 200;
        let app = Router::new()
            .route("/guarded", get(guarded).post(guarded))
            .route("/hop", get(hop))
            .route("/echo", get(echo))
            .route("/hop-echo", get(hop_echo))
            .route("/two-cookies", get(two_cookies))
            .route("/stalled", get(stalled))
            .route("/v1", post(solver))
            .with_state(stand.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        *stand.port.lock().unwrap() = address.port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
        let http = crate::http::Clients::new(Personality::Prowlarr);
        let service = Service::shared(db, http.client, http.no_redirect);
        service.set_rate_limit(StdDuration::ZERO);
        (service, stand, format!("http://{address}"))
    }

    async fn add_proxy(service: &Service, id: i64, implementation: &str, base: &str, tags: Vec<i64>) {
        let p = Provider {
            kind: ProviderKind::IndexerProxy,
            id,
            name: format!("{implementation} {id}"),
            implementation: implementation.into(),
            config_contract: format!("{implementation}Settings"),
            settings: json!({"host": base, "requestTimeout": 5}),
            tags,
            attributes: json!({}),
        };
        service
            .db
            .call(move |c| store::providers::insert_provider(c, &p))
            .await
            .unwrap();
    }

    fn ctx(tags: Vec<i64>) -> ProxyContext {
        ProxyContext {
            indexer_id: 7,
            indexer_name: "Indexer 7".into(),
            tags,
            rate_limit: StdDuration::ZERO,
        }
    }

    /// What a stand-in proxy saw: the connections and the user it was
    /// given.
    #[derive(Default)]
    struct ProxySeen {
        connections: std::sync::atomic::AtomicUsize,
        user: Mutex<Option<String>>,
        /// A SOCKS5 request's target as it came: `domain name:port` or
        /// `ip:port`.
        socks5_target: Mutex<Option<String>>,
    }

    async fn pipe(a: tokio::net::TcpStream, b: tokio::net::TcpStream) {
        let (mut ar, mut aw) = a.into_split();
        let (mut br, mut bw) = b.into_split();
        let _ = tokio::join!(
            tokio::io::copy(&mut ar, &mut bw),
            tokio::io::copy(&mut br, &mut aw)
        );
    }

    /// A stand-in HTTP, SOCKS4 or SOCKS5 proxy on a free port, which
    /// passes each connection on to where it was asked to.
    async fn stand_in_proxy(kind: &'static str) -> (String, Arc<ProxySeen>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(ProxySeen::default());
        let shared = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                let seen = shared.clone();
                tokio::spawn(async move {
                    seen.connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let target = match kind {
                        "http" => {
                            let mut head = Vec::new();
                            let mut byte = [0u8; 1];
                            while !head.ends_with(b"\r\n\r\n") {
                                if client.read_exact(&mut byte).await.is_err() {
                                    return;
                                }
                                head.push(byte[0]);
                            }
                            let text = String::from_utf8_lossy(&head).to_string();
                            let first = text.lines().next().unwrap_or("").to_string();
                            let mut parts = first.split(' ');
                            let (method, uri) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                            let url = reqwest::Url::parse(uri).unwrap();
                            let authority = format!(
                                "{}:{}",
                                url.host_str().unwrap(),
                                url.port_or_known_default().unwrap()
                            );
                            let mut upstream = tokio::net::TcpStream::connect(&authority).await.unwrap();
                            let path = &uri[uri.find(url.path()).unwrap_or(0)..];
                            let rest = &text[first.len()..];
                            upstream
                                .write_all(format!("{method} {path} HTTP/1.1{rest}").as_bytes())
                                .await
                                .unwrap();
                            pipe(client, upstream).await;
                            return;
                        }
                        "socks4" => {
                            let mut head = [0u8; 8];
                            client.read_exact(&mut head).await.unwrap();
                            let mut byte = [0u8; 1];
                            loop {
                                client.read_exact(&mut byte).await.unwrap();
                                if byte[0] == 0 {
                                    break;
                                }
                            }
                            let port = u16::from_be_bytes([head[2], head[3]]);
                            let ip = std::net::Ipv4Addr::new(head[4], head[5], head[6], head[7]);
                            client.write_all(&[0, 0x5a, 0, 0, 0, 0, 0, 0]).await.unwrap();
                            format!("{ip}:{port}")
                        }
                        _ => {
                            let mut greeting = [0u8; 2];
                            client.read_exact(&mut greeting).await.unwrap();
                            let mut methods = vec![0u8; greeting[1] as usize];
                            client.read_exact(&mut methods).await.unwrap();
                            if methods.contains(&2) {
                                client.write_all(&[5, 2]).await.unwrap();
                                let mut v = [0u8; 2];
                                client.read_exact(&mut v).await.unwrap();
                                let mut user = vec![0u8; v[1] as usize];
                                client.read_exact(&mut user).await.unwrap();
                                let mut len = [0u8; 1];
                                client.read_exact(&mut len).await.unwrap();
                                let mut password = vec![0u8; len[0] as usize];
                                client.read_exact(&mut password).await.unwrap();
                                *seen.user.lock().unwrap() = Some(format!(
                                    "{}:{}",
                                    String::from_utf8_lossy(&user),
                                    String::from_utf8_lossy(&password)
                                ));
                                client.write_all(&[1, 0]).await.unwrap();
                            } else {
                                client.write_all(&[5, 0]).await.unwrap();
                            }
                            let mut request = [0u8; 4];
                            client.read_exact(&mut request).await.unwrap();
                            let (host, kind) = match request[3] {
                                1 => {
                                    let mut ip = [0u8; 4];
                                    client.read_exact(&mut ip).await.unwrap();
                                    (std::net::Ipv4Addr::from(ip).to_string(), "ip")
                                }
                                _ => {
                                    let mut len = [0u8; 1];
                                    client.read_exact(&mut len).await.unwrap();
                                    let mut name = vec![0u8; len[0] as usize];
                                    client.read_exact(&mut name).await.unwrap();
                                    (String::from_utf8_lossy(&name).to_string(), "domain name")
                                }
                            };
                            let mut port = [0u8; 2];
                            client.read_exact(&mut port).await.unwrap();
                            *seen.socks5_target.lock().unwrap() = Some(format!("{kind} {host}"));
                            client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                            format!("{host}:{}", u16::from_be_bytes(port))
                        }
                    };
                    let upstream = tokio::net::TcpStream::connect(target).await.unwrap();
                    pipe(client, upstream).await;
                });
            }
        });
        (address, seen)
    }

    async fn add_hop_proxy(
        service: &Service,
        id: i64,
        implementation: &str,
        address: &str,
        user: &str,
        tags: Vec<i64>,
    ) {
        let (host, port) = address.rsplit_once(':').unwrap();
        let p = Provider {
            kind: ProviderKind::IndexerProxy,
            id,
            name: format!("{implementation} {id}"),
            implementation: implementation.into(),
            config_contract: format!("{implementation}Settings"),
            settings: json!({"host": host, "port": port.parse::<i64>().unwrap(), "username": user, "password": "secret word"}),
            tags,
            attributes: json!({}),
        };
        service
            .db
            .call(move |c| store::providers::insert_provider(c, &p))
            .await
            .unwrap();
        service.proxies_changed();
    }

    #[tokio::test]
    async fn http_and_socks_proxies_carry_the_requests_of_their_tags() {
        use std::sync::atomic::Ordering;
        let (service, _stand, base) = setup().await;
        for (id, implementation, kind, user) in [
            (1, "Http", "http", ""),
            (2, "Socks4", "socks4", ""),
            (3, "Socks5", "socks5", "someone"),
        ] {
            let (address, seen) = stand_in_proxy(kind).await;
            add_hop_proxy(&service, id, implementation, &address, user, vec![10 + id]).await;
            // By name for SOCKS5, which hands the name to the proxy to
            // resolve; by address for SOCKS4, which resolves here and
            // carries no IPv6 (`localhost` may be `::1` first).
            let target = if kind == "socks5" {
                base.replace("127.0.0.1", "localhost")
            } else {
                base.clone()
            };
            let mut request = Request::new(Method::Get, format!("{target}/echo"));
            request.cookies.push(("c".into(), Some("1".into())));
            let answer = service
                .execute_proxied(request, &ctx(vec![10 + id]))
                .await
                .unwrap();
            assert_eq!(answer.status, 200, "{implementation}");
            assert_eq!(answer.content(), "c=1", "{implementation}");
            assert_eq!(
                seen.connections.load(Ordering::SeqCst),
                1,
                "{implementation} carried it"
            );
            if !user.is_empty() {
                assert_eq!(seen.user.lock().unwrap().as_deref(), Some("someone:secret word"));
            }
            if kind == "socks5" {
                assert_eq!(
                    seen.socks5_target.lock().unwrap().as_deref(),
                    Some("domain name localhost"),
                    "the proxy resolves the name"
                );
            }
            // An indexer of other tags goes its own way.
            let request = Request::new(Method::Get, format!("{base}/echo"));
            service.execute_proxied(request, &ctx(vec![99])).await.unwrap();
            assert_eq!(
                seen.connections.load(Ordering::SeqCst),
                1,
                "{implementation} left alone"
            );
        }
        // A proxy with no host: the request fails, it does not go direct.
        add_hop_proxy(&service, 8, "Http", ":8080", "", vec![60]).await;
        let request = Request::new(Method::Get, format!("{base}/echo"));
        let err = service
            .execute_proxied(request, &ctx(vec![60]))
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Transport(_)), "{err:?}");
        // A proxy that is not there: the request fails, it does not leave
        // from the machine's own address.
        add_hop_proxy(&service, 9, "Http", "127.0.0.1:9", "", vec![50]).await;
        let request = Request::new(Method::Get, format!("{base}/echo"));
        let err = service
            .execute_proxied(request, &ctx(vec![50]))
            .await
            .unwrap_err();
        assert!(matches!(err, FetchError::Transport(_)), "{err:?}");
    }

    /// Behind FlareSolverr, an interactive search's request to the site
    /// waits the short timeout and is asked once more (TorrentDownload,
    /// tagged for Byparr, hung a minute before any challenge); the
    /// solver's call and the request sent again with its solution, each
    /// longer than the short timeout here, keep their own waits.
    #[tokio::test]
    async fn behind_flaresolverr_only_the_request_to_the_site_gets_the_short_timeout() {
        let (service, stand, base) = setup().await;
        let short = StdDuration::from_millis(300);
        service.set_interactive_timeout(short);
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;

        let started = Instant::now();
        let request = Request::new(Method::Get, format!("{base}/stalled"));
        let err = service
            .execute_with_retries(&request, &ctx(vec![3]), true)
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < StdDuration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            matches!(&err, FetchError::Timeout(m) if m.contains("Timeout of 0 seconds")),
            "{err:?}"
        );
        assert_eq!(*stand.stalled_hits.lock().unwrap(), 2, "asked once more");
        assert!(stand.solver_bodies.lock().unwrap().is_empty());

        *stand.solver_delay.lock().unwrap() = short * 2;
        *stand.page_delay.lock().unwrap() = short * 2;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let answer = service
            .execute_with_retries(&request, &ctx(vec![3]), true)
            .await
            .unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(stand.solver_bodies.lock().unwrap().len(), 1, "solved once");
        assert_eq!(*stand.guarded_hits.lock().unwrap(), 2);
    }

    /// Each `Set-Cookie` of an answer is a cookie of its own, as the
    /// original keeps them since 3.2 (`HttpHeaderFixture`'s
    /// `should_keep_multiple_set_cookie_headers_separate`): its earlier
    /// releases joined them, and kept the first alone.
    #[tokio::test]
    async fn each_set_cookie_of_an_answer_is_kept() {
        let (service, _stand, base) = setup().await;
        let request = Request::new(Method::Get, format!("{base}/two-cookies"));
        let answer = service.execute_proxied(request, &ctx(vec![])).await.unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(
            answer.cookies,
            [
                ("XSRF-TOKEN".to_string(), "cookie1".to_string()),
                ("laravel_session".to_string(), "cookie2".to_string()),
            ]
        );
    }

    /// A solved request that answers a server error is asked again as it
    /// was sent, the solver's cookies and user agent on it: the original's
    /// retry sends the same `HttpRequest`, which `PostResponse` changed
    /// (#153). The challenge is not met again.
    #[tokio::test]
    async fn a_retry_after_a_solve_keeps_the_solution() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        *stand.solved_errors.lock().unwrap() = 1;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let answer = service
            .execute_with_retries(&request, &ctx(vec![3]), false)
            .await
            .unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(stand.solver_bodies.lock().unwrap().len(), 1, "solved once");
        // The challenge, the solved request's 500, its retry.
        assert_eq!(*stand.guarded_hits.lock().unwrap(), 3);
        assert_eq!(
            answer.request.cookies,
            [("cf_clearance".to_string(), Some("solved".to_string()))],
            "the cookies the indexer keeps"
        );
    }

    #[tokio::test]
    async fn a_guarded_get_is_solved_with_the_general_proxy_and_sent_again() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.content(), "the page");
        // No general proxy: the object without its fields.
        let sent = stand.solver_bodies.lock().unwrap()[0].clone();
        assert_eq!(sent["cmd"], "request.get");
        assert_eq!(sent["url"], format!("{base}/guarded"));
        assert_eq!(sent["maxTimeout"], 5000);
        assert_eq!(sent["proxy"], json!({}));

        service
            .db
            .call(|c| {
                for (k, v) in [
                    ("proxyenabled", "True"),
                    ("proxytype", "Socks5"),
                    ("proxyhostname", "proxy.example"),
                    ("proxyport", "1080"),
                    ("proxyusername", "user"),
                    ("proxypassword", ""),
                ] {
                    store::config::set_config(c, k, v)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        // A fresh request (the user agent is cached by now, the cookie not).
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        let sent = stand.solver_bodies.lock().unwrap()[1].clone();
        assert_eq!(
            sent["proxy"],
            json!({"url": "socks5://proxy.example:1080", "username": "user"})
        );
    }

    #[tokio::test]
    async fn a_guarded_form_post_is_solved_as_a_post() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        let mut request = Request::new(Method::Post, format!("{base}/guarded"));
        request.set_form(&[("user".into(), "a b".into()), ("pass".into(), "x&y".into())]);
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.status, 200);
        let sent = stand.solver_bodies.lock().unwrap()[0].clone();
        assert_eq!(sent["cmd"], "request.post");
        assert_eq!(sent["postData"], "user=a+b&pass=x%26y");
        assert_eq!(
            sent["headers"]["contentType"],
            "application/x-www-form-urlencoded"
        );
    }

    #[tokio::test]
    async fn a_solver_without_cookies_or_with_another_status_fails_as_the_originals() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        *stand.solver_empty.lock().unwrap() = true;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let err = service.execute_proxied(request, &ctx(vec![3])).await.unwrap_err();
        assert!(
            matches!(&err, FetchError::Unreadable(m) if m == "Empty cookies returned by FlareSolverr."),
            "{err:?}"
        );
        *stand.solver_status.lock().unwrap() = 502;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let err = service.execute_proxied(request, &ctx(vec![3])).await.unwrap_err();
        assert!(
            matches!(&err, FetchError::Unreadable(m) if m == "HTTP StatusCode not 200 or 500. Status is :BadGateway"),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn the_solver_is_called_for_each_indexer_without_waiting_its_hosts_turn() {
        // Three sites behind Cloudflare and one solver, each its own host
        // (the mock answers them by name), the service's 2 s turn on.
        #[derive(Default)]
        struct Seen {
            solver_calls: Mutex<Vec<Instant>>,
        }
        async fn site(headers: HeaderMap) -> AxumResponse {
            let cookie = headers
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if cookie.contains("cf_clearance=solved") {
                return "the page".into_response();
            }
            (
                StatusCode::FORBIDDEN,
                [
                    (header::SERVER, "cloudflare"),
                    (header::CONTENT_TYPE, "text/html"),
                ],
                CHALLENGE,
            )
                .into_response()
        }
        async fn solver(State(s): State<Arc<Seen>>) -> AxumResponse {
            s.solver_calls.lock().unwrap().push(Instant::now());
            axum::Json(json!({
                "status": "ok",
                "solution": {"cookies": [{"name": "cf_clearance", "value": "solved"}], "userAgent": "Solved/1.0"},
            }))
            .into_response()
        }
        let (service, _stand, _base) = setup().await;
        let seen = Arc::new(Seen::default());
        let app = Router::new()
            .route("/{site}/guarded", get(site))
            .route("/solver.invalid/v1", post(solver))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        service.set_upstream(Some(base));
        let interval = StdDuration::from_secs(2);
        service.set_rate_limit(interval);
        // Three calls at once: what is measured is the host's turn, not the
        // solver's queue (#157).
        service.set_solver_concurrency(3);
        add_proxy(&service, 1, "FlareSolverr", "http://solver.invalid:8191", vec![3]).await;

        let started = Instant::now();
        let search = |n: i64| {
            let request = Request::new(Method::Get, format!("https://site{n}.example/guarded"));
            let ctx = ProxyContext {
                indexer_id: n,
                tags: vec![3],
                rate_limit: interval,
                ..ProxyContext::default()
            };
            let service = &service;
            async move { service.execute_proxied(request, &ctx).await }
        };
        let answers = tokio::join!(search(1), search(2), search(3));
        let elapsed = started.elapsed();
        for answer in [answers.0, answers.1, answers.2] {
            assert_eq!(answer.unwrap().content(), "the page");
        }
        let calls = seen.solver_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        // The solver's host has no turn: none waited for one, none taken.
        assert!(
            !service
                .last_request
                .lock()
                .unwrap()
                .contains_key("solver.invalid"),
            "the solver's calls are not counted"
        );
        let spread = calls
            .iter()
            .max()
            .unwrap()
            .duration_since(*calls.iter().min().unwrap());
        assert!(
            spread < interval / 2,
            "the solver's calls waited turns: {spread:?}"
        );
        // Each site's own turn is kept: its request again waits it.
        assert!(elapsed >= interval, "{elapsed:?}");
    }

    #[tokio::test]
    async fn the_solved_user_agent_is_kept_under_the_host_after_the_redirect() {
        let (service, _stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        let mut request = Request::new(Method::Get, format!("{base}/hop"));
        request.allow_auto_redirect = true;
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.content(), "the page");
        let agents = service.solver_agents.lock().unwrap().clone();
        assert_eq!(agents.get("localhost").map(String::as_str), Some("Solved/1.0"));
        // Not in the original (#155): also under the host asked first.
        assert_eq!(agents.get("127.0.0.1").map(String::as_str), Some("Solved/1.0"));
        // The next request to that host carries it.
        let port = base.rsplit(':').next().unwrap();
        let mut request = Request::new(Method::Get, format!("http://localhost:{port}/guarded"));
        request.set_cookie("cf_clearance", Some("solved".into()));
        let answer = service.execute(request.clone(), StdDuration::ZERO).await;
        assert!(answer.is_err(), "no user agent without the proxy");
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.content(), "the page");
    }

    /// The user agents indexer 7 keeps, as stored.
    async fn stored_agents(service: &Service) -> Option<Value> {
        let stored = service
            .db
            .call(|c| store::prowlarr::solver_user_agents(c, 7))
            .await
            .unwrap();
        stored.agents.map(|a| serde_json::from_str(&a).unwrap())
    }

    /// A service over the same database: a restart, nothing in memory.
    fn restarted(service: &Service) -> Service {
        let http = crate::http::Clients::new(Personality::Prowlarr);
        let again = Service::new(service.db.clone(), http.client, http.no_redirect);
        again.set_rate_limit(StdDuration::ZERO);
        again
    }

    #[tokio::test]
    async fn after_a_restart_the_stored_user_agent_goes_with_the_cookie_until_it_expires() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        let request = Request::new(Method::Get, format!("{base}/guarded"));
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(
            stored_agents(&service).await,
            Some(json!({"127.0.0.1": "Solved/1.0"}))
        );
        // What the indexer then keeps (`UpdateCookies`).
        let cookies = [("cf_clearance".to_string(), "solved".to_string())];
        let now = chrono::Utc::now();
        service
            .store_cookies(7, Some(&cookies), Some(now + chrono::Duration::days(30)))
            .await;
        let with_cookie = |url: String| {
            let mut r = Request::new(Method::Get, url);
            r.set_cookies(&cookies);
            r.cookie_scope = Some("127.0.0.1".into());
            r
        };

        let service = restarted(&service);
        let answer = service
            .execute_proxied(with_cookie(format!("{base}/guarded")), &ctx(vec![3]))
            .await
            .unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(stand.solver_bodies.lock().unwrap().len(), 1, "not solved again");
        assert_eq!(
            answer.request.header("User-Agent").map(str::to_string).as_deref(),
            Some("Solved/1.0")
        );
        // Another indexer's request, or one without the cookie: none.
        let mut other = with_cookie(format!("{base}/guarded"));
        let ctx8 = ProxyContext {
            indexer_id: 8,
            ..ctx(vec![3])
        };
        other.set_header("User-Agent", None);
        let answer = restarted(&service).execute_proxied(other, &ctx8).await.unwrap();
        assert_eq!(
            stand.solver_bodies.lock().unwrap().len(),
            2,
            "{}",
            answer.content()
        );
        let service = restarted(&service);
        let answer = service
            .execute_proxied(Request::new(Method::Get, format!("{base}/echo")), &ctx(vec![3]))
            .await
            .unwrap();
        assert_ne!(
            answer.request.header("User-Agent").map(str::to_string).as_deref(),
            Some("Solved/1.0")
        );
        // A host the cookie does not go to: none, though one is kept for it.
        service
            .db
            .call(|c| {
                store::prowlarr::set_solver_user_agents(
                    c,
                    7,
                    r#"{"127.0.0.1": "Solved/1.0", "localhost": "Solved/1.0"}"#,
                )
            })
            .await
            .unwrap();
        let port = base.rsplit(':').next().unwrap();
        let answer = restarted(&service)
            .execute_proxied(
                with_cookie(format!("http://localhost:{port}/echo")),
                &ctx(vec![3]),
            )
            .await
            .unwrap();
        assert_ne!(
            answer.request.header("User-Agent").map(str::to_string).as_deref(),
            Some("Solved/1.0")
        );

        // The cookie expired: the user agent with it.
        service
            .store_cookies(7, Some(&cookies), Some(now - chrono::Duration::minutes(1)))
            .await;
        let solves = stand.solver_bodies.lock().unwrap().len();
        restarted(&service)
            .execute_proxied(with_cookie(format!("{base}/guarded")), &ctx(vec![3]))
            .await
            .unwrap();
        assert_eq!(
            stand.solver_bodies.lock().unwrap().len(),
            solves + 1,
            "solved again"
        );
        // Cookies cleared (a failed login): the user agents go too.
        service.store_cookies(7, None, None).await;
        assert_eq!(stored_agents(&service).await, None);
    }

    #[tokio::test]
    async fn a_status_row_without_user_agents_still_loads() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        // A row as an older build wrote it: cookies, no user agents.
        let cookies = [("cf_clearance".to_string(), "solved".to_string())];
        service
            .store_cookies(
                7,
                Some(&cookies),
                Some(chrono::Utc::now() + chrono::Duration::days(30)),
            )
            .await;
        assert_eq!(stored_agents(&service).await, None);
        assert_eq!(
            service.stored_cookies(7, chrono::Utc::now()).await,
            Some(cookies.to_vec())
        );
        let mut request = Request::new(Method::Get, format!("{base}/guarded"));
        request.set_cookies(&cookies);
        let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(answer.content(), "the page");
        assert_eq!(stand.solver_bodies.lock().unwrap().len(), 1);
        assert_eq!(
            stored_agents(&service).await,
            Some(json!({"127.0.0.1": "Solved/1.0"}))
        );
    }

    #[tokio::test]
    async fn after_a_redirect_and_a_restart_the_first_host_is_not_challenged_again() {
        let (service, stand, base) = setup().await;
        add_proxy(&service, 1, "FlareSolverr", &base, vec![3]).await;
        let mut request = Request::new(Method::Get, format!("{base}/hop"));
        request.allow_auto_redirect = true;
        service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
        assert_eq!(
            stored_agents(&service).await,
            Some(json!({"localhost": "Solved/1.0", "127.0.0.1": "Solved/1.0"}))
        );
        let cookies = [("cf_clearance".to_string(), "solved".to_string())];
        service
            .store_cookies(
                7,
                Some(&cookies),
                Some(chrono::Utc::now() + chrono::Duration::days(30)),
            )
            .await;
        // The first host, in memory and after a restart, carries it.
        for service in [&service, &restarted(&service)] {
            let mut request = Request::new(Method::Get, format!("{base}/hop"));
            request.allow_auto_redirect = true;
            request.set_cookies(&cookies);
            let answer = service.execute_proxied(request, &ctx(vec![3])).await.unwrap();
            assert_eq!(answer.content(), "the page");
        }
        assert_eq!(stand.solver_bodies.lock().unwrap().len(), 1, "solved once");
    }

    #[tokio::test]
    async fn the_sites_cookies_go_to_its_host_and_subdomains_only() {
        let (service, _stand, base) = setup().await;
        let port = base.rsplit(':').next().unwrap().to_string();
        let mut request = Request::new(Method::Get, format!("{base}/echo"));
        request.set_cookie("session", Some("secret".into()));
        request.cookie_scope = Some("127.0.0.1".into());
        let answer = service.execute(request.clone(), StdDuration::ZERO).await.unwrap();
        assert_eq!(answer.content(), "session=secret");
        // A grab on another host carries no cookie...
        request.url = format!("http://localhost:{port}/echo");
        let answer = service.execute(request.clone(), StdDuration::ZERO).await.unwrap();
        assert_eq!(answer.content(), "");
        // ...nor does a redirect there.
        request.url = format!("{base}/hop-echo");
        request.allow_auto_redirect = true;
        let answer = service.execute(request, StdDuration::ZERO).await.unwrap();
        assert_eq!(answer.request.host(), "localhost");
        assert_eq!(answer.content(), "");
        // A subdomain of the site is the site.
        let mut sub = Request::new(Method::Get, "https://dl.tracker.example/x");
        sub.set_cookie("session", Some("secret".into()));
        sub.cookie_scope = Some("tracker.example".into());
        assert_eq!(sub.cookie_header().as_deref(), Some("session=secret"));
        sub.url = "https://eviltracker.example/x".into();
        assert_eq!(sub.cookie_header(), None);
    }

    /// A solver that takes `delay` and counts the calls under way, and
    /// sites by name: `/<host>/guarded` behind Cloudflare until solved,
    /// `/<host>/open` never (#157).
    #[derive(Default)]
    struct Queue {
        delay: Mutex<StdDuration>,
        under_way: Mutex<usize>,
        most: Mutex<usize>,
        calls: Mutex<usize>,
    }

    async fn queue_stand(delay: StdDuration, request_timeout: i64) -> (Arc<Service>, Arc<Queue>) {
        async fn site(
            axum::extract::Path(page): axum::extract::Path<(String, String)>,
            headers: HeaderMap,
        ) -> AxumResponse {
            let cookie = headers
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if page.1 == "open" || cookie.contains("cf_clearance=solved") {
                return "the page".into_response();
            }
            (
                StatusCode::FORBIDDEN,
                [
                    (header::SERVER, "cloudflare"),
                    (header::CONTENT_TYPE, "text/html"),
                ],
                CHALLENGE,
            )
                .into_response()
        }
        async fn solver(State(q): State<Arc<Queue>>) -> AxumResponse {
            {
                let mut under_way = q.under_way.lock().unwrap();
                *under_way += 1;
                *q.calls.lock().unwrap() += 1;
                let mut most = q.most.lock().unwrap();
                *most = (*most).max(*under_way);
            }
            let delay = *q.delay.lock().unwrap();
            tokio::time::sleep(delay).await;
            *q.under_way.lock().unwrap() -= 1;
            axum::Json(json!({
                "status": "ok",
                "solution": {"cookies": [{"name": "cf_clearance", "value": "solved"}], "userAgent": "Solved/1.0"},
            }))
            .into_response()
        }
        let (service, _stand, _base) = setup().await;
        let queue = Arc::new(Queue::default());
        *queue.delay.lock().unwrap() = delay;
        let app = Router::new()
            .route("/{site}/{page}", get(site))
            .route("/solver.invalid/v1", post(solver))
            .with_state(queue.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        service.set_upstream(Some(base));
        let p = Provider {
            kind: ProviderKind::IndexerProxy,
            id: 1,
            name: "Byparr".into(),
            implementation: "FlareSolverr".into(),
            config_contract: "FlareSolverrSettings".into(),
            settings: json!({"host": "http://solver.invalid:8191", "requestTimeout": request_timeout}),
            tags: vec![3],
            attributes: json!({}),
        };
        service
            .db
            .call(move |c| store::providers::insert_provider(c, &p))
            .await
            .unwrap();
        (service, queue)
    }

    fn indexer(n: i64) -> ProxyContext {
        ProxyContext {
            indexer_id: n,
            indexer_name: format!("Indexer {n}"),
            tags: vec![3],
            rate_limit: StdDuration::ZERO,
        }
    }

    async fn fetch(service: &Service, n: i64, page: &str) -> Result<Response, FetchError> {
        let request = Request::new(Method::Get, format!("https://site{n}.example/{page}"));
        service.execute_proxied(request, &indexer(n)).await
    }

    #[tokio::test]
    async fn the_tagged_indexers_of_one_search_take_the_solver_in_turns() {
        for limit in [1usize, 2] {
            let (service, queue) = queue_stand(StdDuration::from_millis(300), 5).await;
            service.set_solver_concurrency(limit);
            let answers = tokio::join!(
                fetch(&service, 1, "guarded"),
                fetch(&service, 2, "guarded"),
                fetch(&service, 3, "guarded"),
                fetch(&service, 4, "guarded"),
            );
            for answer in [answers.0, answers.1, answers.2, answers.3] {
                assert_eq!(answer.unwrap().content(), "the page");
            }
            assert_eq!(*queue.calls.lock().unwrap(), 4);
            assert_eq!(*queue.most.lock().unwrap(), limit, "at most {limit} at once");
        }
    }

    #[tokio::test]
    async fn a_queued_call_takes_the_solution_that_came_while_it_waited() {
        // Two requests to one site at once (two applications' RSS syncs),
        // both challenged: one solve, the second takes its solution.
        let (service, queue) = queue_stand(StdDuration::from_millis(300), 5).await;
        let request = || Request::new(Method::Get, "https://site1.example/guarded");
        let ctx = indexer(1);
        let (a, b) = tokio::join!(
            service.execute_proxied(request(), &ctx),
            service.execute_proxied(request(), &ctx),
        );
        assert_eq!(a.unwrap().content(), "the page");
        assert_eq!(b.unwrap().content(), "the page");
        assert_eq!(*queue.calls.lock().unwrap(), 1);

        // A solution from before the request was asked is not taken: the
        // site challenged it after that solve.
        let mut stale = request();
        stale
            .cookies
            .push(("cf_clearance".into(), Some("expired".into())));
        assert_eq!(
            service
                .execute_proxied(stale, &indexer(1))
                .await
                .unwrap()
                .content(),
            "the page"
        );
        assert_eq!(*queue.calls.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn a_request_that_meets_no_challenge_does_not_wait_for_the_solver() {
        let (service, queue) = queue_stand(StdDuration::from_secs(3), 5).await;
        let solving = fetch(&service, 1, "guarded");
        let others = async {
            // Once the solve is under way.
            while *queue.under_way.lock().unwrap() == 0 {
                tokio::time::sleep(StdDuration::from_millis(10)).await;
            }
            let started = Instant::now();
            // A site with no challenge, and one whose clearance is kept.
            assert_eq!(fetch(&service, 2, "open").await.unwrap().content(), "the page");
            let mut cleared = Request::new(Method::Get, "https://site3.example/guarded");
            cleared
                .cookies
                .push(("cf_clearance".into(), Some("solved".into())));
            let answer = service.execute_proxied(cleared, &indexer(3)).await.unwrap();
            assert_eq!(answer.content(), "the page");
            started.elapsed()
        };
        let (solved, waited) = tokio::join!(solving, others);
        assert_eq!(solved.unwrap().content(), "the page");
        assert!(waited < StdDuration::from_secs(1), "{waited:?}");
        assert_eq!(*queue.calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_queued_call_past_its_timeout_fails_and_leaves_the_queue() {
        // Request Timeout 0: each call to the solver waits 5 s in all.
        let (service, queue) = queue_stand(StdDuration::from_secs(3), 0).await;
        let held = service
            .solver_queue("http://solver.invalid:8191")
            .acquire_owned()
            .await
            .unwrap();
        let started = Instant::now();
        let late = fetch(&service, 1, "guarded");
        let release = async {
            tokio::time::sleep(StdDuration::from_secs(3)).await;
            drop(held);
        };
        let (late, ()) = tokio::join!(late, release);
        let elapsed = started.elapsed();
        // Its turn came after 3 s, the solver takes 3 more: the wait
        // counted, it failed at 5 s as a time-out.
        assert!(matches!(late, Err(FetchError::Timeout(_))), "{late:?}");
        assert!(elapsed < StdDuration::from_millis(5800), "{elapsed:?}");

        // A call whose turn never comes fails at 5 s without a call, and
        // the next one is not held by it.
        let held = service
            .solver_queue("http://solver.invalid:8191")
            .acquire_owned()
            .await
            .unwrap();
        *queue.delay.lock().unwrap() = StdDuration::ZERO;
        let calls = *queue.calls.lock().unwrap();
        let started = Instant::now();
        let never = fetch(&service, 2, "guarded").await;
        assert!(matches!(never, Err(FetchError::Timeout(_))), "{never:?}");
        assert!(started.elapsed() >= StdDuration::from_secs(5));
        assert_eq!(*queue.calls.lock().unwrap(), calls, "no call without a turn");
        drop(held);
        let started = Instant::now();
        assert_eq!(fetch(&service, 3, "guarded").await.unwrap().content(), "the page");
        assert!(started.elapsed() < StdDuration::from_secs(1));
    }

    /// The solver's turn held for `hold`, then the call of indexer 1 to a
    /// solver that takes 2 s: with Request Timeout 0 (5 s in all), the
    /// search gives up 1 s into the solve, as in #165.
    async fn cut_solve(service: &Service) -> Result<Response, FetchError> {
        let held = service
            .solver_queue("http://solver.invalid:8191")
            .acquire_owned()
            .await
            .unwrap();
        let release = async {
            tokio::time::sleep(StdDuration::from_secs(4)).await;
            drop(held);
        };
        let (cut, ()) = tokio::join!(fetch(service, 1, "guarded"), release);
        cut
    }

    #[tokio::test]
    async fn a_solve_the_search_gave_up_on_is_kept_for_the_indexer() {
        let (service, queue) = queue_stand(StdDuration::from_secs(2), 0).await;
        let started = Instant::now();
        let cut = cut_solve(&service).await;
        // The search fails at its timeout, with the error it had.
        assert!(
            matches!(&cut, Err(FetchError::Timeout(m)) if m == crate::indexers::HTTP_CLIENT_TIMED_OUT),
            "{cut:?}"
        );
        assert!(
            started.elapsed() < StdDuration::from_millis(5800),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(*queue.calls.lock().unwrap(), 1, "the solve had started");
        // Nothing kept yet: the solver has not answered.
        assert_eq!(service.stored_cookies(1, chrono::Utc::now()).await, None);

        // Once it answers, the indexer keeps the solution.
        let deadline = Instant::now() + StdDuration::from_secs(5);
        let cookies = loop {
            if let Some(c) = service.stored_cookies(1, chrono::Utc::now()).await {
                break c;
            }
            assert!(Instant::now() < deadline, "the solution was not kept");
            tokio::time::sleep(StdDuration::from_millis(50)).await;
        };
        assert_eq!(cookies, vec![("cf_clearance".to_string(), "solved".to_string())]);
        let (_, until) = service
            .db
            .call(|c| store::prowlarr::indexer_cookies(c, 1))
            .await
            .unwrap();
        let days = (until.unwrap() - chrono::Utc::now()).num_days();
        assert!((29..=30).contains(&days), "{days}");
        let stored = service
            .db
            .call(|c| store::prowlarr::solver_user_agents(c, 1))
            .await
            .unwrap();
        let agents: Value = serde_json::from_str(&stored.agents.unwrap()).unwrap();
        assert_eq!(agents, json!({"site1.example": "Solved/1.0"}));
        assert_eq!(
            service
                .solver_agents
                .lock()
                .unwrap()
                .get("site1.example")
                .map(String::as_str),
            Some("Solved/1.0")
        );
        // And the turn was held until then: free again.
        assert!(service
            .solver_queue("http://solver.invalid:8191")
            .try_acquire_owned()
            .is_ok());
    }

    #[tokio::test]
    async fn the_next_request_goes_to_the_site_with_the_kept_solution() {
        let (service, queue) = queue_stand(StdDuration::from_secs(2), 0).await;
        assert!(cut_solve(&service).await.is_err());
        let deadline = Instant::now() + StdDuration::from_secs(5);
        let cookies = loop {
            if let Some(c) = service.stored_cookies(1, chrono::Utc::now()).await {
                break c;
            }
            assert!(Instant::now() < deadline, "the solution was not kept");
            tokio::time::sleep(StdDuration::from_millis(50)).await;
        };
        // The indexer's next request, with its cookies as the engine sets
        // them (`GetIndexerCookies`): straight to the site, no solver. Also
        // after a restart, with the user agent kept with the cookies.
        let next = || {
            let mut r = Request::new(Method::Get, "https://site1.example/guarded");
            r.set_cookies(&cookies);
            r.cookie_scope = Some("site1.example".into());
            r
        };
        let again = restarted(&service);
        again.set_upstream(service.upstream.read().unwrap().clone());
        for service in [service.clone(), Arc::new(again)] {
            let started = Instant::now();
            let answer = service.execute_proxied(next(), &indexer(1)).await.unwrap();
            assert_eq!(answer.content(), "the page");
            assert_eq!(answer.request.header("User-Agent"), Some("Solved/1.0"));
            assert!(answer
                .request
                .cookie_header()
                .unwrap()
                .contains("cf_clearance=solved"));
            assert!(started.elapsed() < StdDuration::from_secs(1));
        }
        assert_eq!(*queue.calls.lock().unwrap(), 1, "not solved again");
    }
}
