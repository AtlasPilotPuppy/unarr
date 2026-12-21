//! Radarr's six TMDb import lists, after the originals' `TMDb*Import`,
//! their request generators, parsers and settings validators, and the
//! parts of `HttpImportListBase` they go through: Company, Keyword, List,
//! Person, Popular and User. All ask TMDb itself (`api.themoviedb.org`),
//! with the key the original ships (`RadarrCloudRequestBuilder.TMDB`);
//! the user's lists with the user's own token instead.

use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Months, Utc};
use serde_json::{json, Value};

use crate::importlists::simkl::Failure;
use crate::indexers::request::escape_data_string;
use crate::metadata::Upstreams;
use crate::movies::simkl::ListMovie;
use crate::net_regex;
use crate::parser::netregex::Lazy;
use crate::validation::ValidationFailure;

/// The implementations, as the schema names them.
pub const IMPLEMENTATIONS: [&str; 6] = [
    "TMDbCompanyImport",
    "TMDbKeywordImport",
    "TMDbListImport",
    "TMDbPersonImport",
    "TMDbPopularImport",
    "TMDbUserImport",
];

/// The list whose sign-in `RequestAction` answers.
pub const USER: &str = "TMDbUserImport";

const API: &str = "https://api.themoviedb.org";

/// `RadarrCloudRequestBuilder.AuthToken`: Radarr's own read access token,
/// public in its source.
const AUTH_TOKEN: &str = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJhdWQiOiIxYTczNzMzMDE5NjFkMDNmOTdmODUzYTg3NmRkMTIxMiIsInN1YiI6IjU4NjRmNTkyYzNhMzY4MGFiNjAxNzUzNCIsInNjb3BlcyI6WyJhcGlfcmVhZCJdLCJ2ZXJzaW9uIjoxfQ.gh1BwogCCKOda6xj9FRMgAAj_RYKMMPC3oNlcBtlmwk";

/// `TMDbUserSettings.OAuthUrl`.
const OAUTH_URL: &str = "https://www.themoviedb.org/auth/access";

/// `HttpImportListBase.RateLimit`: between two pages of a list.
const RATE_LIMIT: StdDuration = StdDuration::from_secs(2);

/// `HttpImportListBase.MaxNumResultsPerQuery`.
const MAX_RESULTS: usize = 1000;

/// `TMDbPopularRequestGenerator.MaxPages`.
const POPULAR_PAGES: i64 = 3;

/// `TMDbLanguageCodes`, in the enum's order: a setting's value is the index.
const LANGUAGES: [&str; 38] = [
    "da", "nl", "en", "fi", "fr", "de", "el", "hu", "it", "ja", "ko", "no", "pl", "pt", "ru", "es", "sv",
    "tr", "vi", "zh", "ta", "te", "hi", "bn", "ro", "mk", "sl", "ml", "kn", "sq", "af", "mr", "tl", "ur",
    "rm", "mn", "ka", "ga",
];

static VOTE_AVERAGE_RE: Lazy = net_regex!(r"^(?!0\d)\d*(\.\d{1})?$");
static POSITIVE_RE: Lazy = net_regex!(r"^[1-9][0-9]*$");
static CERTIFICATION_RE: Lazy = net_regex!(r"^\bNR\b|\bG\b|\bPG\b|\bPG\-13\b|\bR\b|\bNC\-17\b$");
static IDS_RE: Lazy = net_regex!(r"^\d+([,|]\d+)*$");

pub fn is_tmdb(implementation: &str) -> bool {
    IMPLEMENTATIONS.contains(&implementation)
}

/// One of the six lists with its stored settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Company,
    Keyword,
    List,
    Person,
    Popular,
    User,
}

/// A list's settings as stored, read the way its `*Settings` class has them.
#[derive(Debug, Clone)]
pub struct Settings {
    kind: Kind,
    v: Value,
}

/// A setting read as a string: `None` when it is not set (`null`).
fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn blank(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(|s| s.trim().is_empty())
}

impl Settings {
    /// `None` for an implementation that is not a TMDb list.
    pub fn new(implementation: &str, settings: &Value) -> Option<Settings> {
        let kind = match implementation {
            "TMDbCompanyImport" => Kind::Company,
            "TMDbKeywordImport" => Kind::Keyword,
            "TMDbListImport" => Kind::List,
            "TMDbPersonImport" => Kind::Person,
            "TMDbPopularImport" => Kind::Popular,
            "TMDbUserImport" => Kind::User,
            _ => return None,
        };
        Some(Settings {
            kind,
            v: settings.clone(),
        })
    }

    fn text(&self, key: &str) -> Option<String> {
        text_of(&self.v[key])
    }

    fn flag(&self, key: &str) -> bool {
        self.v[key].as_bool().unwrap_or(false)
    }

    fn filter(&self, key: &str) -> Option<String> {
        text_of(&self.v["filterCriteria"][key])
    }

    /// `TMDbPopularSettings.TMDbListType`: the API's spelling, or the
    /// database's (`tmDbListType`, camel-cased by .NET) of an imported row.
    fn popular_type(&self) -> i64 {
        self.v["tMDbListType"]
            .as_i64()
            .or_else(|| self.v["tmDbListType"].as_i64())
            .unwrap_or(2)
    }

    fn user_list_type(&self) -> i64 {
        self.v["listType"].as_i64().unwrap_or(1)
    }

    /// The `*SettingsValidator` rules, in the order the original runs them.
    pub fn validate(&self) -> Vec<ValidationFailure> {
        let mut failures = Vec::new();
        let format = |property: &str, value: &Option<String>| {
            ValidationFailure::setting(
                property,
                &format!(
                    "'{}' is not in the correct format.",
                    crate::validation::display_name(property)
                ),
                json!(value),
            )
        };
        // `Matches`: a value that is not set passes.
        let mismatched = |value: &Option<String>| value.as_deref().is_some_and(|s| !POSITIVE_RE.is_match(s));
        match self.kind {
            Kind::Company | Kind::Keyword | Kind::Person => {
                let (property, key) = match self.kind {
                    Kind::Company => ("CompanyId", "companyId"),
                    Kind::Keyword => ("KeywordId", "keywordId"),
                    _ => ("PersonId", "personId"),
                };
                let id = self.text(key);
                if mismatched(&id) {
                    failures.push(format(property, &id));
                }
                if self.kind == Kind::Person {
                    let credits = [
                        ("PersonCast", "personCast"),
                        ("PersonCastDirector", "personCastDirector"),
                        ("PersonCastProducer", "personCastProducer"),
                        ("PersonCastSound", "personCastSound"),
                        ("PersonCastWriting", "personCastWriting"),
                    ];
                    if !credits.iter().any(|(_, key)| self.flag(key)) {
                        for (property, _) in credits {
                            failures.push(ValidationFailure::setting(
                                property,
                                "Must Select One Credit Type Option",
                                json!(false),
                            ));
                        }
                    }
                }
            }
            Kind::List => {
                let id = self.text("listId");
                if mismatched(&id) {
                    failures.push(format("ListId", &id));
                }
                if blank(&id) {
                    failures.push(ValidationFailure::setting_not_empty("ListId", json!(id)));
                }
            }
            Kind::Popular => {
                let rules: [(&str, &str, &Lazy, &str); 7] = [
                    (
                        "MinVoteAverage",
                        "minVoteAverage",
                        &VOTE_AVERAGE_RE,
                        "Minimum vote average must be between 0 and 10",
                    ),
                    (
                        "MinVotes",
                        "minVotes",
                        &POSITIVE_RE,
                        "Minimum votes must be greater than 0",
                    ),
                    (
                        "Certification",
                        "certification",
                        &CERTIFICATION_RE,
                        "Not a valid certification",
                    ),
                    (
                        "IncludeGenreIds",
                        "includeGenreIds",
                        &IDS_RE,
                        "Genre Ids must be comma (,) or pipe (|) separated number ids",
                    ),
                    (
                        "ExcludeGenreIds",
                        "excludeGenreIds",
                        &IDS_RE,
                        "Genre Ids must be comma (,) or pipe (|) separated number ids",
                    ),
                    (
                        "IncludeCompanyIds",
                        "includeCompanyIds",
                        &IDS_RE,
                        "Company Ids must be comma (,) or pipe (|) separated number ids",
                    ),
                    (
                        "ExcludeCompanyIds",
                        "excludeCompanyIds",
                        &IDS_RE,
                        "Company Ids must be comma (,) or pipe (|) separated number ids",
                    ),
                ];
                for (property, key, re, message) in rules {
                    let value = self.filter(key);
                    if !blank(&value) && !re.is_match(value.as_deref().unwrap_or("")) {
                        failures.push(ValidationFailure::setting(
                            &format!("FilterCriteria.{property}"),
                            message,
                            json!(value),
                        ));
                    }
                }
            }
            Kind::User => {
                if self.user_list_type() == 0 {
                    failures.push(ValidationFailure::setting_not_empty("ListType", json!(0)));
                }
                for (property, key) in [("AccessToken", "accessToken"), ("AccountId", "accountId")] {
                    let value = self.text(key);
                    if blank(&value) {
                        failures.push(ValidationFailure::setting_not_empty(property, json!(value)));
                    }
                }
            }
        }
        failures
    }

    /// What the request generator asks: the address, its query, and how
    /// its pages are counted.
    fn plan(&self, now: DateTime<Utc>) -> Plan {
        let id = |key: &str| self.text(key).unwrap_or_default();
        let filter = |key: &str| self.filter(key).filter(|s| !s.trim().is_empty());
        let mut query: Vec<(String, String)> = Vec::new();
        let mut add = |k: &str, v: String| query.push((k.to_string(), v));
        let (path, accept_json, bearer, pages) = match self.kind {
            Kind::Company | Kind::Keyword => {
                let (param, key) = if self.kind == Kind::Company {
                    ("with_companies", "companyId")
                } else {
                    ("with_keywords", "keywordId")
                };
                add(param, id(key));
                (
                    "3/discover/movie".to_string(),
                    false,
                    AUTH_TOKEN.to_string(),
                    Pages::Counted,
                )
            }
            Kind::List => (
                format!("4/list/{}", id("listId")),
                false,
                AUTH_TOKEN.to_string(),
                Pages::Counted,
            ),
            Kind::Person => (
                format!("3/person/{}/movie_credits", id("personId")),
                true,
                AUTH_TOKEN.to_string(),
                Pages::One,
            ),
            Kind::Popular => {
                let day = |d: DateTime<Utc>| d.format("%Y-%m-%d").to_string();
                let today = day(now);
                match self.popular_type() {
                    1 => {
                        add(
                            "primary_release_date.gte",
                            day(now.checked_sub_months(Months::new(3)).unwrap_or(now)),
                        );
                        add("primary_release_date.lte", today);
                    }
                    2 => add("sort_by", "popularity.desc".into()),
                    3 => add("sort_by", "vote_average.desc".into()),
                    4 => {
                        add("primary_release_date.gte", today);
                        add(
                            "primary_release_date.lte",
                            day(now.checked_add_months(Months::new(3)).unwrap_or(now)),
                        );
                    }
                    _ => {}
                }
                if let Some(c) = filter("certification") {
                    add("certification", c);
                    add("certification_country", "US".into());
                }
                for (key, param) in [
                    ("minVotes", "vote_count.gte"),
                    ("minVoteAverage", "vote_average.gte"),
                    ("includeGenreIds", "with_genres"),
                    ("excludeGenreIds", "without_genres"),
                    ("includeCompanyIds", "with_companies"),
                    ("excludeCompanyIds", "without_companies"),
                ] {
                    if let Some(v) = filter(key) {
                        add(param, v);
                    }
                }
                if let Some(code) = self.v["filterCriteria"]["languageCode"].as_i64() {
                    // An enum value out of range prints as its number.
                    let name = usize::try_from(code)
                        .ok()
                        .and_then(|i| LANGUAGES.get(i))
                        .map_or_else(|| code.to_string(), |l| l.to_string());
                    add("with_original_language", name);
                }
                (
                    "3/discover/movie".to_string(),
                    true,
                    AUTH_TOKEN.to_string(),
                    Pages::Fixed(POPULAR_PAGES),
                )
            }
            Kind::User => {
                let list_type = self.user_list_type();
                let list = match list_type {
                    1 => "/movie/watchlist",
                    2 => "/movie/recommendations",
                    3 => "/movie/rated",
                    4 => "/movie/favorites",
                    _ => "",
                };
                // Newest added first, but for the recommendations.
                if matches!(list_type, 1 | 3 | 4) {
                    add("sort_by", "created_at.desc".to_string());
                }
                (
                    format!("4/account/{}{list}", id("accountId")),
                    true,
                    id("accessToken"),
                    Pages::Counted,
                )
            }
        };
        Plan {
            url: format!("{API}/{path}"),
            query,
            accept_json,
            bearer,
            pages,
        }
    }

    /// The parser of the list's kind, then `IsValidItem`.
    fn parse(&self, body: &[u8]) -> Result<Vec<ListMovie>, String> {
        let json: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
        let dated = |m: &&Value| m["release_date"].as_str().is_some_and(|d| !d.trim().is_empty());
        let movie = |m: &Value| ListMovie {
            tmdb_id: m["id"].as_i64().unwrap_or(0),
            title: m["title"].as_str().unwrap_or("").to_string(),
            imdb_id: None,
        };
        let entries = |key: &str| json[key].as_array().cloned().unwrap_or_default();
        let mut movies: Vec<ListMovie> = match self.kind {
            // `TMDbParser`: every result.
            Kind::Popular | Kind::User => entries("results").iter().map(movie).collect(),
            // "Movies with no Year Fix".
            Kind::Company | Kind::Keyword => entries("results").iter().filter(dated).map(movie).collect(),
            Kind::List => entries("results")
                .iter()
                .filter(|m| m["media_type"] == "movie")
                .filter(dated)
                .map(movie)
                .collect(),
            // `TMDbPersonParser`: the TMDB id alone.
            Kind::Person => {
                let by_id = |m: &Value| ListMovie {
                    tmdb_id: m["id"].as_i64().unwrap_or(0),
                    ..ListMovie::default()
                };
                let mut found: Vec<ListMovie> = Vec::new();
                if self.flag("personCast") {
                    found.extend(entries("cast").iter().filter(dated).map(by_id));
                }
                let departments: Vec<&str> = [
                    ("personCastDirector", "Directing"),
                    ("personCastProducer", "Production"),
                    ("personCastSound", "Sound"),
                    ("personCastWriting", "Writing"),
                ]
                .into_iter()
                .filter(|(key, _)| self.flag(key))
                .map(|(_, d)| d)
                .collect();
                found.extend(
                    entries("crew")
                        .iter()
                        .filter(dated)
                        .filter(|m| m["department"].as_str().is_some_and(|d| departments.contains(&d)))
                        .map(by_id),
                );
                found
            }
        };
        movies.retain(|m| !(m.title.trim().is_empty() && m.tmdb_id == 0));
        Ok(movies)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Pages {
    /// One request, no page (Person).
    One,
    /// Pages 1 to n (Popular).
    Fixed(i64),
    /// A first request for `total_pages`, then each page.
    Counted,
}

struct Plan {
    url: String,
    query: Vec<(String, String)>,
    accept_json: bool,
    bearer: String,
    pages: Pages,
}

impl Plan {
    /// The address with the query, and `page` last when there is one.
    fn address(&self, page: Option<i64>) -> String {
        let mut pairs: Vec<String> = self
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", escape_data_string(k), escape_data_string(v)))
            .collect();
        if let Some(page) = page {
            pairs.push(format!("page={page}"));
        }
        if pairs.is_empty() {
            self.url.clone()
        } else {
            format!("{}?{}", self.url, pairs.join("&"))
        }
    }
}

fn failure(message: String) -> Failure {
    Failure {
        message,
        minimum_back_off: chrono::Duration::zero(),
        connection: false,
    }
}

/// An answer: its status, whether it says it is `text/json`, its body.
struct Answer {
    status: reqwest::StatusCode,
    text_json: bool,
    body: Vec<u8>,
}

/// `HttpClient.Execute`: an error status is an `HttpException`, 429 a
/// `TooManyRequestsException` (an hour unless the answer says).
async fn send(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    method: reqwest::Method,
    url: &str,
    bearer: &str,
    accept_json: bool,
) -> Result<Answer, Failure> {
    let mut request = client
        .request(method.clone(), upstreams.url(url))
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {bearer}"));
    if accept_json {
        request = request.header(reqwest::header::ACCEPT, "application/json");
    }
    if method == reqwest::Method::POST {
        request = request.header(reqwest::header::CONTENT_LENGTH, 0);
    }
    let response = request.send().await.map_err(|e| Failure {
        connection: e.is_connect(),
        ..failure(crate::downloadclients::transport_message(&e))
    })?;
    let status = response.status();
    if !status.is_success() {
        let minimum_back_off = if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<i64>().ok())
                .map_or(chrono::Duration::hours(1), chrono::Duration::seconds)
        } else {
            chrono::Duration::zero()
        };
        return Err(Failure {
            minimum_back_off,
            ..failure(crate::downloadclients::http_error_message(
                status,
                method.as_str(),
                url,
            ))
        });
    }
    let text_json = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/json"));
    let body = crate::http::read_body(response, crate::http::MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| failure(e.to_string()))?;
    Ok(Answer {
        status,
        text_json,
        body,
    })
}

/// `HttpImportListBase.FetchPage`: the page asked, through `PreProcess`
/// and the list's parser.
async fn fetch_page(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    settings: &Settings,
    plan: &Plan,
    page: Option<i64>,
) -> Result<Vec<ListMovie>, Failure> {
    let url = plan.address(page);
    tracing::debug!("Downloading List {url}");
    let answer = send(
        client,
        upstreams,
        reqwest::Method::GET,
        &url,
        &plan.bearer,
        plan.accept_json,
    )
    .await?;
    if answer.status != reqwest::StatusCode::OK {
        let name = answer.status.canonical_reason().unwrap_or("").replace(' ', "");
        return Err(failure(format!(
            "TMDb API call resulted in an unexpected StatusCode [{name}]"
        )));
    }
    if answer.text_json && plan.accept_json {
        return Err(failure(
            "TMDb responded with html content. Site is likely blocked or unavailable.".into(),
        ));
    }
    settings.parse(&answer.body).map_err(failure)
}

/// The generator's first request: how many pages the list has.
async fn total_pages(client: &reqwest::Client, upstreams: &Upstreams, plan: &Plan) -> Result<i64, Failure> {
    let answer = send(
        client,
        upstreams,
        reqwest::Method::GET,
        &plan.address(None),
        &plan.bearer,
        plan.accept_json,
    )
    .await?;
    let json: Value = serde_json::from_slice(&answer.body).map_err(|e| failure(e.to_string()))?;
    Ok(json["total_pages"].as_i64().unwrap_or(0))
}

fn log_start(settings: &Settings) {
    let id = |key: &str| settings.text(key).unwrap_or_default();
    match settings.kind {
        Kind::Company => tracing::info!("Importing TMDb movies from company: {}", id("companyId")),
        Kind::Keyword => tracing::info!("Importing TMDb movies from keyword Id: {}", id("keywordId")),
        Kind::List => tracing::info!("TMDb List {}: Importing movies", id("listId")),
        Kind::Person => tracing::info!("Importing TMDb movies from person: {}", id("personId")),
        Kind::Popular | Kind::User => {}
    }
}

/// The pages the list's requests name: `None` for its one page-less request.
async fn pages(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    settings: &Settings,
    plan: &Plan,
) -> Result<Vec<Option<i64>>, Failure> {
    log_start(settings);
    Ok(match plan.pages {
        Pages::One => vec![None],
        Pages::Fixed(n) => (1..=n).map(Some).collect(),
        Pages::Counted => (1..=total_pages(client, upstreams, plan).await?)
            .map(Some)
            .collect(),
    })
}

/// `HttpImportListBase.FetchMovies`: every page, as long as the list has
/// fewer than a thousand movies, two seconds apart.
pub async fn fetch_items(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    settings: &Settings,
    now: DateTime<Utc>,
) -> Result<Vec<ListMovie>, Failure> {
    let plan = settings.plan(now);
    let mut movies = Vec::new();
    let mut last: Option<Instant> = None;
    for page in pages(client, upstreams, settings, &plan).await? {
        if let Some(at) = last {
            tokio::time::sleep(RATE_LIMIT.saturating_sub(at.elapsed())).await;
        }
        last = Some(Instant::now());
        movies.extend(fetch_page(client, upstreams, settings, &plan, page).await?);
        if movies.len() >= MAX_RESULTS {
            break;
        }
    }
    Ok(movies)
}

/// `HttpImportListBase.TestConnection`: the first page's movies, or `None`
/// when the list has no page at all. (The original's generator, a lazy
/// sequence it enumerates twice, asks for the page count twice.)
pub async fn test(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    settings: &Settings,
    now: DateTime<Utc>,
) -> Result<Option<usize>, Failure> {
    let plan = settings.plan(now);
    let Some(first) = pages(client, upstreams, settings, &plan)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    Ok(Some(
        fetch_page(client, upstreams, settings, &plan, first).await?.len(),
    ))
}

/// `TMDbUserImport.RequestAction`: the sign-in's two steps at TMDb; any
/// other action is `{}`.
pub async fn action(
    client: &reqwest::Client,
    upstreams: &Upstreams,
    name: &str,
    query: &[(String, String)],
) -> Result<Value, String> {
    let param = |key: &str| {
        query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| format!("The given key '{key}' was not present in the dictionary."))
    };
    let post = |route: &'static str, key: &'static str, value: String| async move {
        let url = format!("{API}/4/auth/{route}?{key}={}", escape_data_string(&value));
        let answer = send(client, upstreams, reqwest::Method::POST, &url, AUTH_TOKEN, false)
            .await
            .map_err(|f| f.message)?;
        serde_json::from_slice::<Value>(&answer.body).map_err(|e| e.to_string())
    };
    // The path arrives in lower case.
    match name.to_ascii_lowercase().as_str() {
        "startoauth" => {
            let answer = post("request_token", "redirect_to", param("callbackUrl")?).await?;
            let token = answer["request_token"].as_str().unwrap_or("").to_string();
            Ok(json!({
                "oauthUrl": format!("{OAUTH_URL}?request_token={}", escape_data_string(&token)),
                "requestToken": token,
            }))
        }
        "getoauthtoken" => {
            let answer = post("access_token", "request_token", param("requestToken")?).await?;
            Ok(json!({
                "accountId": answer["account_id"],
                "accessToken": answer["access_token"],
            }))
        }
        _ => Ok(json!({})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn settings(implementation: &str, v: Value) -> Settings {
        Settings::new(implementation, &v).unwrap()
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
    }

    fn properties(s: &Settings) -> Vec<String> {
        s.validate().into_iter().map(|f| f.property_name).collect()
    }

    #[test]
    fn the_requests_are_the_generators() {
        let address = |implementation: &str, v: Value, page: Option<i64>| {
            settings(implementation, v).plan(now()).address(page)
        };
        assert_eq!(
            address("TMDbCompanyImport", json!({"companyId": "420"}), Some(2)),
            "https://api.themoviedb.org/3/discover/movie?with_companies=420&page=2"
        );
        assert_eq!(
            address("TMDbKeywordImport", json!({"keywordId": "9715"}), None),
            "https://api.themoviedb.org/3/discover/movie?with_keywords=9715"
        );
        assert_eq!(
            address("TMDbListImport", json!({"listId": "8500"}), Some(1)),
            "https://api.themoviedb.org/4/list/8500?page=1"
        );
        assert_eq!(
            address("TMDbPersonImport", json!({"personId": "525"}), None),
            "https://api.themoviedb.org/3/person/525/movie_credits"
        );
        assert_eq!(
            address(
                "TMDbUserImport",
                json!({"accountId": "abc", "listType": 3}),
                Some(1)
            ),
            "https://api.themoviedb.org/4/account/abc/movie/rated?sort_by=created_at.desc&page=1"
        );
        for (list_type, path) in [(1, "watchlist"), (4, "favorites")] {
            assert_eq!(
                address(
                    "TMDbUserImport",
                    json!({"accountId": "abc", "listType": list_type}),
                    Some(2)
                ),
                format!(
                    "https://api.themoviedb.org/4/account/abc/movie/{path}?sort_by=created_at.desc&page=2"
                )
            );
        }
        assert_eq!(
            address("TMDbUserImport", json!({"accountId": "abc", "listType": 2}), None),
            "https://api.themoviedb.org/4/account/abc/movie/recommendations"
        );
        let popular = json!({
            "tMDbListType": 1,
            "filterCriteria": {
                "minVoteAverage": "5", "minVotes": "1", "certification": "PG-13",
                "includeGenreIds": "28|12", "excludeGenreIds": "", "includeCompanyIds": "",
                "excludeCompanyIds": "7", "languageCode": 2
            }
        });
        assert_eq!(
            address("TMDbPopularImport", popular, Some(3)),
            "https://api.themoviedb.org/3/discover/movie?primary_release_date.gte=2026-08-30\
             &primary_release_date.lte=2026-11-30&certification=PG-13&certification_country=US\
             &vote_count.gte=1&vote_average.gte=5&with_genres=28%7C12&without_companies=7\
             &with_original_language=en&page=3"
        );
        // The database's spelling of the list type, and Upcoming.
        assert_eq!(
            address("TMDbPopularImport", json!({"tmDbListType": 4}), Some(1)),
            "https://api.themoviedb.org/3/discover/movie?primary_release_date.gte=2026-11-30\
             &primary_release_date.lte=2027-02-28&page=1"
        );
        // The user's lists go with the user's token, the others with Radarr's.
        let user = settings("TMDbUserImport", json!({"accountId": "a", "accessToken": "t"})).plan(now());
        assert_eq!((user.bearer.as_str(), user.pages), ("t", Pages::Counted));
        let popular = settings("TMDbPopularImport", json!({})).plan(now());
        assert_eq!(
            (popular.bearer.as_str(), popular.pages),
            (AUTH_TOKEN, Pages::Fixed(3))
        );
    }

    #[test]
    fn the_validators_are_the_originals() {
        assert!(properties(&settings("TMDbCompanyImport", json!({"companyId": "420"}))).is_empty());
        assert_eq!(
            properties(&settings("TMDbCompanyImport", json!({"companyId": "042"}))),
            ["CompanyId"]
        );
        assert_eq!(
            settings("TMDbKeywordImport", json!({"keywordId": ""})).validate()[0].error_message,
            "'Keyword Id' is not in the correct format."
        );
        // `Matches` then `NotEmpty`; a list id not set fails the second only.
        assert_eq!(
            properties(&settings("TMDbListImport", json!({"listId": ""}))),
            ["ListId", "ListId"]
        );
        assert_eq!(properties(&settings("TMDbListImport", json!({}))), ["ListId"]);
        assert_eq!(
            properties(&settings("TMDbPersonImport", json!({"personId": "525"}))),
            [
                "PersonCast",
                "PersonCastDirector",
                "PersonCastProducer",
                "PersonCastSound",
                "PersonCastWriting"
            ]
        );
        assert!(properties(&settings(
            "TMDbPersonImport",
            json!({"personId": "525", "personCastSound": true})
        ))
        .is_empty());
        let popular =
            |filter: Value| properties(&settings("TMDbPopularImport", json!({"filterCriteria": filter})));
        assert!(popular(json!({"minVoteAverage": "7.5", "minVotes": "10", "certification": "pg-13", "includeGenreIds": "28,12|16"})).is_empty());
        assert_eq!(
            popular(
                json!({"minVoteAverage": "07", "minVotes": "0", "certification": "X", "excludeCompanyIds": "1,"})
            ),
            [
                "FilterCriteria.MinVoteAverage",
                "FilterCriteria.MinVotes",
                "FilterCriteria.Certification",
                "FilterCriteria.ExcludeCompanyIds"
            ]
        );
        assert_eq!(
            properties(&settings("TMDbUserImport", json!({"listType": 0}))),
            ["ListType", "AccessToken", "AccountId"]
        );
    }

    #[test]
    fn each_parser_keeps_what_the_original_keeps() {
        let results = br#"{"total_pages": 1, "results": [
            {"id": 1, "title": "Dated", "release_date": "2020-01-01", "media_type": "movie"},
            {"id": 2, "title": "Undated", "release_date": "", "media_type": "movie"},
            {"id": 3, "title": "A show", "release_date": "2020-01-01", "media_type": "tv"}
        ]}"#;
        let ids = |implementation: &str, v: Value, body: &[u8]| -> Vec<i64> {
            settings(implementation, v)
                .parse(body)
                .unwrap()
                .iter()
                .map(|m| m.tmdb_id)
                .collect()
        };
        assert_eq!(ids("TMDbPopularImport", json!({}), results), [1, 2, 3]);
        assert_eq!(ids("TMDbCompanyImport", json!({}), results), [1, 3]);
        assert_eq!(ids("TMDbListImport", json!({}), results), [1]);
        let credits = br#"{"cast": [
            {"id": 10, "release_date": "2001-01-01"}, {"id": 11, "release_date": null}
        ], "crew": [
            {"id": 20, "release_date": "2002-01-01", "department": "Directing"},
            {"id": 21, "release_date": "2002-01-01", "department": "Sound"}
        ]}"#;
        assert_eq!(
            ids("TMDbPersonImport", json!({"personCast": true}), credits),
            [10]
        );
        assert_eq!(
            ids("TMDbPersonImport", json!({"personCastDirector": true}), credits),
            [20]
        );
        assert!(ids("TMDbPopularImport", json!({}), b"null").is_empty());
        assert!(settings("TMDbPopularImport", json!({})).parse(b"<html>").is_err());
    }
}
