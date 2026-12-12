//! An indexer that does not answer holds up no interactive search: its
//! requests wait the short timeout, are asked once more, and it is left
//! out failed while the others' releases come back. An automatic search
//! still waits the long timeout, and so does an interactive one whose
//! indexer goes through a FlareSolverr proxy or sets its own Query
//! Timeout, which wins. On 12 December 2026 TorrentDownload answered a `504` after
//! 60 s, then a `200` in 116 ms on the retry, and the other 21 indexers'
//! releases waited for it. The definitions are hand-made
//! (`tests/fixtures/prowlarr/interactive-timeout`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::Utc;
use serde_json::{json, Value};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::prowlarr::search::Criteria;
use unarr_core::prowlarr::service::Service;
use unarr_core::{store, Db, Personality};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/prowlarr/interactive-timeout"
);

/// The interactive timeout of the tests, in place of 15 s.
const SHORT: Duration = Duration::from_secs(1);
/// The service's rate limit: the delay before the retry.
const RETRY_DELAY: Duration = Duration::from_millis(300);
/// How late `stalled.test` answers: past twice `SHORT` and the delay,
/// well within the long timeout.
const LATE: Duration = Duration::from_secs(5);
/// Some slack for the machine.
const SLACK: Duration = Duration::from_millis(1500);

const QUICK: i64 = 1;
const STALLED: i64 = 2;

/// The sites: one row per page, `stalled.test` only after `LATE`.
async fn site(State(asked): State<Arc<AtomicUsize>>, request: Request) -> Response {
    let host = request
        .uri()
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    if host == "stalled.test" {
        asked.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(LATE).await;
    }
    let page = format!(
        "<!DOCTYPE html><html><body><table>\
         <tr class=\"release\"><td class=\"title\">Doc.2025.S02.1080p.WEB-DL-{host}</td>\
         <td><a href=\"/dl/1.torrent\">dl</a></td></tr></table></body></html>"
    );
    ([(header::CONTENT_TYPE, "text/html; charset=UTF-8")], page).into_response()
}

fn indexer(id: i64, definition: &str, tags: Vec<i64>, base: Value) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: format!("Unarr {definition}"),
        implementation: "Cardigann".into(),
        config_contract: "CardigannSettings".into(),
        settings: json!({
            "definitionFile": definition,
            "extraFieldData": {},
            "baseSettings": base,
        }),
        tags,
        attributes: json!({"enable": true, "priority": 25}),
    }
}

/// Prowlarr with the quick and the stalled indexer, the latter with
/// `tags` and `base` settings; `solver` adds a FlareSolverr proxy on tag 1.
async fn setup(tags: Vec<i64>, base: Value, solver: bool) -> (Arc<Service>, Db, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(site).with_state(asked.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let mut providers = vec![
        indexer(QUICK, "unarr-quick", Vec::new(), json!({})),
        indexer(STALLED, "unarr-stalled", tags, base),
    ];
    if solver {
        providers.push(Provider {
            kind: ProviderKind::IndexerProxy,
            id: 1,
            name: "Byparr".into(),
            implementation: "FlareSolverr".into(),
            config_contract: "FlareSolverrSettings".into(),
            // Never reached: no page here is Cloudflare's.
            settings: json!({"host": "http://127.0.0.1:9/", "requestTimeout": 60}),
            tags: vec![1],
            attributes: json!({}),
        });
    }
    db.call(move |c| {
        for p in &providers {
            store::providers::insert_provider(c, p)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let http = unarr_core::http::Clients::new(Personality::Prowlarr);
    let service = Arc::new(Service::new(db.clone(), http.client, http.no_redirect));
    service.set_rate_limit(RETRY_DELAY);
    service.set_interactive_timeout(SHORT);
    service.set_upstream(Some(address));
    service.set_definitions(Arc::new(Definitions::from_dir(FIXTURE)));
    (service, db, asked)
}

fn criteria(interactive: bool, app_interactive: bool) -> Criteria {
    Criteria {
        search_type: "search".into(),
        search_term: Some("Doc 2025 S02".into()),
        interactive,
        app_interactive,
        ..Criteria::default()
    }
}

/// The hosts of the releases found, sorted.
fn hosts(releases: &[unarr_core::prowlarr::release::Release]) -> Vec<String> {
    let mut hosts: Vec<String> = releases
        .iter()
        .filter_map(|r| r.title.as_deref()?.rsplit('-').next().map(str::to_string))
        .collect();
    hosts.sort();
    hosts
}

async fn failed(db: &Db, id: i64) -> bool {
    let status = db
        .call(move |c| store::provider_status::provider_status(c, ProviderKind::Indexer, id))
        .await
        .unwrap();
    status.most_recent_failure.is_some()
}

/// Sonarr's interactive search (its header) and Prowlarr's own: the
/// stalled indexer is asked twice, `SHORT` each, then left out failed; the
/// quick one's release comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interactive_search_does_not_wait_for_an_indexer_that_does_not_answer() {
    for (interactive, app_interactive) in [(false, true), (true, false)] {
        let (service, db, asked) = setup(Vec::new(), json!({}), false).await;
        let started = Instant::now();
        let releases = service
            .search(&criteria(interactive, app_interactive), Utc::now())
            .await
            .unwrap();
        let took = started.elapsed();
        assert!(
            took < SHORT * 2 + RETRY_DELAY + SLACK,
            "interactive {interactive}, app {app_interactive}: {took:?}"
        );
        assert!(took >= SHORT * 2 + RETRY_DELAY, "the retry waited: {took:?}");
        assert_eq!(hosts(&releases), ["quick.test"]);
        assert_eq!(
            asked.load(Ordering::SeqCst),
            2,
            "asked once more after the time-out"
        );
        assert!(failed(&db, STALLED).await, "the stalled indexer failed");
        assert!(!failed(&db, QUICK).await);
    }
}

/// An automatic search waits for it as before, and has both releases.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_automatic_search_keeps_the_long_timeout() {
    let (service, db, asked) = setup(Vec::new(), json!({}), false).await;
    let started = Instant::now();
    let releases = service.search(&criteria(false, false), Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&releases), ["quick.test", "stalled.test"]);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!failed(&db, STALLED).await);
}

/// An indexer a FlareSolverr proxy shares a tag with keeps the long wait
/// in an interactive search: solving a challenge takes longer than the
/// short timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_indexer_behind_flaresolverr_keeps_the_long_timeout() {
    let (service, db, asked) = setup(vec![1], json!({}), true).await;
    let started = Instant::now();
    let releases = service.search(&criteria(false, true), Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&releases), ["quick.test", "stalled.test"]);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!failed(&db, STALLED).await);
}

/// An indexer's own Query Timeout (10 s at least, its validator's
/// floor) wins over the short one: the stalled site's answer, later than
/// the short timeout, is waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_indexers_query_timeout_wins() {
    let (service, db, asked) = setup(Vec::new(), json!({"queryTimeout": 10}), false).await;
    let started = Instant::now();
    let releases = service.search(&criteria(false, true), Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&releases), ["quick.test", "stalled.test"]);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!failed(&db, STALLED).await);
}
