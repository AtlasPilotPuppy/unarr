//! A Cardigann indexer whose page keeps the parser busy far past the
//! indexer's timeout (issue #12: Il Corsaro Blu spun a core for good and
//! its test never answered): its test and its search end within the
//! timeout with the original's timeout error. And the page that did it, a
//! select of thousands of options, is parsed in time. The definitions and
//! the pages are hand-made (`tests/fixtures/prowlarr/cardigann-timeout`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::Utc;
use serde_json::json;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::prowlarr::search::Criteria;
use unarr_core::prowlarr::service::{NabIndexer, Service};
use unarr_core::{Db, Personality};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/prowlarr/cardigann-timeout"
);

/// Rows enough for the definition's selector to take minutes.
const ROWS: usize = 8000;

fn file(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURE}/{name}")).unwrap()
}

fn torrents() -> String {
    let mut page =
        String::from("<!DOCTYPE html><html><body><a href=\"logout.php\">Logout</a><table class=\"lista\">");
    for i in 0..ROWS {
        page.push_str(&format!(
            "<tr><td>Release {i}</td><td><a href=\"download.php?id={i}\">dl</a></td></tr>"
        ));
    }
    page.push_str("</table></body></html>");
    page
}

/// A search page whose form has a category select of thousands of
/// options, then the rows.
fn select_torrents() -> String {
    let mut page = String::from(
        "<!DOCTYPE html><html><body><a href=\"logout.php\">Logout</a>\
         <form name=\"torrent_search\" action=\"index.php\" method=\"get\"><select name=\"category\">",
    );
    for i in 0..ROWS {
        page.push_str(&format!("<option value=\"{i}\">Category {i}</option>"));
    }
    page.push_str("</select></form><table class=\"lista\">");
    for i in 0..3 {
        page.push_str(&format!(
            "<tr><td>Release {i}</td><td><a href=\"download.php?id={i}\">dl</a></td></tr>"
        ));
    }
    page.push_str("</table></body></html>");
    page
}

/// The site: its login page until the form is posted, then the session's
/// pages.
async fn site(request: Request) -> Response {
    let html = |s: String| ([(header::CONTENT_TYPE, "text/html; charset=UTF-8")], s).into_response();
    let logged_in = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.contains("session=fixture"));
    let query = request.uri().query().unwrap_or("").to_string();
    let select = request.uri().path().starts_with("/select.test/");
    if request.method() == Method::POST {
        return (
            StatusCode::FOUND,
            [
                (header::LOCATION, "/index.php"),
                (header::SET_COOKIE, "session=fixture; path=/"),
            ],
        )
            .into_response();
    }
    match (logged_in, query.contains("page=torrents")) {
        (true, true) if select => html(select_torrents()),
        (true, true) => html(torrents()),
        (true, false) => html(file("index.html")),
        (false, _) => html(file("login.html")),
    }
}

async fn setup() -> (Arc<Service>, NabIndexer) {
    setup_with("unarr-timeout").await
}

async fn setup_with(definition: &str) -> (Arc<Service>, NabIndexer) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, Router::new().fallback(site)).await.unwrap() });
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let http = unarr_core::http::Clients::new(Personality::Prowlarr);
    let service = Service::shared(db, http.client, http.no_redirect);
    service.set_rate_limit(Duration::ZERO);
    service.set_upstream(Some(base));
    service.set_definitions(Arc::new(Definitions::from_dir(FIXTURE)));
    let provider = Provider {
        kind: ProviderKind::Indexer,
        id: 1,
        name: "Unarr Timeout".into(),
        implementation: "Cardigann".into(),
        config_contract: "CardigannSettings".into(),
        settings: json!({
            "definitionFile": definition,
            "extraFieldData": {"username": "fixture", "password": "fixture"},
            "baseSettings": {"queryTimeout": 2},
        }),
        tags: Vec::new(),
        attributes: json!({"enable": true, "priority": 25}),
    };
    (service, NabIndexer::from_provider(&provider).unwrap())
}

/// Within the timeout and a little more, or the test fails rather than
/// waits for minutes.
const LIMIT: Duration = Duration::from_secs(8);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_ends_within_the_indexers_timeout() {
    let (service, indexer) = setup().await;
    let started = Instant::now();
    let failures = tokio::time::timeout(LIMIT, service.test(&indexer, chrono::Utc::now()))
        .await
        .expect("the test ends within the indexer's timeout");
    assert_eq!(
        failures,
        vec!["Unable to connect to indexer, possibly due to a timeout. Try again or check your network settings. \
              The request was canceled due to the configured HttpClient.Timeout of 2 seconds elapsing."
            .to_string()],
    );
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_ends_within_the_indexers_timeout() {
    let (service, indexer) = setup().await;
    let criteria = Criteria {
        search_type: "search".into(),
        search_term: Some("Release".into()),
        ..Criteria::default()
    };
    let fetched = tokio::time::timeout(LIMIT, service.fetch(&indexer, &criteria, Utc::now()))
        .await
        .expect("the search ends within the indexer's timeout")
        .unwrap();
    assert!(fetched.releases.is_empty());
}

/// The page of issue #12's spin: a select of thousands of options. Parsed
/// in time, its rows are found.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_with_a_select_of_thousands_of_options_is_searched_in_time() {
    let (service, indexer) = setup_with("unarr-select").await;
    let failures = tokio::time::timeout(LIMIT, service.test(&indexer, chrono::Utc::now()))
        .await
        .expect("the test ends within the indexer's timeout");
    assert_eq!(failures, Vec::<String>::new());
    let criteria = Criteria {
        search_type: "search".into(),
        search_term: Some("Release".into()),
        ..Criteria::default()
    };
    let fetched = tokio::time::timeout(LIMIT, service.fetch(&indexer, &criteria, Utc::now()))
        .await
        .expect("the search ends within the indexer's timeout")
        .unwrap();
    assert_eq!(fetched.releases.len(), 3, "{:?}", fetched.queries);
}
