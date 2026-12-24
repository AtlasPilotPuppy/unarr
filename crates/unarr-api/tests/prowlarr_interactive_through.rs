//! Sonarr's interactive search of a season through Unarr's Prowlarr, over
//! HTTP as in the container, with one indexer whose site does not answer
//! (TorrentDownload on 12 December 2026: the other 21 indexers' 4,981
//! releases waited a minute for it). Sonarr's requests say the search is
//! interactive, Prowlarr gives them the short timeout and one retry, and
//! the season's releases from the other indexer come back without it; the
//! slow indexer is failed in Prowlarr. An automatic search still waits for
//! it. The definitions are hand-made
//! (`tests/fixtures/prowlarr/interactive-timeout`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Router;
use chrono::Utc;
use serde_json::json;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::indexers::request::{SearchCriteria, SearchKind, SearchMode, SeriesIds};
use unarr_core::indexers::{IndexerClient, IndexerService, NewznabSettings};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::{store, Db, Personality};

/// The fixture's `config.xml` API key.
const API_KEY: &str = "0123456789abcdef0123456789abcdef";
/// The interactive timeout of the test, in place of 15 s.
const SHORT: Duration = Duration::from_secs(1);
/// Prowlarr's rate limit: the delay before the retry.
const RETRY_DELAY: Duration = Duration::from_millis(300);
/// How late `stalled.test` answers.
const LATE: Duration = Duration::from_secs(5);
const SLACK: Duration = Duration::from_millis(1500);

const QUICK: i64 = 1;
const STALLED: i64 = 2;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/prowlarr")
        .join(name)
}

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

/// Prowlarr serving on a free port with the quick and the stalled
/// Cardigann indexer, its sites the test's; Sonarr's indexer service with
/// one Torznab indexer for each, at Prowlarr, as the sync writes them.
async fn setup(root: &Path) -> (AppState, IndexerService, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sites = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(site).with_state(asked.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    db.call(|c| {
        for (id, definition) in [(QUICK, "unarr-quick"), (STALLED, "unarr-stalled")] {
            store::providers::insert_provider(
                c,
                &Provider {
                    kind: ProviderKind::Indexer,
                    id,
                    name: definition.into(),
                    implementation: "Cardigann".into(),
                    config_contract: "CardigannSettings".into(),
                    settings: json!({"definitionFile": definition, "extraFieldData": {}, "baseSettings": {}}),
                    tags: Vec::new(),
                    attributes: json!({"enable": true, "priority": 25}),
                },
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let host = unarr_import::config_xml::read(&fixture("config.xml"), Personality::Prowlarr.default_port())
        .expect("config.xml");
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).unwrap();
    let state = AppState::new(
        Personality::Prowlarr,
        db,
        Settings::from_host_config(host, Personality::Prowlarr),
        RuntimeInfo::detect(app_data),
        LogBuffer::new(),
    );
    let prowlarr = state.prowlarr();
    prowlarr.set_upstream(Some(sites));
    prowlarr.set_rate_limit(RETRY_DELAY);
    prowlarr.set_interactive_timeout(SHORT);
    prowlarr.set_definitions(Arc::new(Definitions::from_dir(fixture("interactive-timeout"))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = unarr_api::router(state.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });

    let sonarr = Db::open_in_memory_for(Personality::Sonarr).unwrap();
    sonarr
        .call(move |c| {
            for id in [QUICK, STALLED] {
                let settings = NewznabSettings {
                    base_url: format!("http://{address}/{id}/"),
                    api_path: "/api".into(),
                    api_key: API_KEY.into(),
                    categories: vec![5000],
                    ..NewznabSettings::default()
                };
                store::providers::insert_provider(
                    c,
                    &Provider {
                        kind: ProviderKind::Indexer,
                        id,
                        name: format!("Prowlarr {id}"),
                        implementation: "Torznab".into(),
                        config_contract: "TorznabSettings".into(),
                        settings: settings.to_value(),
                        tags: Vec::new(),
                        attributes: json!({
                            "enableRss": true,
                            "enableAutomaticSearch": true,
                            "enableInteractiveSearch": true,
                            "priority": 25,
                        }),
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let http = unarr_core::http::Clients::new(Personality::Sonarr).client;
    let client: &'static IndexerClient = Box::leak(Box::new(IndexerClient::for_personality(
        http,
        Personality::Sonarr,
    )));
    client.set_rate_limit(std::time::Duration::ZERO);
    (state, IndexerService::with_client(sonarr, client), asked)
}

fn season() -> SearchCriteria {
    SearchCriteria {
        series: SeriesIds::default(),
        scene_titles: vec!["Doc".into()],
        mode: SearchMode::Default,
        kind: SearchKind::Season { season: 2 },
    }
}

fn hosts(releases: &[unarr_core::indexers::ReleaseInfo]) -> Vec<String> {
    let mut hosts: Vec<String> = releases
        .iter()
        .filter_map(|r| r.title.rsplit('-').next().map(str::to_string))
        .collect();
    hosts.sort();
    hosts
}

async fn failed_in_prowlarr(state: &AppState, id: i64) -> bool {
    state
        .db()
        .call(move |c| store::provider_status::provider_status(c, ProviderKind::Indexer, id))
        .await
        .unwrap()
        .most_recent_failure
        .is_some()
}

fn root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("unarr-{name}-{}", std::process::id()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sonarrs_interactive_search_does_not_wait_for_an_indexer_that_does_not_answer() {
    let root = root("interactive-through");
    let (prowlarr, sonarr, asked) = setup(&root).await;
    let started = Instant::now();
    let found = sonarr.search(&season(), true, &[], Utc::now()).await.unwrap();
    let took = started.elapsed();
    assert!(took < SHORT * 2 + RETRY_DELAY + SLACK, "{took:?}");
    assert_eq!(found.indexers_searched, 2);
    assert_eq!(hosts(&found.releases), ["quick.test"]);
    assert_eq!(
        asked.load(Ordering::SeqCst),
        2,
        "asked once more after the time-out"
    );
    assert!(failed_in_prowlarr(&prowlarr, STALLED).await);
    assert!(!failed_in_prowlarr(&prowlarr, QUICK).await);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sonarrs_automatic_search_keeps_the_long_timeout() {
    let root = root("automatic-through");
    let (prowlarr, sonarr, asked) = setup(&root).await;
    let started = Instant::now();
    let found = sonarr.search(&season(), false, &[], Utc::now()).await.unwrap();
    assert!(started.elapsed() >= LATE, "{:?}", started.elapsed());
    assert_eq!(hosts(&found.releases), ["quick.test", "stalled.test"]);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(!failed_in_prowlarr(&prowlarr, STALLED).await);
    let _ = std::fs::remove_dir_all(&root);
}
