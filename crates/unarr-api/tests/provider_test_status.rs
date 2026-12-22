//! A test of a stored provider records its status, as the originals'
//! factories' `Test` do (`IndexerFactory`, `NotificationFactory`,
//! `DownloadClientFactory`): a pass is `RecordSuccess` (one level down, the
//! back-off cleared), any failure, a warning included, is `RecordFailure`.
//! Everything answers from the mock; nothing leaves the machine.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::store;
use unarr_core::store::provider_status::ProviderStatus;
use unarr_core::{Db, Personality};
use unarr_mock::{fixtures_dir, Mock, API_KEY};

/// The Sonarr fixture, with `providers` added.
async fn sonarr(providers: Vec<Provider>) -> AppState {
    let db = Db::open_in_memory().unwrap();
    let file = fixtures_dir().join("sonarr/sonarr.db");
    unarr_import::sonarr::import(&file, &db).expect("import fixture");
    with_providers(Personality::Sonarr, db, providers).await
}

/// The Radarr fixture.
async fn radarr() -> AppState {
    let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
    let file = fixtures_dir().join("radarr/radarr.db");
    unarr_import::radarr::import(&file, &db).expect("import fixture");
    with_providers(Personality::Radarr, db, vec![]).await
}

async fn with_providers(personality: Personality, db: Db, providers: Vec<Provider>) -> AppState {
    db.call(move |conn| {
        for p in &providers {
            store::providers::insert_provider(conn, p)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let config = fixtures_dir()
        .join(personality.app_name().to_lowercase())
        .join("config.xml");
    let host = unarr_import::config_xml::read(&config, personality.default_port()).expect("config.xml");
    AppState::new(
        personality,
        db,
        Settings::from_host_config(host, personality),
        RuntimeInfo::detect(std::env::temp_dir()),
        LogBuffer::new(),
    )
}

/// The Prowlarr fixture, its indexers answered by the mock.
async fn prowlarr(root: &Path, mock: &Mock) -> AppState {
    let dir = fixtures_dir().join("prowlarr");
    let db = Db::open_in_memory_for(Personality::Prowlarr).expect("in-memory db");
    std::fs::create_dir_all(root).expect("test folder");
    let copy = root.join("prowlarr.db");
    std::fs::copy(dir.join("prowlarr.db"), &copy).expect("fixture copy");
    unarr_import::prowlarr::import(&copy, &db).expect("import fixture");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Prowlarr.default_port())
        .expect("config.xml");
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).expect("app data");
    let state = AppState::new(
        Personality::Prowlarr,
        db,
        Settings::from_host_config(host, Personality::Prowlarr),
        RuntimeInfo::detect(app_data),
        LogBuffer::new(),
    );
    state.prowlarr().set_upstream(Some(mock.url()));
    state.prowlarr().set_rate_limit(std::time::Duration::ZERO);
    state
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "unarr-provider-test-status-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn send(app: &axum::Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("X-Api-Key", API_KEY)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A back-off three failures deep, still running.
async fn back_off(state: &AppState, kind: ProviderKind, id: i64) {
    let now = Utc::now();
    let status = ProviderStatus {
        initial_failure: Some(now - Duration::hours(1)),
        most_recent_failure: Some(now - Duration::minutes(1)),
        escalation_level: 3,
        disabled_till: Some(now + Duration::hours(1)),
        ..ProviderStatus::default()
    };
    state
        .db()
        .call(move |conn| store::provider_status::upsert_provider_status(conn, kind, id, &status))
        .await
        .unwrap();
}

async fn status(state: &AppState, kind: ProviderKind, id: i64) -> ProviderStatus {
    state
        .db()
        .call(move |conn| store::provider_status::provider_status(conn, kind, id))
        .await
        .unwrap()
}

/// `RecordSuccess` on a back-off three deep.
fn assert_cleared(s: &ProviderStatus) {
    assert_eq!(s.escalation_level, 2, "{s:?}");
    assert_eq!(s.disabled_till, None, "{s:?}");
}

/// `RecordFailure` on a clean status (the back-off it sets depends on the
/// kind's policy and the startup grace period).
fn assert_failed(s: &ProviderStatus) {
    assert_eq!(s.escalation_level, 1, "{s:?}");
    assert!(s.most_recent_failure.is_some(), "{s:?}");
}

fn newznab(id: i64, base_url: String) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: format!("Mock Newznab {id}"),
        implementation: "Newznab".into(),
        config_contract: "NewznabSettings".into(),
        settings: json!({"baseUrl": base_url, "apiPath": "/api", "apiKey": API_KEY, "categories": [5030, 5040]}),
        tags: vec![],
        attributes: json!({"enableRss": true, "enableAutomaticSearch": true, "enableInteractiveSearch": true, "priority": 25}),
    }
}

#[tokio::test]
async fn sonarr_indexer_test_records_its_status() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let state = sonarr(vec![
        newznab(90, format!("{}/newznab", mock.url())),
        newznab(91, format!("{}/nothing", mock.url())),
    ])
    .await;
    let app = unarr_api::router(state.clone());
    back_off(&state, ProviderKind::Indexer, 90).await;

    let (_, passing) = send(&app, "GET", "/api/v3/indexer/90", Value::Null).await;
    let (code, body) = send(&app, "POST", "/api/v3/indexer/test", passing).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_cleared(&status(&state, ProviderKind::Indexer, 90).await);

    let (_, failing) = send(&app, "GET", "/api/v3/indexer/91", Value::Null).await;
    let (code, body) = send(&app, "POST", "/api/v3/indexer/test", failing).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    let s = status(&state, ProviderKind::Indexer, 91).await;
    assert_failed(&s);
    assert!(s.disabled_till.is_some(), "{s:?}");

    // `testall` goes through the same factory.
    back_off(&state, ProviderKind::Indexer, 90).await;
    send(&app, "POST", "/api/v3/indexer/testall", Value::Null).await;
    assert_cleared(&status(&state, ProviderKind::Indexer, 90).await);
}

#[tokio::test]
async fn an_unsaved_indexer_test_records_nothing() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let state = sonarr(vec![newznab(91, format!("{}/nothing", mock.url()))]).await;
    let app = unarr_api::router(state.clone());
    let (_, mut failing) = send(&app, "GET", "/api/v3/indexer/91", Value::Null).await;
    failing["id"] = json!(0);
    let (code, body) = send(&app, "POST", "/api/v3/indexer/test", failing).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        status(&state, ProviderKind::Indexer, 91).await,
        ProviderStatus::default()
    );
}

#[tokio::test]
async fn prowlarr_indexer_test_records_its_status() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let root = scratch("prowlarr");
    let state = prowlarr(&root, &mock).await;
    let app = unarr_api::router(state.clone());
    let (_, indexers) = send(&app, "GET", "/api/v1/indexer", Value::Null).await;
    let indexer = indexers
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["implementation"] == "Newznab" && i["enable"] == true)
        .expect("an enabled Newznab in the fixture")
        .clone();
    let id = indexer["id"].as_i64().unwrap();
    back_off(&state, ProviderKind::Indexer, id).await;

    let (code, body) = send(&app, "POST", "/api/v1/indexer/test", indexer.clone()).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_cleared(&status(&state, ProviderKind::Indexer, id).await);

    // The same indexer at a site that does not answer.
    let mut failing = indexer;
    for field in failing["fields"].as_array_mut().unwrap() {
        if field["name"] == "baseUrl" {
            field["value"] = json!("https://nothing.invalid");
        }
    }
    let before = status(&state, ProviderKind::Indexer, id).await;
    let (code, body) = send(&app, "POST", "/api/v1/indexer/test", failing).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    let s = status(&state, ProviderKind::Indexer, id).await;
    assert!(s.disabled_till.is_some(), "{s:?}");
    assert_ne!(s.most_recent_failure, before.most_recent_failure, "{s:?}");
    let _ = std::fs::remove_dir_all(&root);
}

fn webhook(id: i64, url: String) -> Provider {
    Provider {
        kind: ProviderKind::Notification,
        id,
        name: format!("Mock webhook {id}"),
        implementation: "Webhook".into(),
        config_contract: "WebhookSettings".into(),
        settings: json!({"url": url, "method": 1}),
        tags: vec![],
        attributes: json!({"onGrab": true}),
    }
}

#[tokio::test]
async fn sonarr_notification_test_records_its_status() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let state = sonarr(vec![
        webhook(90, format!("{}/webhook", mock.url())),
        webhook(91, format!("{}/nothing", mock.url())),
    ])
    .await;
    state.start_runtime().await.expect("the command runtime");
    state.commands().expect("the runtime").hold_scheduler();
    let app = unarr_api::router(state.clone());
    back_off(&state, ProviderKind::Notification, 90).await;

    let (_, passing) = send(&app, "GET", "/api/v3/notification/90", Value::Null).await;
    let (code, body) = send(&app, "POST", "/api/v3/notification/test", passing).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_cleared(&status(&state, ProviderKind::Notification, 90).await);

    let (_, failing) = send(&app, "GET", "/api/v3/notification/91", Value::Null).await;
    let (code, body) = send(&app, "POST", "/api/v3/notification/test", failing).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_failed(&status(&state, ProviderKind::Notification, 91).await);
}

/// qBittorrent without a category answers a warning: the test failed.
#[tokio::test]
async fn a_download_client_test_with_a_warning_records_a_failure() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let state = sonarr(vec![Provider {
        kind: ProviderKind::DownloadClient,
        id: 90,
        name: "Mock qBittorrent".into(),
        implementation: "QBittorrent".into(),
        config_contract: "QBittorrentSettings".into(),
        settings: json!({
            "host": "127.0.0.1",
            "port": mock.port(),
            "urlBase": "/qbittorrent",
            "username": unarr_mock::clients::MOCK_USER,
            "password": unarr_mock::clients::MOCK_PASSWORD,
            "tvCategory": "",
        }),
        tags: vec![],
        attributes: json!({"enable": true, "priority": 1, "removeCompletedDownloads": true, "removeFailedDownloads": true}),
    }])
    .await;
    let app = unarr_api::router(state.clone());
    let (_, client) = send(&app, "GET", "/api/v3/downloadclient/90", Value::Null).await;
    let (code, body) = send(&app, "POST", "/api/v3/downloadclient/test", client).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["isWarning"], true, "{body}");
    assert_failed(&status(&state, ProviderKind::DownloadClient, 90).await);
}

/// A *Custom Script* connection through the API: its settings are checked,
/// then the script is run, when it is saved and when it is tested.
#[tokio::test]
async fn a_custom_script_is_checked_and_tested() {
    custom_script_is_checked_and_tested(sonarr(vec![]).await).await;
}

#[tokio::test]
async fn a_custom_script_of_radarr_is_checked_and_tested() {
    custom_script_is_checked_and_tested(radarr().await).await;
}

async fn custom_script_is_checked_and_tested(state: AppState) {
    let script = |id: i64, path: &str, arguments: &str| {
        json!({
            "id": id,
            "name": "Script",
            "implementation": "CustomScript",
            "configContract": "CustomScriptSettings",
            "onGrab": true,
            "fields": [{"name": "path", "value": path}, {"name": "arguments", "value": arguments}],
            "tags": [],
        })
    };
    state.start_runtime().await.expect("the command runtime");
    state.commands().expect("the runtime").hold_scheduler();
    let app = unarr_api::router(state.clone());
    let url = "/api/v3/notification";
    let test = "/api/v3/notification/test";
    for (path, arguments, property, message) in [
        ("script.sh", "", "Path", "Invalid Path: 'script.sh'"),
        ("/bin/sh", "", "Path", "Must not be a descendant of '/bin'"),
        (
            "/config/a.sh",
            "-v",
            "Arguments",
            "Arguments are no longer supported for custom scripts",
        ),
        ("/config/not there.sh", "", "Path", "File does not exist"),
    ] {
        for url in [url, test] {
            let (code, body) = send(&app, "POST", url, script(0, path, arguments)).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(body[0]["propertyName"], property, "{body}");
            assert_eq!(body[0]["errorMessage"], message, "{body}");
        }
    }

    let dir = scratch(&format!("script-{}", state.personality().app_name()));
    std::fs::create_dir_all(&dir).unwrap();
    // Copied by another process, which leaves no writer open here.
    for (name, text) in [("good", "#!/bin/sh\nexit 0\n"), ("bad", "#!/bin/sh\nexit 9\n")] {
        let from = dir.join(format!("{name}.text"));
        std::fs::write(&from, text).unwrap();
        let installed = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([&from, &dir.join(name)])
            .status()
            .unwrap();
        assert!(installed.success());
    }
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let (code, body) = send(&app, "POST", url, script(0, &path("bad"), "")).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body[0]["errorMessage"], "Script exited with code: 9", "{body}");
    let (code, saved) = send(&app, "POST", url, script(0, &path("good"), "")).await;
    assert_eq!(code, StatusCode::CREATED, "{saved}");
    let id = saved["id"].as_i64().unwrap();
    back_off(&state, ProviderKind::Notification, id).await;
    let (code, body) = send(&app, "POST", test, saved).await;
    // A test that passes has no content in Radarr 7 (recorded).
    let passed = match state.personality() {
        Personality::Radarr => StatusCode::NO_CONTENT,
        _ => StatusCode::OK,
    };
    assert_eq!(code, passed, "{body}");
    assert_cleared(&status(&state, ProviderKind::Notification, id).await);
    std::fs::remove_dir_all(&dir).unwrap();
}
