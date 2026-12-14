//! A Cardigann indexer behind a Cloudflare challenge and a FlareSolverr
//! proxy: the first search is solved, the next ones reuse the solution
//! (the cookies the indexer keeps, the user agent kept per host) and do
//! not ask the solver again, as `FlareSolverr.PreRequest` and
//! `HttpIndexerBase.UpdateCookies` do in the original. Not in the
//! original (#155): the user agent is kept with the cookies, so a restart
//! does not ask the solver again. Local stand-ins only; the definition is
//! hand-made (`tests/fixtures/prowlarr/interactive-timeout`).

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use chrono::Utc;
use serde_json::json;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::definitions::Definitions;
use unarr_core::prowlarr::search::Criteria;
use unarr_core::prowlarr::service::Service;
use unarr_core::{store, Db, Personality};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/prowlarr/interactive-timeout"
);

#[derive(Default)]
struct Counts {
    site: usize,
    solver: usize,
}

type Shared = Arc<Mutex<Counts>>;

const CHALLENGE: &str =
    "<!DOCTYPE html><html><head><title>Just a moment...</title></head><body></body></html>";

async fn site(State(counts): State<Shared>, request: Request) -> Response {
    counts.lock().unwrap().site += 1;
    let h = |name| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    if !(h(header::COOKIE).contains("cf_clearance=solved") && h(header::USER_AGENT) == "Solved/1.0") {
        return (
            StatusCode::FORBIDDEN,
            [
                (header::SERVER, "cloudflare"),
                (header::CONTENT_TYPE, "text/html"),
            ],
            CHALLENGE,
        )
            .into_response();
    }
    let page = "<!DOCTYPE html><html><body><table>\
         <tr class=\"release\"><td class=\"title\">Doc.2025.S02.1080p.WEB-DL-quick.test</td>\
         <td><a href=\"/dl/1.torrent\">dl</a></td></tr></table></body></html>";
    ([(header::CONTENT_TYPE, "text/html; charset=UTF-8")], page).into_response()
}

async fn solver(State(counts): State<Shared>) -> Response {
    counts.lock().unwrap().solver += 1;
    axum::Json(json!({
        "status": "ok",
        "solution": {"cookies": [{"name": "cf_clearance", "value": "solved"}], "userAgent": "Solved/1.0"},
    }))
    .into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_solved_challenge_is_reused_by_the_next_searches() {
    let counts = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1", post(solver))
        .fallback(site)
        .with_state(counts.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let providers = vec![
        Provider {
            kind: ProviderKind::Indexer,
            id: 1,
            name: "Unarr Quick".into(),
            implementation: "Cardigann".into(),
            config_contract: "CardigannSettings".into(),
            settings: json!({"definitionFile": "unarr-quick", "extraFieldData": {}, "baseSettings": {}}),
            tags: vec![1],
            attributes: json!({"enable": true, "priority": 25}),
        },
        Provider {
            kind: ProviderKind::IndexerProxy,
            id: 1,
            name: "Byparr".into(),
            implementation: "FlareSolverr".into(),
            config_contract: "FlareSolverrSettings".into(),
            settings: json!({"host": address, "requestTimeout": 60}),
            tags: vec![1],
            attributes: json!({}),
        },
    ];
    db.call(move |c| {
        for p in &providers {
            store::providers::insert_provider(c, p)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let start = || {
        let http = unarr_core::http::Clients::new(Personality::Prowlarr);
        let service = Arc::new(Service::new(db.clone(), http.client, http.no_redirect));
        service.set_rate_limit(std::time::Duration::ZERO);
        service.set_upstream(Some(address.clone()));
        service.set_definitions(Arc::new(Definitions::from_dir(FIXTURE)));
        service
    };
    let search = |service: Arc<Service>, term: &'static str| async move {
        let criteria = Criteria {
            search_type: "search".into(),
            search_term: Some(term.into()),
            ..Criteria::default()
        };
        service.search(&criteria, Utc::now()).await.unwrap()
    };
    let service = start();
    for (i, term) in ["Doc 2025 S02", "Doc 2025 S03", "Doc 2025 S04"]
        .iter()
        .enumerate()
    {
        let releases = search(service.clone(), term).await;
        assert_eq!(releases.len(), 1, "search {i}");
        let c = counts.lock().unwrap();
        assert_eq!(c.solver, 1, "search {i}: solved once, then reused");
        assert_eq!(c.site, 2 + i, "search {i}");
    }

    // A restart: a new service over the same database, nothing in memory.
    // The stored cookie goes out with the stored user agent: no challenge.
    drop(service);
    let service = start();
    let releases = search(service, "Doc 2025 S05").await;
    assert_eq!(releases.len(), 1, "after the restart");
    let c = counts.lock().unwrap();
    assert_eq!(c.solver, 1, "after the restart: not solved again");
    assert_eq!(c.site, 5, "after the restart: one request, not challenged");
}
