//! Contract tests of the Lidarr personality: replay the requests recorded
//! from the real Lidarr 3.1.6 (`tests/fixtures/lidarr/golden/`) against
//! Unarr on the imported fixture and compare status and JSON body, with the
//! comparison modes of the other replays (`tests/common`).
//!
//! The reads of milestone 6a replay without a command runtime: what the
//! original's own runs leave (the commands of its start) is not compared,
//! and its health checks are not recorded. The acquisition of 6b
//! (`golden-acquisition`) replays with the runtime and the mock.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::{Db, Personality};

mod common;
use common::*;

const API_KEY: &str = "0123456789abcdef0123456789abcdef";

/// Goldens recorded and not answered as the original yet, with the
/// milestone that brings them.
const PENDING: &[&str] = &[
    // The commands of the original's start: this replay of the reads
    // starts no command runtime (the acquisition's replay does).
    "command",
];

fn mode(name: &str) -> Mode {
    match name {
        // What the machine and the runtime are, and when the original started.
        "system-status" | "apikey-query-system-status" => Mode::Exact(&[
            "startTime",
            "mode",
            "startupPath",
            "appData",
            "osName",
            "osVersion",
            "runtimeVersion",
            "runtimeName",
            "isUserInteractive",
            "packageVersion",
            "packageAuthor",
            "packageUpdateMechanism",
            "databaseVersion",
            "isDocker",
            "isContainerized",
            "isDebug",
        ]),
        "session-initialize-json" => Mode::Exact(&["userHash", "analytics"]),
        "noauth-initialize-json" | "noauth-login" => Mode::Html,
        "feed-ics" => Mode::Calendar,
        // A refused query or a missing file: the trace id is the request's.
        "artist-mbid-bad" | "mediacover-404" => Mode::Exact(&["traceId"]),
        // The original's exception names its stack.
        n if n.ends_with("-404") || n.ends_with("-missing") => Mode::Exact(&["description"]),
        // The scheduled tasks' clocks are the recording's start.
        "system-task" | "system-task-1" => Mode::Shape,
        // Each program logs its own lines.
        "log" => Mode::ShapeWithout(&["exception", "exceptionType"]),
        "update" => Mode::InstalledUpdate,
        // Lidarr builds `contentsUrl` from a route that no longer exists
        // (`/api/v1//lidarr.txt`), as Radarr and Prowlarr do.
        "log-file" => Mode::Multiset(&["lastWriteTime", "contentsUrl", "id"]),
        // The disk's free space moves while the replay runs, and the
        // recording's `/music` exists only where it was recorded, as
        // Radarr's replay leaves `/movies`.
        n if n.starts_with("rootfolder") => Mode::Exact(&["freeSpace", "totalSpace", "accessible"]),
        _ => Mode::Exact(&[]),
    }
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lidarr")
}

fn build_state(root: &Path) -> AppState {
    let dir = fixture_dir();
    let db = Db::open_in_memory_for(Personality::Lidarr).expect("in-memory db");
    unarr_import::lidarr::import(&dir.join("lidarr.db"), &db).expect("import fixture");
    db.call_blocking(|conn| unarr_core::music::defaults::ensure(conn))
        .expect("the start's defaults");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Lidarr.default_port())
        .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Lidarr);
    let app_data = root.join("appdata");
    let logs_dir = app_data.join("logs");
    std::fs::create_dir_all(&logs_dir).expect("app data");
    // The fixture logs at debug: the original writes both files.
    std::fs::write(logs_dir.join("lidarr.txt"), "").expect("log file");
    std::fs::write(logs_dir.join("lidarr.debug.txt"), "").expect("debug log file");
    let mut runtime = RuntimeInfo::detect(app_data.clone());
    runtime.media_cover_dir = app_data.join("MediaCover");
    let logs = LogBuffer::new();
    logs.push("info", "unarr", "contract test".into(), None);
    let state = AppState::new(Personality::Lidarr, db, settings, runtime, logs);
    // The recorded searches are replayed without the two seconds between them.
    state.indexers().set_rate_limit(std::time::Duration::ZERO);
    state
}

/// Root folder watching is on in the fixture, as in the original's
/// (`WatchLibraryForChanges` is not in its `Config`, and defaults to on),
/// and no scan of it shows in the recordings: none of their changes from
/// outside was followed by 30 quiet seconds. A replay runs at another
/// pace; its watcher waits a day, so that it never scans in the middle.
fn hold_root_folder_watching(state: &AppState) {
    if let Some(watching) = state.commands().ok().and_then(|r| r.root_folder_watching()) {
        watching.set_debounce(std::time::Duration::from_secs(24 * 3600));
    }
}

async fn send(app: &axum::Router, g: &Golden, session: &str) -> (StatusCode, Value) {
    let mut req = Request::builder().method(g.method.as_str()).uri(&g.path);
    if !g.name.starts_with("noauth") && !g.name.starts_with("session") {
        req = req
            .header("host", "127.0.0.1:8686")
            .header("user-agent", "Python-urllib/3.13")
            .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                40000,
            ))));
    }
    if g.name.starts_with("session") {
        req = req.header("cookie", session);
    } else if !g.name.starts_with("noauth") && !g.path.contains("apikey=") {
        req = req.header("X-Api-Key", API_KEY);
    }
    let body = match &g.request_body {
        Some(json) => {
            req = req.header("content-type", "application/json");
            Body::from(json.clone())
        }
        None => Body::empty(),
    };
    let mut response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    // The recorder (urllib) follows redirects within the application.
    if response.status().is_redirection() {
        if let Some(location) = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
        {
            response = app
                .clone()
                .oneshot(Request::builder().uri(&location).body(Body::empty()).unwrap())
                .await
                .unwrap();
        }
    }
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, body)
}

#[tokio::test]
async fn lidarr_golden_responses_match() {
    let dir = fixture_dir();
    if !dir.join("lidarr.db").is_file() {
        panic!("no Lidarr fixture at {}", dir.display());
    }
    let root = std::env::temp_dir().join(format!("unarr-lidarr-contract-{}", std::process::id()));
    let state = build_state(&root);
    let goldens = load_goldens(&dir.join("golden"));
    let app = unarr_api::router(state.clone());
    let session = login_cookie(&app).await;
    let mut ids = std::collections::HashMap::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    let only: Vec<String> = std::env::var("UNARR_CONTRACT_ONLY")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    for g in &goldens {
        if g.method == "sleep" || g.to_mock {
            continue;
        }
        // Every answer names its ids, for the requests after it.
        let id = g
            .body
            .get("id")
            .or_else(|| g.body.get(0).and_then(|first| first.get("id")));
        if let Some(id) = id.and_then(Value::as_i64) {
            ids.insert(g.name.clone(), id);
        }
        if PENDING.contains(&g.name.as_str()) && std::env::var_os("UNARR_CONTRACT_ALL").is_none() {
            continue;
        }
        if !only.is_empty() && !only.iter().any(|p| g.name.starts_with(p.as_str())) {
            continue;
        }
        checked += 1;
        state.set_now(g.recorded_at);
        let mut sent = g.clone();
        sent.path = substitute_ids(&g.path, &ids);
        let (status, body) = send(&app, &sent, &session).await;
        if status.as_u16() != g.status {
            failures.push(format!(
                "{} ({}): status {} expected, {status} got",
                g.name, sent.path, g.status
            ));
            continue;
        }
        let problems = compare(mode(&g.name), &g.body, &body);
        if !problems.is_empty() {
            failures.push(format!(
                "{} ({}):\n    {}",
                g.name,
                sent.path,
                problems.join("\n    ")
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        !only.is_empty() || checked > 100,
        "only {checked} goldens replayed"
    );
    assert!(
        failures.is_empty(),
        "{} of {checked} Lidarr goldens differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// `trackfile` by ids answers as the original's `BasicRepository.Get`:
/// no ids (`unmapped=false` alone) give an empty list, and a missing id
/// the error `album?albumIds=` gives (golden `album-ids-missing`).
#[tokio::test]
async fn trackfile_by_ids_answers_as_the_originals_get() {
    let root = std::env::temp_dir().join(format!("unarr-lidarr-trackfile-{}", std::process::id()));
    let app = unarr_api::router(build_state(&root));
    let golden = |name: &str, path: String| Golden {
        name: name.into(),
        method: "GET".into(),
        to_mock: false,
        path,
        request_body: None,
        status: 200,
        body: Value::Null,
        recorded_at: None,
    };
    let (status, body) = send(
        &app,
        &golden(
            "trackfile-unmapped-false",
            "/api/v1/trackfile?unmapped=false".into(),
        ),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::json!([]));

    let (_, files) = send(
        &app,
        &golden("trackfile-by-artist", "/api/v1/trackfile?artistId=27".into()),
        "",
    )
    .await;
    let first = files[0]["id"].as_i64().expect("a file of artist 27");
    let (status, body) = send(
        &app,
        &golden("trackfile-ids", format!("/api/v1/trackfile?trackFileIds={first}")),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().map(Vec::len), Some(1));
    let (status, body) = send(
        &app,
        &golden(
            "trackfile-ids-missing",
            format!("/api/v1/trackfile?trackFileIds={first}&trackFileIds=9999999"),
        ),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["message"], "Expected query to return 2 rows but returned 1");
    let _ = std::fs::remove_dir_all(&root);
}

/// The port the recordings name for the mock services: the Python mock's.
const RECORDED_MOCK_PORT: u16 = 18989;

/// Where a connection names the mock, the recording's port swapped for
/// the replay's.
fn swap_mock_port(v: &mut Value, from: u16, to: u16) {
    match v {
        Value::String(s) => {
            let address = format!("127.0.0.1:{from}");
            if s.contains(&address) {
                *s = s.replace(&address, &format!("127.0.0.1:{to}"));
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|i| swap_mock_port(i, from, to)),
        Value::Object(map) => {
            // A download client's `port` field.
            if map.get("name").and_then(Value::as_str) == Some("port")
                && map.get("value").and_then(Value::as_u64) == Some(u64::from(from))
            {
                map.insert("value".into(), Value::from(to));
            }
            map.values_mut().for_each(|x| swap_mock_port(x, from, to));
        }
        _ => {}
    }
}

fn acquisition_mode(name: &str) -> Mode {
    match name {
        // The test's message names the mock's address, the replay's port.
        n if n.starts_with("indexer-test") || n.starts_with("downloadclient-test") => Mode::Exact(&[]),
        // The original's exception names its stack.
        "command-unknown" | "command-series-search" | "release-grab-uncached" => {
            Mode::Exact(&["description"])
        }
        // A command just posted may or may not have started.
        n if n.starts_with("command-") && !n.ends_with("-get") && !n.ends_with("-missing") => Mode::Exact(&[
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "lastExecutionTime",
            "id",
            "status",
        ]),
        // A command's clocks are the replay's; its body and result are
        // compared.
        n if n.starts_with("command-") && !n.ends_with("-missing") => Mode::Exact(&[
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "lastExecutionTime",
            "id",
        ]),
        // The clients' clocks: when the mock reports the item added and
        // how long it has left.
        // The clients name their downloads at random, and the queue's ids
        // are a hash of the name.
        n if n.starts_with("queue") && !n.ends_with("-missing") => Mode::Exact(&[
            "downloadId",
            "id",
            "timeleft",
            "estimatedCompletionTime",
            "added",
            "lastSearchTime",
        ]),
        n if n.starts_with("history") || n.starts_with("blocklist") => Mode::Exact(&[
            "date",
            "age",
            "ageHours",
            "ageMinutes",
            "publishedDate",
            "downloadId",
        ]),
        n if n.starts_with("release") && !n.ends_with("-missing") => {
            Mode::Exact(&["age", "ageHours", "ageMinutes"])
        }
        n if n.ends_with("-missing") => Mode::Exact(&["description"]),
        // When a search ran is the replay's clock.
        n if n.starts_with("wanted") => Mode::Exact(&["lastSearchTime"]),
        _ => Mode::Exact(&[]),
    }
}

/// Milestone 6b: an interactive search and its grabs, a push, the queue,
/// its removal to the blocklist, then an RSS sync, an album search and an
/// artist search through the command runtime, replayed against the Rust
/// mock as the real Lidarr was recorded against the Python one
/// (`tests/fixtures/lidarr/golden-acquisition`).
#[tokio::test]
async fn lidarr_acquisition_goldens_match() {
    let dir = fixture_dir();
    let golden_dir = dir.join("golden-acquisition");
    let root = std::env::temp_dir().join(format!("unarr-lidarr-acquisition-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let downloads = root.join("downloads");
    std::fs::create_dir_all(&downloads).expect("downloads dir");
    let mock = unarr_mock::Mock::start_with(
        unarr_mock::fixtures_dir(),
        0,
        unarr_mock::MockDirs {
            downloads: None,
            tv: None,
            movies: None,
            music: None,
        },
    )
    .await
    .expect("a mock on a free port");
    let state = build_state(&root);
    let goldens = load_goldens(&golden_dir);
    let start = goldens
        .iter()
        .filter_map(|g| g.recorded_at)
        .min()
        .expect("a recording time");
    state
        .db()
        .call(move |conn| {
            let ids: Vec<i64> = conn
                .prepare("SELECT id FROM scheduled_tasks")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for id in ids {
                unarr_core::store::providers::set_scheduled_task_execution(conn, id, start, start)?;
            }
            Ok(())
        })
        .await
        .expect("freeze the scheduled tasks");
    state.set_now(Some(start));
    state.start_runtime().await.expect("the runtime");
    hold_scheduler(&state);
    hold_root_folder_watching(&state);
    // The hub, as Radarr's acquisition replay compares it: stretch by
    // stretch between the list's sleeps.
    let mut hub = state.hub().subscribe();
    let mut stretches: Vec<std::collections::BTreeSet<String>> = vec![Default::default()];
    let heard = |hub: &mut tokio::sync::broadcast::Receiver<Value>,
                 stretches: &mut Vec<std::collections::BTreeSet<String>>| {
        while let Ok(m) = hub.try_recv() {
            if let Some(k) = import_hub_key(&m) {
                stretches.last_mut().unwrap().insert(k);
            }
        }
    };
    let app = unarr_api::router(state.clone());
    let session = login_cookie(&app).await;
    let only: Vec<String> = std::env::var("UNARR_CONTRACT_ONLY")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let dump: Vec<String> = std::env::var("UNARR_CONTRACT_DUMP")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let mut ids = std::collections::HashMap::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    for g in &goldens {
        heard(&mut hub, &mut stretches);
        if g.method == "sleep" {
            let seconds: i64 = g.path.parse().expect("sleep seconds");
            state.set_now(Some(state.now() + chrono::Duration::seconds(seconds)));
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                state.commands().expect("the runtime").wait_idle(),
            )
            .await
            .expect("commands finish within a minute");
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                state.commands().expect("the runtime").flush_events(),
            )
            .await
            .expect("the hub relay catches up within a minute");
            heard(&mut hub, &mut stretches);
            stretches.push(Default::default());
            continue;
        }
        if g.to_mock {
            continue;
        }
        // The recorded id stands in until ours is known.
        if let Some(id) = g
            .body
            .get("id")
            .or_else(|| g.body.get(0).and_then(|first| first.get("id")))
            .and_then(Value::as_i64)
        {
            ids.insert(g.name.clone(), id);
        }
        state.set_now(g.recorded_at);
        let mut sent = g.clone();
        sent.path = substitute_ids(&g.path, &ids);
        if let Some(body) = &g.request_body {
            let mut json: Value = serde_json::from_str(body).expect("a JSON body");
            swap_mock_port(&mut json, RECORDED_MOCK_PORT, mock.port());
            sent.request_body = Some(json.to_string());
        }
        let (status, mut body) = send(&app, &sent, &session).await;
        swap_mock_port(&mut body, mock.port(), RECORDED_MOCK_PORT);
        if let Some(id) = body
            .get("id")
            .or_else(|| body.get(0).and_then(|first| first.get("id")))
            .and_then(Value::as_i64)
        {
            ids.insert(g.name.clone(), id);
        }
        if dump.contains(&g.name) {
            eprintln!(
                "--- {} answered {status}:\n{}",
                g.name,
                serde_json::to_string_pretty(&body).unwrap_or_default()
            );
        }
        if !only.is_empty() && !only.iter().any(|p| g.name.starts_with(p.as_str())) {
            continue;
        }
        checked += 1;
        if status.as_u16() != g.status {
            failures.push(format!(
                "{}: status {} expected, {status} got: {}",
                g.name,
                g.status,
                short(&body)
            ));
            continue;
        }
        let problems = compare(acquisition_mode(&g.name), &g.body, &body);
        if !problems.is_empty() {
            failures.push(format!(
                "{} ({} {}):\n    {}",
                g.name,
                g.method,
                g.path,
                problems.join("\n    ")
            ));
        }
    }
    heard(&mut hub, &mut stretches);
    if only.is_empty() {
        failures.extend(compare_hub(&golden_dir, &goldens, &stretches));
    }
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
    assert!(checked > 0, "no goldens checked");
    assert!(
        failures.is_empty(),
        "{} of {checked} acquisition goldens differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// How each answer of the import recording is compared.
fn import_mode(name: &str) -> Mode {
    const CLOCKS: &[&str] = &[
        "queued",
        "started",
        "ended",
        "duration",
        "stateChangeTime",
        "lastExecutionTime",
        "id",
    ];
    match name {
        // The exception's description names the original's stack.
        "trackfile-delete-missing" | "trackfile-bulk-delete-missing" => Mode::Exact(&["description"]),
        // A command just posted may or may not have started.
        "import-refresh-1"
        | "upgrade-refresh"
        | "untagged-refresh"
        | "command-manual-import"
        | "command-rescan-folders"
        | "command-rename-files"
        | "command-retag-files"
        | "command-retag-scrub" => Mode::Exact(&[
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "lastExecutionTime",
            "id",
            "status",
            "message",
        ]),
        n if n.ends_with("-get") => Mode::Exact(CLOCKS),
        // The replay's clock keeps whole seconds.
        n if n.contains("-push") => Mode::Exact(&["age", "ageHours", "ageMinutes"]),
        // The test's message names the mock's address, the replay's port.
        n if n.starts_with("notification-create") || n.starts_with("downloadclient-create") => {
            Mode::Exact(&[])
        }
        // The clients' clocks.
        // Ties on the sort key come out in any order.
        n if n.contains("queue") => {
            Mode::Unordered(&["timeleft", "estimatedCompletionTime", "added", "lastSearchTime"])
        }
        n if n.contains("history") => {
            Mode::Exact(&["date", "age", "ageHours", "ageMinutes", "publishedDate"])
        }
        n if n.contains("trackfiles") => Mode::Exact(&["dateAdded"]),
        // The original lists a folder in the order the disk enumerates it.
        // Its ids hash the path, the replay's folder here.
        n if n.starts_with("manualimport") && !n.contains("-album") => Mode::Multiset(&["id"]),
        "rename-preview-missing" => Mode::Exact(&["description"]),
        // What the targets received: when it was sent, and the files' clocks.
        n if n.ends_with("notifications") => Mode::Exact(&["timestamp", "dateAdded"]),
        n if n.starts_with("import-album")
            || n.starts_with("rescan-album")
            || n.starts_with("manualimport-album") =>
        {
            Mode::Exact(&["lastSearchTime"])
        }
        _ => Mode::Exact(&[]),
    }
}

/// A hub message's key: the name, the action and the resource's id; a
/// command by its name and last message once it ended; `None` for the
/// rest.
fn import_hub_key(message: &Value) -> Option<String> {
    let name = message["name"].as_str()?;
    let body = &message["body"];
    let action = body["action"].as_str().unwrap_or("");
    let resource = body["resource"].as_object()?;
    match name {
        "queue/status" | "version" => None,
        "command" => (resource.get("status")? == "completed").then(|| {
            format!(
                "command {} ended",
                resource.get("name").map(|v| v.to_string()).unwrap_or_default()
            )
        }),
        _ => Some(format!(
            "{name} {action} id={}",
            resource.get("id").map(|v| v.to_string()).unwrap_or_default()
        )),
    }
}

/// Milestone 6c, second half: downloads of the clips imported by the
/// refresh (with tags), refused (an upgrade with missing tracks, the
/// untagged clips) and imported by hand, the previews of a rename and a
/// retag, and a disk scan, with the history, the hub and what Discord, the
/// webhook and Plex received, replayed against the Rust mock as the real
/// Lidarr was recorded against the Python one
/// (`tests/fixtures/lidarr/golden-import`).
#[tokio::test]
async fn lidarr_import_goldens_match() {
    replay_music_goldens("golden-import", None).await;
}

/// Milestone 6c, second half: the rename previews of the nine artists and
/// a `RenameFiles` of one, on the fixture with renaming on, with the
/// history, the hub and what the three targets received
/// (`tests/fixtures/lidarr/golden-rename`).
#[tokio::test]
async fn lidarr_rename_goldens_match() {
    replay_music_goldens(
        "golden-rename",
        Some("UPDATE naming_config SET rename_tracks = 1"),
    )
    .await;
}

/// How a settings golden compares.
fn settings_mode(name: &str) -> Mode {
    match name {
        // The message names the user the process runs as, the
        // recording machine's or the replay's.
        "config-mediamanagement-put-bin-missing" => Mode::Exact(&["errorMessage", "user"]),
        // An exception's description names its stack.
        n if n.ends_with("-missing")
            || n.ends_with("-used")
            || n.ends_with("-relative")
            || n.ends_with("-empty") && n.starts_with("rootfolder")
            || n.ends_with("-duplicate")
            || n.ends_with("-bad-regex") =>
        {
            Mode::Exact(&["description"])
        }
        // The disk's free space moves while the replay runs.
        n if n.starts_with("rootfolder") => Mode::Exact(&["freeSpace", "totalSpace"]),
        // `UpdateMany` leaves the five-second cache as it was: the
        // original answers, and reads back, what was there before; Unarr
        // answers with what it wrote.
        "qualitydefinition-update-many" | "qualitydefinition-after" => {
            Mode::Exact(&["minSize", "maxSize", "preferredSize"])
        }
        _ => Mode::Exact(&[]),
    }
}

/// Every `images` list sorted by cover type.
fn sort_images(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, child) in map.iter_mut() {
                if k == "images" {
                    if let Value::Array(items) = child {
                        items.sort_by_key(|i| i["coverType"].as_str().unwrap_or("").to_string());
                    }
                }
                sort_images(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sort_images),
        _ => {}
    }
}

/// How a library golden compares.
fn library_mode(name: &str) -> Mode {
    match name {
        n if n.ends_with("-missing") || n.ends_with("-unknown") && !n.starts_with("artist-lookup") => {
            Mode::Exact(&["description"])
        }
        // The command's clocks, and how far it got when it was answered.
        n if n.starts_with("command") => Mode::Exact(&[
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "lastExecutionTime",
            "id",
            "status",
        ]),
        // When the rows were written, and the covers' clocks.
        _ => Mode::Exact(&["added", "lastInfoSync", "url"]),
    }
}

/// Milestone 6d's library: lookups, refreshes, adds, edits and deletions,
/// recorded from the real Lidarr (`tests/fixtures/lidarr/golden-library`).
#[tokio::test]
async fn lidarr_library_goldens_match() {
    replay_music_goldens("golden-library", None).await;
}

/// Milestone 6d's reprocessing of the interactive import, recorded from
/// the real Lidarr (`tests/fixtures/lidarr/golden-manualimport`).
#[tokio::test]
async fn lidarr_manual_import_goldens_match() {
    replay_music_goldens("golden-manualimport", None).await;
}

/// How each answer of the clients' recording is compared.
fn clients_mode(name: &str) -> Mode {
    match name {
        // What the machine and the runtime are, and when the original started.
        "cleanuparr-status" => mode("system-status"),
        // The original's exception names its stack.
        n if n.ends_with("-missing") => Mode::Exact(&["description"]),
        // The queue's ids hash the clients' download names.
        n if n.contains("queue") => Mode::Unordered(&[
            "id",
            "timeleft",
            "estimatedCompletionTime",
            "added",
            "lastSearchTime",
        ]),
        // The hook's import fails as the original's does: the status and
        // the result are compared, not the stack of its exception.
        "hook-command-get" => Mode::Exact(&[
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "lastExecutionTime",
            "id",
            "message",
            "exception",
        ]),
        // Two rows marked failed within one second: the replay's clock keeps
        // whole seconds, so they tie on the sort key.
        "blocklist-after-failed" | "history-after-failed" => {
            Mode::Unordered(&["date", "age", "ageHours", "ageMinutes", "publishedDate"])
        }
        // A posted command and its poll: the clocks, and whether it had
        // started when it was answered.
        n if n.ends_with("-get") || n == "refresh" || n == "hook-command" || n == "cleanuparr-search" => {
            Mode::Exact(&[
                "queued",
                "started",
                "ended",
                "duration",
                "stateChangeTime",
                "lastExecutionTime",
                "id",
                "status",
                "message",
            ])
        }
        n if n.contains("history")
            || n.contains("blocklist")
            || n.starts_with("check-downloads")
            || n == "cleanuparr-grabs-since" =>
        {
            Mode::Exact(&["date", "age", "ageHours", "ageMinutes", "publishedDate", "id"])
        }
        n if n.contains("trackfiles") || n.starts_with("trackfile") => Mode::Exact(&["dateAdded"]),
        // The original lists a folder in the order the disk enumerates it;
        // its ids hash the path, the replay's folder here.
        n if n.contains("manualimport") => Mode::Multiset(&["id"]),
        n if n.contains("wanted") || n.contains("albums") || n.starts_with("parse") => {
            Mode::Exact(&["lastSearchTime"])
        }
        n if n.contains("-push") => Mode::Exact(&["age", "ageHours", "ageMinutes"]),
        n if n.starts_with("downloadclient-create") => Mode::Exact(&[]),
        _ => Mode::Exact(&[]),
    }
}

/// How each answer of the held releases' recording is compared.
fn pending_mode(name: &str) -> Mode {
    match name {
        // The replay's clock keeps whole seconds.
        n if n.starts_with("push") => Mode::Exact(&["age", "ageHours", "ageMinutes"]),
        n if n.ends_with("-missing") => Mode::Exact(&["description"]),
        // The grabbed download's clocks are the mock client's.
        "pending-queue-after" => Mode::Unordered(&[
            "timeleft",
            "added",
            "lastSearchTime",
            "downloadId",
            "estimatedCompletionTime",
        ]),
        // How long is left is the replay's clock against the original's;
        // when a held release will be grabbed is compared.
        n if n.contains("queue") || n.contains("details") => {
            Mode::Unordered(&["timeleft", "added", "lastSearchTime", "downloadId"])
        }
        n if n.contains("history") || n.contains("blocklist") => Mode::Exact(&[
            "date",
            "age",
            "ageHours",
            "ageMinutes",
            "publishedDate",
            "downloadId",
        ]),
        n if n.starts_with("downloadclient-create") => Mode::Exact(&[]),
        _ => Mode::Exact(&[]),
    }
}

/// Milestone 6d, second half: releases a delay profile holds, in the
/// queue, grabbed and removed from it (`tests/fixtures/lidarr/golden-pending`).
#[tokio::test]
async fn lidarr_pending_goldens_match() {
    replay_music_goldens("golden-pending", None).await;
}

/// Milestone 6d, second half: what the homelab's clients ask (Unpackerr,
/// its import hook, check-downloads, Cleanuparr), `parse`, the history's
/// "Mark as failed" and the track file editor, with the hub, replayed
/// against the Rust mock (`tests/fixtures/lidarr/golden-clients`).
#[tokio::test]
async fn lidarr_clients_goldens_match() {
    replay_music_goldens("golden-clients", None).await;
}

/// The providers `golden-settings/setup.sh` puts in the copy, of classes
/// the original no longer has: the replay inserts them as the recording
/// did, and the start removes them.
const OBSOLETE_PROVIDERS: &str = "
    INSERT INTO providers (kind, id, name, implementation, config_contract) VALUES
        ('indexer', 901, 'Old Waffles', 'Waffles', 'WafflesSettings'),
        ('indexer', 902, 'Old Omgwtfnzbs', 'Omgwtfnzbs', 'OmgwtfnzbsSettings'),
        ('notification', 903, 'Old NMA', 'NotifyMyAndroid', 'NotifyMyAndroidSettings'),
        ('metadata', 904, 'Old MediaBrowser', 'MediaBrowserMetadata', 'MediaBrowserMetadataSettings');
";

/// Milestone 6d's settings writes, recorded from the real Lidarr
/// (`tests/fixtures/lidarr/golden-settings`).
#[tokio::test]
async fn lidarr_settings_goldens_match() {
    replay_music_goldens("golden-settings", Some(OBSOLETE_PROVIDERS)).await;
}

/// `golden-retag/setup.sh`'s eleven track files, linked to their tracks.
const RETAG_FILES: &str = "
    INSERT INTO track_files (id, album_id, path, size, quality, media_info, date_added, modified, indexer_flags) VALUES
        (50001, 1344, '/music/Franz Ferdinand/Remixes (2006)/01.flac', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50002, 1344, '/music/Franz Ferdinand/Remixes (2006)/02.flac', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50003, 1344, '/music/Franz Ferdinand/Remixes (2006)/03.mp3', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50004, 1344, '/music/Franz Ferdinand/Remixes (2006)/04.mp3', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50005, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/01.mp3', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50006, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/02.mp3', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50007, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/03.m4a', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50008, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/04.wv', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50009, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/05.wma', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50010, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/06.mp3', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0),
        (50011, 95, '/music/Franz Ferdinand/Franz Ferdinand (2004)/07.flac', 0, '{\"quality\":0}', '{}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z', 0);
    UPDATE tracks SET track_file_id = 50001 WHERE id = 229235;
    UPDATE tracks SET track_file_id = 50002 WHERE id = 229236;
    UPDATE tracks SET track_file_id = 50003 WHERE id = 229237;
    UPDATE tracks SET track_file_id = 50004 WHERE id = 229238;
    UPDATE tracks SET track_file_id = 50005 WHERE id = 16414;
    UPDATE tracks SET track_file_id = 50006 WHERE id = 16415;
    UPDATE tracks SET track_file_id = 50007 WHERE id = 16416;
    UPDATE tracks SET track_file_id = 50008 WHERE id = 16417;
    UPDATE tracks SET track_file_id = 50009 WHERE id = 16418;
    UPDATE tracks SET track_file_id = 50010 WHERE id = 16419;
    UPDATE tracks SET track_file_id = 50011 WHERE id = 16420;
";

/// Milestone 6d's tag writing (decision 5), recorded from the real Lidarr
/// (`tests/fixtures/lidarr/golden-retag`): the answers, then the files
/// Unarr wrote against those the original wrote, the padding aside.
#[tokio::test]
async fn lidarr_retag_goldens_match() {
    replay_music_goldens("golden-retag", Some(RETAG_FILES)).await;
}

/// Track files deleted by hand, one and in bulk
/// (`tests/fixtures/lidarr/golden-trackfile`, on golden-retag's files).
#[tokio::test]
async fn lidarr_trackfile_goldens_match() {
    replay_music_goldens("golden-trackfile", Some(RETAG_FILES)).await;
}

/// Drops, from a retag preview or a list of track files, the files of the
/// formats Unarr does not write yet.
fn retag_written_only(v: &mut Value) {
    if let Value::Array(items) = v {
        items.retain(|i| {
            i["path"]
                .as_str()
                .is_none_or(|p| unarr_core::music::tags::write::supports(Path::new(p)))
        });
    }
}

/// A FLAC file's metadata blocks but the padding, and its frames: what
/// two writers of the same tags agree on whatever room they leave.
fn without_padding(name: &str, bytes: &[u8]) -> Vec<u8> {
    if !name.ends_with(".flac") || !bytes.starts_with(b"fLaC") {
        return bytes.to_vec();
    }
    let mut out = b"fLaC".to_vec();
    let mut pos = 4;
    while pos + 4 <= bytes.len() {
        let kind = bytes[pos] & 0x7f;
        let last = bytes[pos] & 0x80 != 0;
        let len = u32::from_be_bytes([0, bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        if kind != 1 {
            out.push(kind);
            out.extend_from_slice(&bytes[pos + 1..(pos + 4 + len).min(bytes.len())]);
        }
        pos += 4 + len;
        if last {
            break;
        }
    }
    out.extend_from_slice(&bytes[pos.min(bytes.len())..]);
    out
}

/// The files Unarr wrote against those the original wrote: the same bytes,
/// the padding aside, for the formats Unarr writes.
fn compare_written(original: &Path, unarr: &Path) -> Vec<String> {
    let mut failures = Vec::new();
    for album in std::fs::read_dir(original).expect("written/").flatten() {
        for file in std::fs::read_dir(album.path())
            .expect("an album's files")
            .flatten()
        {
            let path = file.path();
            if !unarr_core::music::tags::write::supports(&path) {
                continue;
            }
            let name = format!(
                "{}/{}",
                album.file_name().to_string_lossy(),
                file.file_name().to_string_lossy()
            );
            let want = std::fs::read(&path).expect("the original's file");
            let Ok(got) = std::fs::read(unarr.join(&name)) else {
                failures.push(format!("written/{name}: Unarr has no such file"));
                continue;
            };
            if want == got {
                continue;
            }
            let (w, g) = (without_padding(&name, &want), without_padding(&name, &got));
            if w != g {
                let at = w
                    .iter()
                    .zip(&g)
                    .position(|(a, b)| a != b)
                    .unwrap_or(w.len().min(g.len()));
                failures.push(format!(
                    "written/{name}: Unarr's bytes differ from the original's at {at} (of {} and {}, padding aside)",
                    w.len(),
                    g.len()
                ));
            }
        }
    }
    failures
}

/// Replays a set of music goldens recorded on the fixture (with `setup`
/// run on the library first, as the recording's `setup.sh` changed the
/// copy) against the Rust mock, the files under a folder of its own.
/// The hub, stretch by stretch (a `sleep` ends one), as sets of keys:
/// what `signalr.json` recorded against what the replay heard.
fn compare_hub(
    golden_dir: &Path,
    goldens: &[Golden],
    stretches: &[std::collections::BTreeSet<String>],
) -> Vec<String> {
    let mut failures = Vec::new();
    let recorded: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(golden_dir.join("signalr.json")).expect("signalr.json"),
    )
    .expect("signalr.json");
    let mut stretch_of = std::collections::HashMap::new();
    let mut at = 0;
    for (index, g) in goldens.iter().enumerate() {
        if g.method == "sleep" {
            at += 1;
            continue;
        }
        let step = if g.name == "-" {
            format!("#{}", index + 1)
        } else {
            g.name.clone()
        };
        stretch_of.insert(step, at);
    }
    let mut wanted: Vec<std::collections::BTreeSet<String>> = vec![Default::default(); at + 1];
    for step in &recorded {
        let after = step["after"].as_str().unwrap_or("");
        let Some(&i) = stretch_of.get(after) else {
            failures.push(format!(
                "signalr.json names a step the list does not have: {after}"
            ));
            continue;
        };
        for m in step["messages"].as_array().into_iter().flatten() {
            if let Some(k) = import_hub_key(m) {
                wanted[i].insert(k);
            }
        }
    }
    for (i, want) in wanted.iter().enumerate() {
        let empty = Default::default();
        let got = stretches.get(i).unwrap_or(&empty);
        for k in want.difference(got) {
            failures.push(format!("hub, stretch {i}: the original sent, Unarr did not: {k}"));
        }
        for k in got.difference(want) {
            failures.push(format!("hub, stretch {i}: Unarr sent, the original did not: {k}"));
        }
    }
    failures
}

async fn replay_music_goldens(set: &str, setup: Option<&'static str>) {
    let golden_dir = fixture_dir().join(set);
    let root = std::env::temp_dir().join(format!("unarr-lidarr-{set}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let downloads = root.join("downloads");
    let music = root.join("music");
    std::fs::create_dir_all(&downloads).expect("downloads dir");
    std::fs::create_dir_all(&music).expect("music dir");
    std::fs::write(music.join(".unarr-fixture"), "").expect("the marker");
    let mappings: Vec<(String, &str)> = vec![
        (downloads.to_string_lossy().into_owned(), "/downloads"),
        (music.to_string_lossy().into_owned(), "/music"),
        // The data folder, which the recorder writes as `/config`.
        (root.join("appdata").to_string_lossy().into_owned(), "/config"),
    ];
    // The stand-in is process-wide: only the set that fingerprints sets
    // it, so that the sets can run side by side.
    let fingerprints = matches!(set, "golden-import" | "golden-manualimport" | "golden-clients");
    if fingerprints {
        // One stand-in for the sets that run side by side, never taken
        // away while one of them runs.
        let shared = std::env::temp_dir().join(format!("unarr-lidarr-fpcalc-{}", std::process::id()));
        std::fs::create_dir_all(&shared).expect("the stand-in's folder");
        let fpcalc = fpcalc_stand_in(&shared);
        unarr_core::music::fingerprint::set_fpcalc_path(Some(fpcalc));
    }
    let mock = unarr_mock::Mock::start_with(
        unarr_mock::fixtures_dir(),
        0,
        unarr_mock::MockDirs {
            downloads: Some(downloads.clone()),
            tv: None,
            movies: None,
            music: Some(music.clone()),
        },
    )
    .await
    .expect("a mock on a free port");
    let state = build_state(&root);
    state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
    if set == "golden-retag" || set == "golden-trackfile" {
        // `setup.sh`'s stand-in cover of Remixes.
        let covers = root.join("appdata/MediaCover/Albums/1344");
        std::fs::create_dir_all(&covers).expect("the covers' folder");
        std::fs::copy(
            fixture_dir().join("../metadata/artwork/poster.jpg"),
            covers.join("cover.jpg"),
        )
        .expect("the stand-in cover");
    }
    let music_text = music.to_string_lossy().into_owned();
    state
        .db()
        .call(move |conn| {
            if let Some(sql) = setup {
                conn.execute_batch(sql)?;
            }
            for table in ["root_folders", "artists", "track_files"] {
                conn.execute(
                    &format!("UPDATE {table} SET path = ?1 || substr(path, 7) WHERE path LIKE '/music%'"),
                    [&music_text],
                )?;
            }
            // What the start does (`unarrd`), after the copy was changed.
            unarr_api::routes::providers::remove_missing_implementations(conn, Personality::Lidarr)?;
            Ok(())
        })
        .await
        .expect("the library under the replay's folder");
    let goldens = load_goldens(&golden_dir);
    let start = goldens
        .iter()
        .filter_map(|g| g.recorded_at)
        .min()
        .expect("a recording time");
    state
        .db()
        .call(move |conn| {
            let ids: Vec<i64> = conn
                .prepare("SELECT id FROM scheduled_tasks")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            for id in ids {
                unarr_core::store::providers::set_scheduled_task_execution(conn, id, start, start)?;
            }
            Ok(())
        })
        .await
        .expect("freeze the scheduled tasks");
    state.set_now(Some(start));
    state.start_runtime().await.expect("the runtime");
    hold_scheduler(&state);
    hold_root_folder_watching(&state);
    let mut hub = state.hub().subscribe();
    let app = unarr_api::router(state.clone());
    let session = login_cookie(&app).await;
    let only: Vec<String> = std::env::var("UNARR_CONTRACT_ONLY")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let dump: Vec<String> = std::env::var("UNARR_CONTRACT_DUMP")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let mut ids = std::collections::HashMap::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    let mut stretches: Vec<std::collections::BTreeSet<String>> = vec![Default::default()];
    let heard = |hub: &mut tokio::sync::broadcast::Receiver<Value>,
                 stretches: &mut Vec<std::collections::BTreeSet<String>>| {
        while let Ok(m) = hub.try_recv() {
            let m = unmap_paths(&m, &mappings);
            if let Some(k) = import_hub_key(&m) {
                stretches.last_mut().unwrap().insert(k);
            }
        }
    };
    for g in &goldens {
        heard(&mut hub, &mut stretches);
        if g.method == "sleep" {
            let seconds: i64 = g.path.parse().expect("sleep seconds");
            state.set_now(Some(state.now() + chrono::Duration::seconds(seconds)));
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                state.commands().expect("the runtime").wait_idle(),
            )
            .await
            .expect("commands finish within a minute");
            // The relay reads what it tells the hub, so it can trail the
            // queue: the stretch ends once it has told all that came before.
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                state.commands().expect("the runtime").flush_events(),
            )
            .await
            .expect("the hub relay catches up within a minute");
            heard(&mut hub, &mut stretches);
            stretches.push(Default::default());
            continue;
        }
        state.set_now(g.recorded_at);
        let mut sent = g.clone();
        sent.path = substitute_ids(&g.path, &ids);
        if g.to_mock {
            let mut path = sent.path.clone();
            for (replay, recorded) in &mappings {
                path = path.replace(&format!("path={recorded}"), &format!("path={replay}"));
            }
            let (status, bytes) = mock.call(&g.method, &path, b"");
            if g.name == "-" {
                if !status.is_success() {
                    failures.push(format!("mock {} {path}: {status}", g.method));
                }
                continue;
            }
            if !only.is_empty() && !only.iter().any(|p| g.name.starts_with(p.as_str())) {
                continue;
            }
            checked += 1;
            let mut body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            body = unmap_paths(&body, &mappings);
            swap_mock_port(&mut body, mock.port(), RECORDED_MOCK_PORT);
            if dump.contains(&g.name) {
                eprintln!(
                    "--- {} (mock):\n{}",
                    g.name,
                    serde_json::to_string_pretty(&body).unwrap_or_default()
                );
            }
            let problems = compare(import_mode(&g.name), &g.body, &body);
            if !problems.is_empty() {
                failures.push(format!("{} (mock):\n    {}", g.name, problems.join("\n    ")));
            }
            continue;
        }
        if let Some(body) = &g.request_body {
            let mut json: Value = serde_json::from_str(&map_paths(body, &mappings)).expect("a JSON body");
            swap_mock_port(&mut json, RECORDED_MOCK_PORT, mock.port());
            sent.request_body = Some(json.to_string());
        }
        sent.path = map_paths(&sent.path, &mappings);
        let (status, body) = send(&app, &sent, &session).await;
        let mut body = unmap_paths(&body, &mappings);
        swap_mock_port(&mut body, mock.port(), RECORDED_MOCK_PORT);
        // The id Unarr answered, else the recording's, so that one
        // failure does not stop the replay of the steps after it.
        if let Some(id) = [&body, &g.body].into_iter().find_map(|b| {
            b.get("id")
                .or_else(|| b.get(0).and_then(|first| first.get("id")))
                .and_then(Value::as_i64)
        }) {
            ids.insert(g.name.clone(), id);
        }
        if dump.contains(&g.name) {
            eprintln!(
                "--- {} answered {status}:\n{}",
                g.name,
                serde_json::to_string_pretty(&body).unwrap_or_default()
            );
        }
        if !only.is_empty() && !only.iter().any(|p| g.name.starts_with(p.as_str())) {
            continue;
        }
        checked += 1;
        if status.as_u16() != g.status {
            failures.push(format!(
                "{}: status {} expected, {status} got: {}",
                g.name,
                g.status,
                short(&body)
            ));
            continue;
        }
        let mode = match set {
            "golden-settings" => settings_mode(&g.name),
            "golden-library" => library_mode(&g.name),
            "golden-clients" => clients_mode(&g.name),
            "golden-pending" => pending_mode(&g.name),
            _ => import_mode(&g.name),
        };
        let (mut want, mut body) = (g.body.clone(), body);
        if set == "golden-retag" {
            // The formats Unarr does not write yet are left out on both
            // sides.
            retag_written_only(&mut want);
            retag_written_only(&mut body);
        }
        if set == "golden-library" {
            // The covers a folder holds come in the folder's order, the
            // file system's.
            sort_images(&mut want);
            sort_images(&mut body);
        }
        let problems = compare(mode, &want, &body);
        if !problems.is_empty() {
            failures.push(format!(
                "{} ({} {}):\n    {}",
                g.name,
                g.method,
                g.path,
                problems.join("\n    ")
            ));
        }
    }
    heard(&mut hub, &mut stretches);
    if only.is_empty() {
        failures.extend(compare_hub(&golden_dir, &goldens, &stretches));
    }
    if set == "golden-retag" && only.is_empty() {
        failures.extend(compare_written(
            &golden_dir.join("written"),
            &music.join("Franz Ferdinand"),
        ));
    }
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
    assert!(checked > 0, "no goldens checked");
    assert!(
        failures.is_empty(),
        "{} of {checked} {set} goldens differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// What Prowlarr answered Lidarr in the recording (`prowlarr.test`), by
/// path, in order: a stand-in for Prowlarr's feeds when Unarr's Lidarr
/// tests an indexer Prowlarr sends it.
#[derive(Default)]
struct ProwlarrStandIn {
    answers: std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<(u16, String)>>>,
}

async fn prowlarr_stand_in(
    axum::extract::State(stand): axum::extract::State<std::sync::Arc<ProwlarrStandIn>>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let key = uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    let mut answers = stand.answers.lock().unwrap();
    let queue = answers.get_mut(&key);
    // The last answer of a path stays for a later ask of it.
    let found = match queue {
        Some(q) if q.len() > 1 => q.pop_front(),
        Some(q) => q.front().cloned(),
        None => None,
    };
    match found {
        Some((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            [("content-type", "application/rss+xml")],
            body,
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, format!("not recorded: {key}")).into_response(),
    }
}

/// Milestone 6d, second half (6b's third exit criterion): the original
/// Prowlarr synced its indexers into the real Lidarr
/// (`tests/fixtures/lidarr/golden-prowlarr-sync`, `make
/// golden-lidarr-prowlarr-sync`). Every request Prowlarr sent Lidarr is
/// sent to Unarr's Lidarr on the same fixture, in order, and answered as
/// the real one answered: the indexers read, deleted, updated (tested
/// against Prowlarr's feeds, played back from the recording) and the
/// application's test; then Lidarr holds the indexers the real one held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lidarr_prowlarr_sync_matches_the_original() {
    let dir = fixture_dir().join("golden-prowlarr-sync");
    let root = std::env::temp_dir().join(format!("unarr-lidarr-prowlarr-sync-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let read = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{name}.json"))).expect(name))
            .expect(name)
    };
    let sets = [
        "exchanges-sync",
        "exchanges-sync-again",
        "exchanges-sync-forced",
        "exchanges-test",
        "exchanges-indexer-add",
        "exchanges-indexer-delete",
    ];
    let stand = std::sync::Arc::new(ProwlarrStandIn::default());
    for set in sets {
        for e in read(set)["body"].as_array().into_iter().flatten() {
            if e["app"] == "prowlarr.test" {
                stand
                    .answers
                    .lock()
                    .unwrap()
                    .entry(e["path"].as_str().unwrap_or("").to_string())
                    .or_default()
                    .push_back((
                        e["status"].as_u64().unwrap_or(200) as u16,
                        e["response"].as_str().unwrap_or("").to_string(),
                    ));
            }
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let stand_url = format!("http://{}", listener.local_addr().unwrap());
    let stand_app = axum::Router::new()
        .fallback(prowlarr_stand_in)
        .with_state(stand.clone());
    tokio::spawn(async move { axum::serve(listener, stand_app).await.expect("serve") });
    const RECORDED: &str = "http://prowlarr.test:9696";
    let to_stand =
        |v: &Value| -> Value { serde_json::from_str(&v.to_string().replace(RECORDED, &stand_url)).unwrap() };
    let from_stand =
        |v: &Value| -> Value { serde_json::from_str(&v.to_string().replace(&stand_url, RECORDED)).unwrap() };

    let state = build_state(&root);
    let app = unarr_api::router(state.clone());
    let mut failures = Vec::new();
    let mut checked = 0;
    for set in sets {
        for (i, e) in read(set)["body"].as_array().into_iter().flatten().enumerate() {
            if e["app"] != "lidarr.test" {
                continue;
            }
            let g = Golden {
                name: format!("{set}#{i}"),
                method: e["method"].as_str().unwrap_or("GET").to_string(),
                to_mock: false,
                path: e["path"].as_str().unwrap_or("").to_string(),
                request_body: (!e["body"].is_null()).then(|| to_stand(&e["body"]).to_string()),
                status: e["status"].as_u64().unwrap_or(0) as u16,
                // The mock keeps a body it could not read as JSON as text.
                body: match &e["response"] {
                    Value::String(text) => serde_json::from_str(text).unwrap_or(e["response"].clone()),
                    other => other.clone(),
                },
                recorded_at: None,
            };
            let (status, body) = send(&app, &g, "").await;
            let body = from_stand(&body);
            checked += 1;
            if status.as_u16() != g.status {
                failures.push(format!(
                    "{} {} {}: status {} expected, {status} got: {}",
                    g.name,
                    g.method,
                    g.path,
                    g.status,
                    short(&body)
                ));
                continue;
            }
            // A missing indexer's exception names the original's stack.
            let problems = compare(Mode::Exact(&["description"]), &g.body, &body);
            if !problems.is_empty() {
                failures.push(format!(
                    "{} {} {}:\n    {}",
                    g.name,
                    g.method,
                    g.path,
                    problems.join("\n    ")
                ));
            }
        }
    }
    // What Lidarr holds after the sync and the indexer's add and delete.
    let g = Golden {
        name: "indexers-after".into(),
        method: "GET".into(),
        to_mock: false,
        path: "/api/v1/indexer".into(),
        request_body: None,
        status: 200,
        body: Value::Null,
        recorded_at: None,
    };
    let (_, got) = send(&app, &g, "").await;
    let problems = compare(
        Mode::Exact(&[]),
        &read("lidarr-indexers-after")["body"],
        &from_stand(&got),
    );
    if !problems.is_empty() {
        failures.push(format!("the indexers after:\n    {}", problems.join("\n    ")));
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(checked > 0, "no exchange replayed");
    assert!(
        failures.is_empty(),
        "{} of {checked} exchanges differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
