//! An indexer that does not answer holds up no interactive search: its
//! requests wait the short timeout, are asked once more, and it is left
//! out failed while the others' releases come back. So for a Cardigann
//! indexer, a generic Torznab one, and one a FlareSolverr proxy shares a
//! tag with (TorrentDownload was tagged for Byparr). An automatic search
//! still waits the long timeout, and so does an interactive one of an
//! indexer with its own Query Timeout, which wins. On 12 December 2026
//! TorrentDownload answered a `504` after 60 s, then a `200` in 116 ms on
//! the retry, and the other 21 indexers' releases waited for it. The
//! definitions are hand-made (`tests/fixtures/prowlarr/interactive-timeout`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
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
/// How late the stalled sites answer: past twice `SHORT` and the delay,
/// well within the long timeout.
const LATE: Duration = Duration::from_secs(5);
/// Some slack for the machine.
const SLACK: Duration = Duration::from_millis(1500);

const QUICK: i64 = 1;
const STALLED: i64 = 2;
const TORZNAB: i64 = 3;

/// The searches each site was asked, by host.
type Asked = Arc<Mutex<HashMap<String, usize>>>;

const CAPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps><server title="Unarr Torznab"/><limits max="100" default="100"/>
<searching><search available="yes" supportedParams="q"/><tv-search available="yes" supportedParams="q,season,ep"/></searching>
<categories><category id="5000" name="TV"/></categories></caps>"#;

const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item>
<title>Doc.2025.S02.1080p.WEB-DL-torznab.test</title><guid>https://torznab.test/1</guid>
<link>https://torznab.test/dl/1.torrent</link><pubDate>Mon, 07 Dec 2026 10:00:00 +0000</pubDate>
<size>1073741824</size><enclosure url="https://torznab.test/dl/1.torrent" length="1073741824" type="application/x-bittorrent"/>
<torznab:attr name="seeders" value="10"/><torznab:attr name="peers" value="11"/><torznab:attr name="category" value="5000"/>
</item></channel></rss>"#;

/// The sites: `quick.test` at once, `stalled.test` and `torznab.test`'s
/// searches only after `LATE` (`torznab.test`'s capabilities at once).
async fn site(State(asked): State<Asked>, request: Request) -> Response {
    let host = request
        .uri()
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or("")
        .to_string();
    let caps = request.uri().query().unwrap_or("").contains("t=caps");
    if host == "torznab.test" && caps {
        return ([(header::CONTENT_TYPE, "application/xml")], CAPS).into_response();
    }
    *asked.lock().unwrap().entry(host.clone()).or_default() += 1;
    if host != "quick.test" {
        tokio::time::sleep(LATE).await;
    }
    if host == "torznab.test" {
        return ([(header::CONTENT_TYPE, "application/rss+xml")], FEED).into_response();
    }
    let page = format!(
        "<!DOCTYPE html><html><body><table>\
         <tr class=\"release\"><td class=\"title\">Doc.2025.S02.1080p.WEB-DL-{host}</td>\
         <td><a href=\"/dl/1.torrent\">dl</a></td></tr></table></body></html>"
    );
    ([(header::CONTENT_TYPE, "text/html; charset=UTF-8")], page).into_response()
}

fn cardigann(id: i64, definition: &str, tags: Vec<i64>, base: Value) -> Provider {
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

/// Prowlarr with the quick and the stalled Cardigann indexers and the
/// stalled Torznab one; the stalled Cardigann one with `tags` and `base`
/// settings; `solver` adds a FlareSolverr proxy on tag 1.
async fn setup(tags: Vec<i64>, base: Value, solver: bool) -> (Arc<Service>, Db, Asked) {
    let asked = Asked::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(site).with_state(asked.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let mut providers = vec![
        cardigann(QUICK, "unarr-quick", Vec::new(), json!({})),
        cardigann(STALLED, "unarr-stalled", tags, base),
        Provider {
            kind: ProviderKind::Indexer,
            id: TORZNAB,
            name: "Unarr Torznab".into(),
            implementation: "Torznab".into(),
            config_contract: "TorznabSettings".into(),
            settings: json!({
                "baseUrl": "https://torznab.test/",
                "apiPath": "/api",
                "apiKey": "0123456789abcdef",
                "baseSettings": {},
            }),
            tags: Vec::new(),
            attributes: json!({"enable": true, "priority": 25}),
        },
    ];
    if solver {
        providers.push(Provider {
            kind: ProviderKind::IndexerProxy,
            id: 1,
            name: "Byparr".into(),
            implementation: "FlareSolverr".into(),
            config_contract: "FlareSolverrSettings".into(),
            // Never reached: the stalled site shows no challenge.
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

fn asked_of(asked: &Asked, host: &str) -> usize {
    asked.lock().unwrap().get(host).copied().unwrap_or(0)
}

async fn failed(db: &Db, id: i64) -> bool {
    let status = db
        .call(move |c| store::provider_status::provider_status(c, ProviderKind::Indexer, id))
        .await
        .unwrap();
    status.most_recent_failure.is_some()
}

/// An interactive search ends within twice `SHORT` and the retry's delay,
/// with the quick indexer's release; each stalled indexer was asked
/// twice and failed.
async fn ends_without_the_stalled(service: &Arc<Service>, db: &Db, asked: &Asked, criteria: &Criteria) {
    let started = Instant::now();
    let releases = service.search(criteria, Utc::now()).await.unwrap();
    let took = started.elapsed();
    assert!(took < SHORT * 2 + RETRY_DELAY + SLACK, "{criteria:?}: {took:?}");
    assert!(took >= SHORT * 2 + RETRY_DELAY, "the retry waited: {took:?}");
    assert_eq!(hosts(&releases), ["quick.test"]);
    for (host, id) in [("stalled.test", STALLED), ("torznab.test", TORZNAB)] {
        assert_eq!(
            asked_of(asked, host),
            2,
            "{host} asked once more after the time-out"
        );
        assert!(failed(db, id).await, "{host} failed");
    }
    assert!(!failed(db, QUICK).await);
}

/// Sonarr's interactive search (its header) and Prowlarr's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interactive_search_does_not_wait_for_an_indexer_that_does_not_answer() {
    for (interactive, app_interactive) in [(false, true), (true, false)] {
        let (service, db, asked) = setup(Vec::new(), json!({}), false).await;
        ends_without_the_stalled(&service, &db, &asked, &criteria(interactive, app_interactive)).await;
    }
}

/// An automatic search waits for them as before, and has every release.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_automatic_search_keeps_the_long_timeout() {
    let (service, db, asked) = setup(Vec::new(), json!({}), false).await;
    let started = Instant::now();
    let releases = service.search(&criteria(false, false), Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&releases), ["quick.test", "stalled.test", "torznab.test"]);
    assert_eq!(asked_of(&asked, "stalled.test"), 1);
    assert_eq!(asked_of(&asked, "torznab.test"), 1);
    assert!(!failed(&db, STALLED).await);
    assert!(!failed(&db, TORZNAB).await);
}

/// An indexer a FlareSolverr proxy shares a tag with: its request to the
/// site, before any challenge is seen, gets the short timeout too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_indexer_behind_flaresolverr_does_not_hold_up_the_search() {
    let (service, db, asked) = setup(vec![1], json!({}), true).await;
    ends_without_the_stalled(&service, &db, &asked, &criteria(false, true)).await;
}

/// An indexer's own Query Timeout (10 s at least, its validator's floor)
/// wins over the short one: the stalled Cardigann site's answer, later
/// than the short timeout, is waited for; the Torznab one, with none of
/// its own, is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_indexers_query_timeout_wins() {
    let (service, db, asked) = setup(Vec::new(), json!({"queryTimeout": 10}), false).await;
    let started = Instant::now();
    let releases = service.search(&criteria(false, true), Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&releases), ["quick.test", "stalled.test"]);
    assert_eq!(asked_of(&asked, "stalled.test"), 1);
    assert!(!failed(&db, STALLED).await);
    assert!(failed(&db, TORZNAB).await);
}
