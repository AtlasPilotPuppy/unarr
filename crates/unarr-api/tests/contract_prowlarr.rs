//! Contract tests of the Prowlarr personality: replay the requests recorded
//! from the real Prowlarr 3.1.0 (`tests/fixtures/prowlarr/golden/`) against
//! Unarr on the imported fixture and compare status and JSON body.
//!
//! The comparison modes are those of the Sonarr and Radarr replays
//! (`tests/common`). The indexer definitions are the pinned copy `make ui`
//! leaves in `crates/unarr-core/definitions/prowlarr`, which the
//! recording's original read from its `Definitions` folder.
//!
//! From milestone 5b the replay searches and grabs: the Rust mock answers
//! on the recording's port, 18989, for the fixture's Newznab and Torznab
//! hosts (the recording reached them through the Python mock as its proxy)
//! and as the two download clients, which `golden/setup.sql` points at it
//! in both copies of the database. The links the original protected with
//! a random IV are compared once read back.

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

/// Goldens recorded and not implemented yet, taken out of this list as the
/// work lands.
const PENDING: &[&str] = &[];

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
        "noauth-initialize-json" | "noauth-ui-root" | "noauth-login" => Mode::Html,
        // A refused query: the trace id is the request's.
        "history-successful-invalid"
        | "history-event-type-name"
        | "history-indexer-ids-invalid"
        | "history-since-event-undefined"
        | "history-indexer-limit-invalid" => Mode::Exact(&["traceId"]),
        // The original's exception names its stack.
        n if n.ends_with("-404") => Mode::Exact(&["description"]),
        // The scheduled tasks' clocks are the recording's start.
        "system-task" | "system-task-1" | "system-task-7" | "signalr-negotiate" => Mode::Shape,
        // Each program logs its own lines.
        "log" => Mode::ShapeWithout(&["exception", "exceptionType"]),
        "update" => Mode::InstalledUpdate,
        // Prowlarr builds `contentsUrl` from a route that no longer exists
        // (`/api/v1//prowlarr.txt`), as Radarr does.
        "log-file" => Mode::Multiset(&["lastWriteTime", "contentsUrl", "id"]),
        // The original lists the definitions in the order its folder reads
        // them (`DirectoryInfo.GetFiles`), which no other folder repeats.
        "indexer-schema" => Mode::Multiset(&[]),
        // The searches' rows: their clock, their ids and their timings.
        "history-after-5b" | "history-after-5c" | "engine-history" => {
            Mode::Multiset(&["id", "date", "elapsedTime"])
        }
        n if n.starts_with("native-") && n.ends_with("-history") => {
            Mode::Multiset(&["id", "date", "elapsedTime"])
        }
        "history-indexer-after-5b" => Mode::Exact(&["id", "date", "elapsedTime"]),
        // Response times are the machine's.
        "indexerstats-after-5b" | "indexerstats-after-5c" => {
            Mode::Exact(&["averageResponseTime", "averageGrabResponseTime"])
        }
        // A release's age is counted to the millisecond.
        n if n.starts_with("search") || n.starts_with("engine-search") || n.starts_with("native-search") => {
            Mode::Exact(&["ageHours", "ageMinutes", "description", "traceId"])
        }
        n if n.starts_with("download-") => Mode::Exact(&["description"]),
        // The commands' clocks, ids and progress are the run's.
        n if n.starts_with("command-") => Mode::Exact(&[
            "id",
            "queued",
            "started",
            "ended",
            "duration",
            "stateChangeTime",
            "status",
            "lastExecutionTime",
            "lastStartTime",
        ]),
        "served-unreachable" => Mode::Exact(&["description"]),
        // 5e's writes: the indexers' clock, a test message's local time
        // and an error worded by each runtime.
        "indexer-create-cardigann" | "indexer-create-warning-forced" | "indexer-cardigann-after" => {
            Mode::Exact(&["added"])
        }
        "notifications-sent" => Mode::Exact(&["content"]),
        "indexerproxy-test-socks5" => Mode::Exact(&["errorMessage"]),
        // When the indexer was added.
        "indexer-add"
        | "indexer-update"
        | "indexer-after-writes"
        | "indexer-list-after-writes"
        | "indexer-bulk" => Mode::Exact(&["added"]),
        _ => Mode::Exact(&[]),
    }
}

/// The fixture's `DownloadProtectionKey`.
const PROTECTION_KEY: &str = "f94597e223cd40ab8f8ab5a9665eb541";

/// A body as it can be compared: each protected link read back (the
/// original drew a random IV), and the lists whose order or clock the
/// original does not fix taken apart.
fn readable(name: &str, body: &Value) -> Value {
    let mut body = unprotect(body);
    // The sites whose dates are relative ("2 hours ago") give each run
    // its own dates.
    if RELATIVE_DATES.iter().any(|s| name.contains(s)) {
        body = blank_relative_dates(&body);
    }
    // A back-off ends at the run's clock.
    if let Value::String(text) = &body {
        if let Some((head, rest)) = text.split_once("is disabled till ") {
            if let Some((_, tail)) = rest.split_once(" due to") {
                body = Value::String(format!("{head}is disabled till <time> due to{tail}"));
            }
        }
    }
    match name {
        // Concurrent searches write their rows in any order, with their
        // own clocks and ids.
        "history-after-5b" | "history-after-5c" | "engine-history" => body["records"].clone(),
        n if n.starts_with("native-") && n.ends_with("-history") => body["records"].clone(),
        // The indexer proxies' check: FlareSolverr is milestone 5c's,
        // the other proxies 5e's. The original's FlareSolverr proxy, on
        // the LAN, fails it.
        n if n.starts_with("health") => Value::Array(
            body.as_array()
                .map(|checks| {
                    checks
                        .iter()
                        .filter(|c| c["source"] != "IndexerProxyStatusCheck")
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
        ),
        _ => body,
    }
}

/// The goldens of the trackers whose pages give relative dates.
const RELATIVE_DATES: &[&str] = &[
    "-lime",
    "-pretome",
    "-pixelhd",
    "-iptorrents",
    "-torrentdownload",
    "-kickass",
    "-eztv",
    "-ilcorsaroblu",
    // UniOtaku dates each release a minute before the one above, from the
    // clock (milestone 5d).
    "-uniotaku",
    "search-cardigann",
    "history-after-5c",
    "engine-form",
    "engine-search",
    "engine-history",
];

fn blank_relative_dates(v: &Value) -> Value {
    match v {
        Value::String(s) if s.contains("<pubDate>") => {
            let mut out = String::with_capacity(s.len());
            let mut rest = s.as_str();
            while let Some(at) = rest.find("<pubDate>") {
                out.push_str(&rest[..at]);
                out.push_str("<pubDate />");
                rest = rest[at..].split_once("</pubDate>").map_or("", |(_, r)| r);
            }
            out.push_str(rest);
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(blank_relative_dates).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| match k.as_str() {
                    "publishDate" | "age" | "publishedDate" => (k.clone(), Value::Null),
                    _ => (k.clone(), blank_relative_dates(v)),
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn unprotect(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(unprotect_text(s)),
        Value::Array(a) => Value::Array(a.iter().map(unprotect).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), unprotect(v))).collect()),
        other => other.clone(),
    }
}

/// Every `link=<protected>` of a text, the link read back.
fn unprotect_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("link=") {
        let start = at + "link=".len();
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail.find(['&', '"', '<', ' ']).unwrap_or(tail.len());
        let token = &tail[..end];
        match unarr_core::prowlarr::protection::normal_link(PROTECTION_KEY, token).filter(|l| !l.is_empty()) {
            Some(plain) => out.push_str(&format!("<{plain}>")),
            None => out.push_str(token),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/prowlarr")
}

/// The suites of goldens, each replayed on a copy of its own: the main
/// list, the engine's (5c), and one per family of native indexers (5d,
/// each folder of `natives/` with a `setup.sql`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Suite {
    Main,
    Engine,
    Natives(String),
    /// The remaining writes of 5e (`writes/`).
    Writes,
}

impl Suite {
    fn name(&self) -> String {
        match self {
            Suite::Main => "main".into(),
            Suite::Engine => "engine".into(),
            Suite::Natives(group) => format!("natives-{group}"),
            Suite::Writes => "writes".into(),
        }
    }

    fn goldens(&self) -> PathBuf {
        match self {
            Suite::Main => fixture_dir().join("golden"),
            Suite::Engine => fixture_dir().join("engine/golden"),
            Suite::Natives(group) => fixture_dir().join("natives").join(group).join("golden"),
            Suite::Writes => fixture_dir().join("writes/golden"),
        }
    }

    fn all() -> Vec<Suite> {
        let mut groups: Vec<String> = std::fs::read_dir(fixture_dir().join("natives"))
            .map(|d| {
                d.flatten()
                    .filter(|e| e.path().join("setup.sql").is_file())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        groups.sort();
        let mut out = vec![Suite::Main, Suite::Engine, Suite::Writes];
        out.extend(groups.into_iter().map(Suite::Natives));
        out
    }
}

fn build_state(root: &Path, suite: &Suite) -> AppState {
    let dir = fixture_dir();
    let db = Db::open_in_memory_for(Personality::Prowlarr).expect("in-memory db");
    // The copy the recording ran on: the download clients at the mock.
    std::fs::create_dir_all(root).expect("test folder");
    let copy = root.join("prowlarr.db");
    std::fs::copy(dir.join("prowlarr.db"), &copy).expect("fixture copy");
    let setup = std::fs::read_to_string(dir.join("golden/setup.sql")).expect("golden/setup.sql");
    rusqlite::Connection::open(&copy)
        .and_then(|c| c.execute_batch(&setup))
        .expect("setup.sql applied");
    // A natives suite: the indexers of its family.
    if let Suite::Natives(group) = suite {
        let path = dir.join("natives").join(group).join("setup.sql");
        let setup = std::fs::read_to_string(&path).expect("the family's setup.sql");
        rusqlite::Connection::open(&copy)
            .and_then(|c| c.execute_batch(&setup))
            .expect("the family's setup.sql applied");
    }
    // The writes suite: the applications disabled.
    if *suite == Suite::Writes {
        let setup = std::fs::read_to_string(dir.join("writes/setup.sql")).expect("writes/setup.sql");
        rusqlite::Connection::open(&copy)
            .and_then(|c| c.execute_batch(&setup))
            .expect("writes/setup.sql applied");
    }
    // The engine suite: its indexers, its definitions in Custom.
    if *suite == Suite::Engine {
        let setup = std::fs::read_to_string(dir.join("engine/setup.sql")).expect("engine/setup.sql");
        rusqlite::Connection::open(&copy)
            .and_then(|c| c.execute_batch(&setup))
            .expect("engine/setup.sql applied");
        let custom = root.join("appdata/Definitions/Custom");
        std::fs::create_dir_all(&custom).expect("Definitions/Custom");
        for e in std::fs::read_dir(dir.join("engine/definitions"))
            .expect("engine/definitions")
            .flatten()
        {
            std::fs::copy(e.path(), custom.join(e.file_name())).expect("a definition copied");
        }
    }
    unarr_import::prowlarr::import(&copy, &db).expect("import fixture");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Prowlarr.default_port())
        .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Prowlarr);
    let app_data = root.join("appdata");
    let logs_dir = app_data.join("logs");
    std::fs::create_dir_all(&logs_dir).expect("app data");
    std::fs::write(logs_dir.join("prowlarr.txt"), "").expect("log file");
    let runtime = RuntimeInfo::detect(app_data);
    let logs = LogBuffer::new();
    logs.push("info", "unarr", "contract test".into(), None);
    AppState::new(Personality::Prowlarr, db, settings, runtime, logs)
}

async fn send(app: &axum::Router, g: &Golden, session: &str) -> (StatusCode, Value) {
    // As the recorder reached the original: its address and port, from
    // the loopback, and the user agent of the Python that recorded the
    // goldens (the workflow's record job), which the commands keep as
    // their clientUserAgent.
    let mut req = Request::builder().method(g.method.as_str()).uri(&g.path);
    if !g.name.starts_with("noauth") && !g.name.starts_with("session") {
        req = req
            .header("host", "127.0.0.1:9696")
            .header("user-agent", "Python-urllib/3.12")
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
    // The recorder (urllib) follows redirects within the application, once;
    // one away from it is kept as its location.
    if response.status().is_redirection() {
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if let Some(away) = location.as_deref().filter(|l| !l.starts_with('/')) {
            return (response.status(), serde_json::json!({ "location": away }));
        }
        if let Some(location) = location {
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
        serde_json::from_slice(&bytes).unwrap_or_else(|_| match std::str::from_utf8(&bytes) {
            Ok(text) => Value::String(text.to_string()),
            Err(_) => {
                use base64::Engine;
                serde_json::json!({ "base64": base64::engine::general_purpose::STANDARD.encode(&bytes) })
            }
        })
    };
    (status, body)
}

#[tokio::test]
async fn prowlarr_golden_responses_match() {
    // The main list, then the engine and natives suites, each on a copy
    // of its own; one after the other, as all need the mock's port.
    let mut failures = Vec::new();
    let mut checked = 0;
    // `UNARR_CONTRACT_SUITES=natives-gazelle,...` replays those suites alone.
    let chosen: Vec<String> = std::env::var("UNARR_CONTRACT_SUITES")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    for suite in Suite::all() {
        if !chosen.is_empty() && !chosen.contains(&suite.name()) {
            continue;
        }
        let (more, count) = replay(&suite).await;
        failures.extend(more);
        checked += count;
    }
    assert!(
        failures.is_empty(),
        "{} of {checked} Prowlarr goldens differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The hub's messages about what a write changed, as `name action id`:
/// the commands, the health checks, the tasks and the version follow the
/// clocks and the background work of each program, and are left out.
const HUB_NAMES: &[&str] = &[
    "tag",
    "indexer",
    "indexerproxy",
    "applications",
    "appprofile",
    "downloadclient",
    "notification",
    "customfilter",
];

fn hub_line(message: &Value) -> Option<String> {
    let name = message["name"].as_str()?;
    if !HUB_NAMES.contains(&name) {
        return None;
    }
    let body = &message["body"];
    let mut line = format!("{name} {}", body["action"].as_str().unwrap_or("?"));
    if let Some(id) = body["resource"]["id"].as_i64() {
        line.push_str(&format!(" id={id}"));
    }
    Some(line)
}

/// What the original's hub said after the request that follows `name` in
/// the list.
fn original_hub_next(
    hub: &std::collections::HashMap<String, Vec<String>>,
    goldens: &[Golden],
    name: &str,
) -> Vec<String> {
    let at = goldens.iter().position(|g| g.name == name);
    at.and_then(|i| {
        goldens[i + 1..]
            .iter()
            .find(|g| g.method != "sleep" && !g.to_mock)
    })
    .and_then(|g| hub.get(&g.name).cloned())
    .unwrap_or_default()
}

/// What the original's hub said after each request (`signalr.json`).
fn recorded_hub(dir: &Path) -> std::collections::HashMap<String, Vec<String>> {
    let mut out = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(dir.join("signalr.json")) else {
        return out;
    };
    let steps: Vec<Value> = serde_json::from_str(&text).expect("signalr.json");
    for step in steps {
        let lines: Vec<String> = step["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(hub_line)
            .collect();
        out.entry(step["after"].as_str().unwrap_or("").to_string())
            .or_insert_with(Vec::new)
            .extend(lines);
    }
    out
}

async fn replay(suite: &Suite) -> (Vec<String>, usize) {
    let root = std::env::temp_dir().join(format!(
        "unarr-prowlarr-contract-{}-{}",
        std::process::id(),
        suite.name()
    ));
    let state = build_state(&root, suite);
    let goldens = load_goldens(&suite.goldens());
    // The recorder marks every scheduled task as just run before it starts
    // (scripts/prowlarr-fixture.sh), so that nothing scheduled runs while
    // it records; the replay starts the same way.
    if let Some(start) = goldens.iter().filter_map(|g| g.recorded_at).min() {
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
    }
    state.start_runtime().await.expect("the runtime");
    hold_scheduler(&state);
    // The recording's port; a natives suite, which reaches no download
    // client, can take another (`UNARR_CONTRACT_MOCK_PORT`), so that two
    // replays run side by side.
    let port = match suite {
        Suite::Natives(_) => std::env::var("UNARR_CONTRACT_MOCK_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(18989),
        _ => 18989,
    };
    // The previous suite's mock is aborted, not yet dropped: its port comes
    // free once the runtime has run the abort, a few turns later.
    let mut attempt = 0;
    let mock = loop {
        match unarr_mock::Mock::start(unarr_mock::fixtures_dir(), port).await {
            Ok(m) => break m,
            Err(e) if attempt < 50 => {
                attempt += 1;
                tracing::debug!("mock port busy ({e}), retrying");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(e) => panic!(
                "the mock's port free for the mock indexers (stop a stale scripts/mock-servarr.py): {e}"
            ),
        }
    };
    state.prowlarr().set_upstream(Some(mock.url()));
    state.prowlarr().set_rate_limit(std::time::Duration::ZERO);
    let app = unarr_api::router(state.clone());
    let session = login_cookie(&app).await;
    let mut hub = state.hub().subscribe();
    let original_hub = recorded_hub(&suite.goldens());
    let mut unmatched_hub: Vec<String> = Vec::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    let mut ids = std::collections::HashMap::new();
    // `UNARR_CONTRACT_ONLY=prefix,prefix` replays part of the list.
    let only: Vec<String> = std::env::var("UNARR_CONTRACT_ONLY")
        .map(|v| v.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    for g in &goldens {
        if g.method == "sleep" {
            // The recording's clock moved on while the original's background
            // work ran; the replay waits for Unarr's on the same clock.
            let seconds: i64 = g.path.parse().expect("sleep seconds");
            let now = state.now() + chrono::Duration::seconds(seconds);
            state.set_now(Some(now));
            tokio::time::timeout(
                std::time::Duration::from_secs(60),
                state.commands().expect("the runtime").wait_idle(),
            )
            .await
            .expect("commands finish within a minute");
            continue;
        }
        if g.to_mock {
            // A control call or a read of what the mock's notification
            // targets received.
            let body = g.request_body.as_deref().unwrap_or("").as_bytes();
            let path = substitute_ids(&g.path, &ids);
            let (status, bytes) = mock.call(&g.method, &path, body);
            if g.name == "-" {
                continue;
            }
            checked += 1;
            let got: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if status.as_u16() != g.status {
                failures.push(format!("{}: status {} expected, {status} got", g.name, g.status));
                continue;
            }
            let problems = compare(mode(&g.name), &g.body, &got);
            if !problems.is_empty() {
                failures.push(format!(
                    "{} (mock {}):\n    {}",
                    g.name,
                    g.path,
                    problems.join("\n    ")
                ));
            }
            continue;
        }
        if PENDING.contains(&g.name.as_str()) && std::env::var_os("UNARR_CONTRACT_ALL").is_none() {
            continue;
        }
        if !only.is_empty() && !only.iter().any(|p| g.name.starts_with(p.as_str())) {
            continue;
        }
        checked += 1;
        state.set_now(g.recorded_at);
        // A path or a body names the id an earlier answer carried.
        let mut sent = g.clone();
        sent.path = substitute_ids(&g.path, &ids);
        sent.request_body = g.request_body.as_ref().map(|body| {
            ids.iter().fold(body.clone(), |body, (name, id)| {
                body.replace(&format!("\"{{id:{name}}}\""), &id.to_string())
            })
        });
        // What the hub said before this request belongs to the ones before.
        while let Ok(Ok(_)) = tokio::time::timeout(std::time::Duration::from_millis(1), hub.recv()).await {}
        let (status, body) = send(&app, &sent, &session).await;
        let mut said = Vec::new();
        while let Ok(Ok(message)) =
            tokio::time::timeout(std::time::Duration::from_millis(50), hub.recv()).await
        {
            said.extend(hub_line(&message));
        }
        let mut want = original_hub.get(&g.name).cloned().unwrap_or_default();
        // The original's hub may deliver a message one request late (its
        // relay runs on a thread of its own): what Unarr said one step
        // before and the original did not, may be found here.
        let late: Vec<String> = std::mem::take(&mut unmatched_hub);
        want.retain(|line| !late.contains(line) || said.contains(line));
        want.sort();
        said.sort();
        let mut next_unmatched = said.clone();
        next_unmatched.retain(|l| !want.contains(l));
        let mut said_now = said.clone();
        said_now
            .retain(|l| want.contains(l) || !original_hub_next(&original_hub, &goldens, &g.name).contains(l));
        let said = said_now;
        unmatched_hub = next_unmatched;
        if want != said && (only.is_empty() || only.iter().any(|p| g.name.starts_with(p.as_str()))) {
            failures.push(format!(
                "{}: the hub said\n    the original: {want:?}\n    Unarr:        {said:?}",
                g.name
            ));
        }
        let answered = body
            .get("id")
            .or_else(|| body.get(0).and_then(|first| first.get("id")));
        if let Some(id) = answered.and_then(Value::as_i64) {
            ids.insert(g.name.clone(), id);
        }
        // `UNARR_CONTRACT_DUMP=name,name` prints what Unarr answered.
        if std::env::var("UNARR_CONTRACT_DUMP")
            .map(|v| v.split(',').any(|n| n == g.name))
            .unwrap_or(false)
        {
            eprintln!(
                "--- {} answered {status}:\n{}",
                g.name,
                serde_json::to_string_pretty(&body).unwrap_or_default()
            );
        }
        if status.as_u16() != g.status {
            failures.push(format!(
                "{}: status {} expected, {} got",
                g.name, g.status, status
            ));
            continue;
        }
        let problems = compare(
            mode(&g.name),
            &readable(&g.name, &g.body),
            &readable(&g.name, &body),
        );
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
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
    (failures, checked)
}
