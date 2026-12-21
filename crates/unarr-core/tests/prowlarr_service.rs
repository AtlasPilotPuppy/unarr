//! Prowlarr's indexer layer against a local stand-in for an indexer: the
//! status a failure leaves (the capabilities' included) and the search
//! that skips an indexer in its back-off; the limits; what a hostile
//! answer cannot do (a body too large, a `Retry-After` or an age past what
//! a date holds); no key in the texts served to a client.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::{Query as AxumQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use chrono::{Duration, Utc};
use serde_json::json;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::search::Criteria;
use unarr_core::prowlarr::service::{
    Answer, AnswerError, DownloadError, FetchError, NabIndexer, Query, Service,
};
use unarr_core::store;
use unarr_core::{Db, Personality};

const KEY: &str = "s3cr3tk3y";

const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <limits max="100" default="100"/>
  <searching><search available="yes" supportedParams="q"/></searching>
  <categories><category id="5000" name="TV"/></categories>
</caps>"#;

const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>The.Pitt.S01E01.1080p.WEB-DL</title>
      <guid>pitt-1</guid>
      <link>http://127.0.0.1:1/get/pitt-1.nzb</link>
      <pubDate>Tue, 01 Dec 2026 00:00:00 +0000</pubDate>
      <enclosure url="http://127.0.0.1:1/get/pitt-1.nzb" length="1000" type="application/x-nzb"/>
      <newznab:attr name="category" value="5000"/>
      <newznab:attr name="size" value="1000"/>
    </item>
  </channel>
</rss>"#;

/// How the stand-in answers, changed by the tests as they go.
#[derive(Default)]
struct Site {
    caps_fail: AtomicBool,
    feed_fail: AtomicBool,
    feed_limited: AtomicBool,
    feeds: AtomicUsize,
}

async fn api(
    State(site): State<Arc<Site>>,
    AxumQuery(q): AxumQuery<std::collections::HashMap<String, String>>,
) -> Response {
    let xml = |body: &'static str| ([(header::CONTENT_TYPE, "application/rss+xml")], body).into_response();
    if q.get("t").map(String::as_str) == Some("caps") {
        if site.caps_fail.load(Ordering::SeqCst) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        return xml(CAPS);
    }
    site.feeds.fetch_add(1, Ordering::SeqCst);
    if site.feed_limited.load(Ordering::SeqCst) {
        let mut headers = HeaderMap::new();
        headers.insert(header::RETRY_AFTER, "999999999999999".parse().unwrap());
        return (StatusCode::TOO_MANY_REQUESTS, headers).into_response();
    }
    if site.feed_fail.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    xml(FEED)
}

async fn huge() -> Response {
    // Past the 64 MiB a download reads.
    vec![b'd'; 65 * 1024 * 1024].into_response()
}

async fn again(AxumQuery(q): AxumQuery<std::collections::HashMap<String, String>>) -> Response {
    let n: u32 = q.get("n").and_then(|n| n.parse().ok()).unwrap_or(0);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::LOCATION,
        format!("/again?apikey={KEY}&n={}", n + 1).parse().unwrap(),
    );
    (StatusCode::FOUND, headers).into_response()
}

async fn serve(site: Arc<Site>) -> String {
    let app = Router::new()
        .route("/api", get(api))
        .route("/huge.torrent", get(huge))
        .route("/again", get(again))
        .with_state(site);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{address}")
}

fn provider(id: i64, implementation: &str, base: &str, base_settings: serde_json::Value) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: format!("Stand-in {id}"),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings: json!({
            "baseUrl": base,
            "apiPath": "/api",
            "apiKey": KEY,
            "baseSettings": base_settings,
        }),
        tags: Vec::new(),
        attributes: json!({"enable": true, "priority": 25, "redirect": false, "appProfileId": 1, "downloadClientId": 0}),
    }
}

async fn setup() -> (Arc<Service>, Db, Arc<Site>, String) {
    let site = Arc::new(Site::default());
    let base = serve(site.clone()).await;
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let http = unarr_core::http::Clients::new(Personality::Prowlarr);
    let service = Service::shared(db.clone(), http.client, http.no_redirect);
    service.set_rate_limit(std::time::Duration::ZERO);
    (service, db, site, base)
}

async fn status(db: &Db, id: i64) -> store::provider_status::ProviderStatus {
    db.call(move |c| store::provider_status::provider_status(c, ProviderKind::Indexer, id))
        .await
        .unwrap()
}

fn criteria() -> Criteria {
    Criteria {
        search_type: "search".into(),
        search_term: Some("The Pitt".into()),
        ..Criteria::default()
    }
}

#[tokio::test]
async fn a_failed_fetch_counts_against_the_indexer_its_capabilities_too() {
    let (service, db, site, base) = setup().await;
    let indexer = NabIndexer::from_provider(&provider(1, "Newznab", &base, json!({}))).unwrap();
    let now = Utc::now();

    // The capabilities cannot be fetched: a failure, as the original's
    // `FetchReleases` records it.
    site.caps_fail.store(true, Ordering::SeqCst);
    assert!(service.fetch(&indexer, &criteria(), now).await.is_err());
    let s = status(&db, 1).await;
    assert_eq!(s.escalation_level, 1);
    assert!(s.disabled_till.is_some_and(|t| t > now));

    // They come back: the next fetch is a success, which resets it.
    site.caps_fail.store(false, Ordering::SeqCst);
    let fetched = service.fetch(&indexer, &criteria(), now).await.unwrap();
    assert_eq!(fetched.releases.len(), 1);
    let s = status(&db, 1).await;
    assert_eq!(s.escalation_level, 0);
    assert_eq!(s.disabled_till, None);

    // The feed fails: a failure again.
    site.feed_fail.store(true, Ordering::SeqCst);
    let fetched = service.fetch(&indexer, &criteria(), now).await.unwrap();
    assert!(fetched.releases.is_empty());
    assert_eq!(status(&db, 1).await.escalation_level, 1);
}

#[tokio::test]
async fn a_search_leaves_out_an_indexer_in_its_back_off() {
    let (service, db, site, base) = setup().await;
    let p = provider(1, "Newznab", &base, json!({}));
    db.call(move |c| store::providers::insert_provider(c, &p))
        .await
        .unwrap();
    let now = Utc::now();
    let found = service.search(&criteria(), now).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(site.feeds.load(Ordering::SeqCst), 1);

    service.record_failure(1, Duration::zero(), now).await;
    let found = service.search(&criteria(), now).await.unwrap();
    assert!(found.is_empty());
    assert_eq!(site.feeds.load(Ordering::SeqCst), 1, "not asked while blocked");

    // Its back-off over, it is searched again.
    let later = now + Duration::days(2);
    assert_eq!(service.search(&criteria(), later).await.unwrap().len(), 1);
    assert_eq!(site.feeds.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn ages_past_what_a_date_holds_do_not_panic() {
    let (service, db, _site, base) = setup().await;
    let p = provider(1, "Newznab", &base, json!({}));
    db.call(move |c| store::providers::insert_provider(c, &p))
        .await
        .unwrap();
    let now = Utc::now();
    let mut c = criteria();
    c.max_age = Some(i32::MAX);
    assert_eq!(
        service.search(&c, now).await.unwrap().len(),
        1,
        "every release is recent enough"
    );
    c.max_age = None;
    c.min_age = Some(i32::MAX);
    assert!(
        service.search(&c, now).await.unwrap().is_empty(),
        "none is old enough"
    );
}

#[tokio::test]
async fn a_retry_after_past_any_date_is_a_long_back_off_not_a_panic() {
    let (service, db, site, base) = setup().await;
    let indexer = NabIndexer::from_provider(&provider(1, "Newznab", &base, json!({}))).unwrap();
    site.feed_limited.store(true, Ordering::SeqCst);
    let now = Utc::now();
    let fetched = service.fetch(&indexer, &criteria(), now).await.unwrap();
    assert!(fetched.releases.is_empty());
    let s = status(&db, 1).await;
    assert!(s.disabled_till.is_some_and(|t| t > now + Duration::hours(1)));
}

#[tokio::test]
async fn limits_of_zero_or_none_never_block() {
    let (service, _db, _site, base) = setup().await;
    let now = Utc::now();
    let none = NabIndexer::from_provider(&provider(1, "Newznab", &base, json!({}))).unwrap();
    let zero = NabIndexer::from_provider(&provider(
        2,
        "Newznab",
        &base,
        json!({"queryLimit": 0, "grabLimit": 0}),
    ))
    .unwrap();
    let one = NabIndexer::from_provider(&provider(
        3,
        "Newznab",
        &base,
        json!({"queryLimit": 1, "grabLimit": 1}),
    ))
    .unwrap();
    let query = Query {
        answer: None,
        results: 0,
    };
    for indexer in [&none, &zero, &one] {
        service
            .record_query(
                indexer.id,
                &criteria(),
                "search",
                &query,
                false,
                now - Duration::hours(2),
            )
            .await;
    }
    for indexer in [&none, &zero] {
        assert!(!service.at_query_limit(indexer, now).await, "{}", indexer.id);
        assert!(!service.at_grab_limit(indexer, now).await, "{}", indexer.id);
        assert_eq!(service.retry_after(indexer, now, false).await, 0);
        assert_eq!(service.retry_after(indexer, now, true).await, 0);
    }
    // A limit of one, one query two hours ago: blocked for the 22 hours
    // left of the day.
    assert!(service.at_query_limit(&one, now).await);
    assert!(!service.at_grab_limit(&one, now).await);
    assert_eq!(service.retry_after(&one, now, false).await, 22 * 3600);
}

#[tokio::test]
async fn a_download_too_large_is_refused() {
    let (service, _db, _site, base) = setup().await;
    let indexer = NabIndexer::from_provider(&provider(1, "Torznab", &base, json!({}))).unwrap();
    let err = service
        .download_file(&indexer, &format!("{base}/huge.torrent"))
        .await
        .unwrap_err();
    match err {
        DownloadError::Failed(m) => assert!(m.contains("larger than 64 MiB"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn no_indexer_key_in_the_texts_a_client_is_served() {
    let (service, _db, _site, base) = setup().await;
    let indexer = NabIndexer::from_provider(&provider(1, "Torznab", &base, json!({}))).unwrap();
    let err = service
        .download_file(&indexer, &format!("{base}/again?apikey={KEY}"))
        .await
        .unwrap_err();
    match err {
        DownloadError::Failed(m) => {
            assert!(m.starts_with("Too many download redirections"), "{m}");
            assert!(!m.contains(KEY), "{m}");
        }
        other => panic!("{other:?}"),
    }
    for kind in [AnswerError::TooManyRequests, AnswerError::Server] {
        let answer = Answer {
            url: format!("{base}/api?t=search&apikey={KEY}"),
            status: 503,
            elapsed_ms: 0,
            content_type: None,
            retry_after: None,
            body: String::new(),
        };
        let m = FetchError::Answered(Box::new(answer), kind).message();
        assert!(m.starts_with("HTTP request failed"), "{m}");
        assert!(!m.contains(KEY), "{m}");
    }
}

/// What the lines traced go to, read back by the test.
#[derive(Clone, Default)]
struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// At trace, each request to an indexer and its answer are logged as the
/// original's `HttpClient` logs them (`Req:`, `Res:` with the status and
/// the time), the key cleansed from the URL: a search that hangs shows its
/// last step.
#[tokio::test]
async fn requests_to_indexers_are_traced_without_their_keys() {
    let (service, _db, _site, base) = setup().await;
    let indexer = NabIndexer::from_provider(&provider(1, "Newznab", &base, json!({}))).unwrap();
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    {
        let _guard = tracing::subscriber::set_default(subscriber);
        // A callsite whose interest another test cached meanwhile is asked again.
        tracing::callsite::rebuild_interest_cache();
        service.fetch(&indexer, &criteria(), Utc::now()).await.unwrap();
    }
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(
        text.contains(&format!(
            "HttpClient: Req: [GET] {base}/api?t=caps&apikey=(removed)"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "HttpClient: Res: HTTP/1.1 [GET] {base}/api?t=caps&apikey=(removed): 200.OK ("
        )),
        "{text}"
    );
    assert!(text.contains(" ms)"), "{text}");
    assert!(!text.contains(KEY), "{text}");
}
