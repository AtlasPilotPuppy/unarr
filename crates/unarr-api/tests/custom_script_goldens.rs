//! What a *Custom Script* is started with, against the four originals
//! (issue #205): the lists `golden-script` and `golden-script-health` of
//! `tests/fixtures/<app>`, recorded from the real applications by `make
//! golden-script`, replayed on the imported fixture with the same script
//! (`tests/fixtures/custom-script`). Every run is compared whole: which
//! events start the script, in what order, the names of the variables as
//! the script receives them, and their values.
//!
//! The answers to *Test* are compared too; those of the other requests,
//! which the contract tests compare, by their status alone.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::commands::{CommandBody, CommandPriority, CommandTrigger};
use unarr_core::{Db, Personality};

mod common;
use common::*;

const API_KEY: &str = "0123456789abcdef0123456789abcdef";
/// The port of the mock in the recordings.
const RECORDED_MOCK_PORT: u16 = 18989;

/// The answers to *Test* that are Unarr's own on purpose (`docs/DESIGN.md`,
/// section 21.22), with what they are: a path that is empty or relative is
/// a mistake of the request, where the originals fail; and a script without
/// its interpreter is told so.
const OWN_ANSWERS: &[(&str, u16, &str)] = &[
    ("script-test-empty", 400, "Invalid Path"),
    ("script-test-relative", 400, "Invalid Path"),
    (
        "script-test-no-interpreter",
        400,
        "it needs '/no/such/interpreter', which is not there",
    ),
];

fn fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// The originals probe with the ffprobe they ship, which `make ui` leaves
/// under `.cache`: the same one when it is there and runs.
fn use_bundled_ffprobe() {
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/sonarr/Sonarr/ffprobe");
    let runs = std::process::Command::new(&bundled)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if runs && std::env::var_os("UNARR_FFPROBE").is_none() {
        unarr_core::mediafiles::mediainfo::set_ffprobe_path(Some(bundled));
    }
}

/// The fixture as the recording's `setup.sh` left the original's copy,
/// imported, with the library under `library` and the providers at `port`.
fn build_state(
    app: Personality,
    name: &str,
    list: &Path,
    app_data: &Path,
    (library, recorded): (&Path, &'static str),
    port: u16,
) -> AppState {
    let dir = fixture_dir(name);
    let logs_dir = app_data.join("logs");
    std::fs::create_dir_all(&logs_dir).expect("app data");
    std::fs::write(logs_dir.join(format!("{name}.txt")), "").expect("log file");
    let copy = app_data.join("original.db");
    std::fs::copy(dir.join(format!("{name}.db")), &copy).expect("fixture copy");
    if app == Personality::Prowlarr {
        // What its fixture script does before the list's own setup.
        let sql = std::fs::read_to_string(dir.join("golden/setup.sql")).expect("golden/setup.sql");
        rusqlite::Connection::open(&copy)
            .and_then(|c| c.execute_batch(&sql))
            .expect("golden/setup.sql applied");
    }
    let done = std::process::Command::new("bash")
        .arg(fixture_dir("custom-script/setup.sh"))
        .arg(app_data)
        .arg("original.db")
        .env("GOLDEN_REQUESTS", list.join("requests.txt"))
        .status()
        .expect("bash");
    assert!(done.success(), "setup.sh: {done}");

    let db = Db::open_in_memory_for(app).expect("in-memory db");
    match app {
        Personality::Sonarr => unarr_import::sonarr::import(&copy, &db),
        Personality::Radarr => unarr_import::radarr::import(&copy, &db),
        Personality::Lidarr => unarr_import::lidarr::import(&copy, &db),
        Personality::Prowlarr => unarr_import::prowlarr::import(&copy, &db),
    }
    .expect("import fixture");
    let library = library.to_string_lossy().into_owned();
    db.call_blocking(move |conn| {
        // What the start does (`unarrd`).
        if app == Personality::Lidarr {
            unarr_core::music::defaults::ensure(conn)?;
        }
        unarr_api::routes::providers::remove_missing_implementations(conn, app)?;
        if app == Personality::Radarr {
            unarr_api::routes::metadata_writes::insert_missing_consumers(conn, app)?;
        }
        let paths: &[(&str, &str)] = match app {
            Personality::Sonarr => &[("root_folders", "path"), ("series", "path")],
            Personality::Radarr => &[
                ("root_folders", "path"),
                ("movies", "path"),
                ("collections", "root_folder_path"),
            ],
            Personality::Lidarr => &[
                ("root_folders", "path"),
                ("artists", "path"),
                ("track_files", "path"),
            ],
            Personality::Prowlarr => &[],
        };
        for (table, column) in paths {
            conn.execute(
                &format!(
                    "UPDATE {table} SET {column} = ?1 || substr({column}, length(?2) + 1)
                      WHERE {column} = ?2 OR {column} LIKE ?2 || '/%'"
                ),
                [library.as_str(), recorded],
            )?;
        }
        // The import list's root folder names the same path.
        conn.execute(
            "UPDATE providers SET settings = replace(settings, '\"' || ?1 || '\"', '\"' || ?2 || '\"'),
                attributes = replace(attributes, '\"' || ?1 || '\"', '\"' || ?2 || '\"')",
            [recorded, library.as_str()],
        )?;
        conn.execute(
            "UPDATE providers SET settings = replace(replace(settings, ':' || ?1, ':' || ?2), '\"port\": ' || ?1, '\"port\": ' || ?2)",
            [RECORDED_MOCK_PORT.to_string(), port.to_string()],
        )?;
        Ok(())
    })
    .expect("the copy as the start leaves it");
    let host =
        unarr_import::config_xml::read(&dir.join("config.xml"), app.default_port()).expect("config.xml");
    let mut runtime = RuntimeInfo::detect(app_data.to_path_buf());
    runtime.media_cover_dir = app_data.join("MediaCover");
    let logs = LogBuffer::new();
    AppState::new(app, db, Settings::from_host_config(host, app), runtime, logs)
}

async fn send(app: &axum::Router, g: &Golden) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(g.method.as_str())
        .uri(&g.path)
        // As the recorder reached the original.
        .header("host", "127.0.0.1:9696")
        .header("user-agent", "Python-urllib/3.12")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))));
    if !g.path.contains("apikey=") {
        req = req.header("X-Api-Key", API_KEY);
    }
    let body = g.request_body.clone().map_or(Body::empty(), Body::from);
    let request = req.header("content-type", "application/json").body(body).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A variable's value as the recorder keeps it (`without_moment` in
/// `scripts/record-golden.py`): a date of the time the events happened as
/// its format, an id made up for the run as `<new id>`.
fn without_moment(value: &str, times: &[(DateTime<Utc>, DateTime<Utc>)]) -> String {
    use std::sync::LazyLock;
    static MOMENTS: LazyLock<[(fancy_regex::Regex, &str, &str); 2]> = LazyLock::new(|| {
        [
            (
                fancy_regex::Regex::new(r"\b\d\d/\d\d/\d{4} \d\d:\d\d:\d\d\b").unwrap(),
                "%m/%d/%Y %H:%M:%S",
                "<now MM/dd/yyyy HH:mm:ss>",
            ),
            (
                fancy_regex::Regex::new(r"\b\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ").unwrap(),
                "%Y-%m-%dT%H:%M:%SZ",
                "<now yyyy-MM-ddTHH:mm:ssZ>",
            ),
        ]
    });
    if value.len() == 32
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        return "<new id>".into();
    }
    let mut value = value.to_string();
    for (pattern, form, name) in MOMENTS.iter() {
        value = pattern
            .replace_all(&value, |found: &fancy_regex::Captures<str>| {
                let now = chrono::NaiveDateTime::parse_from_str(&found[0], form).is_ok_and(|at| {
                    times
                        .iter()
                        .any(|(from, to)| (*from..=*to).contains(&at.and_utc()))
                });
                if now {
                    name.to_string()
                } else {
                    found[0].to_string()
                }
            })
            .into_owned();
    }
    value
}

/// The environments the script wrote since the last time, oldest first.
/// The commands have ended by now, so the script of each of their events
/// has too; `expected` of them are waited for a little all the same.
async fn script_runs(runs: &Path, expected: usize, times: &[(DateTime<Utc>, DateTime<Utc>)]) -> Value {
    let written = || -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(runs)
            .expect("the runs' folder")
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        files
    };
    for _ in 0..50 {
        if written().len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let runs = written().into_iter().map(|path| {
        let text = std::fs::read_to_string(&path).expect("a run");
        std::fs::remove_file(&path).expect("a run removed");
        let mut run: Value = serde_json::from_str(&text).expect("a run's variables");
        for value in run.as_object_mut().expect("an object").values_mut() {
            *value = Value::String(without_moment(value.as_str().expect("a text"), times));
        }
        run
    });
    Value::Array(runs.collect())
}

/// What Unarr says otherwise on purpose (`docs/DESIGN.md`, section 21.22).
fn with_own_values(want: &Value, got: &Value) -> Value {
    let mut want = want.clone();
    // The id of a file whose tags an import writes: Lidarr has not stored
    // it yet and gives 0.
    let id = "lidarr_trackfile_id";
    if event(&want) == "TrackRetag" && want[id] == "0" && got[id] != "0" {
        want[id] = got[id].clone();
    }
    // Radarr 7 lost this text of its health check, and gives its key.
    for message in ["radarr_health_issue_message", "radarr_health_restored_message"] {
        if want[message] == "DownloadClientStatusCheckAllClientMessage" {
            want[message] = "All download clients are unavailable due to failures".into();
        }
    }
    want
}

/// The event of a run, to name it in a difference.
fn event(run: &Value) -> &str {
    run.as_object()
        .and_then(|vars| vars.iter().find(|(k, _)| k.ends_with("_eventtype")))
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("?")
}

async fn replay(app: Personality, name: &'static str, library: &'static str, list: &'static str) {
    let golden_dir = fixture_dir(name).join(list);
    let root = std::env::temp_dir().join(format!("unarr-{name}-{list}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let app_data = root.join("appdata");
    let downloads = root.join("downloads");
    let media = root.join("media");
    for dir in [&downloads, &media] {
        std::fs::create_dir_all(dir).expect("a folder");
        // The recording's folders hold the marker of the script that made
        // them, so none is empty.
        std::fs::write(dir.join(".unarr-fixture"), "").expect("the marker");
    }
    let mappings: Vec<(String, &str)> = vec![
        (downloads.to_string_lossy().into_owned(), "/downloads"),
        (media.to_string_lossy().into_owned(), library),
        (app_data.to_string_lossy().into_owned(), "/config"),
    ];
    use_bundled_ffprobe();
    if app == Personality::Lidarr {
        unarr_core::music::fingerprint::set_fpcalc_path(Some(fpcalc_stand_in(&root)));
    }
    let of = |p: Personality| (app == p).then(|| media.clone());
    // The links Prowlarr's downloads carry are encrypted, the recording's
    // port with them.
    let port = if app == Personality::Prowlarr && list == "golden-script" {
        RECORDED_MOCK_PORT
    } else {
        0
    };
    let mock = unarr_mock::Mock::start_with(
        unarr_mock::fixtures_dir(),
        port,
        unarr_mock::MockDirs {
            downloads: Some(downloads.clone()),
            tv: of(Personality::Sonarr),
            movies: of(Personality::Radarr),
            music: of(Personality::Lidarr),
        },
    )
    .await
    .expect("the mock's port free (stop a stale scripts/mock-servarr.py)");
    let port = mock.port().to_string();
    let state = build_state(app, name, &golden_dir, &app_data, (&media, library), mock.port());
    state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
    if app == Personality::Prowlarr {
        state.prowlarr().set_upstream(Some(mock.url()));
        state.prowlarr().set_rate_limit(Duration::ZERO);
    }
    let goldens = load_goldens(&golden_dir);
    let times: Vec<DateTime<Utc>> = goldens.iter().filter_map(|g| g.recorded_at).collect();
    let (start, end) = (*times.first().expect("a time"), *times.last().expect("a time"));
    state
        .db()
        .call(move |conn| {
            for task in unarr_core::store::providers::list_scheduled_tasks(conn)? {
                unarr_core::store::providers::set_scheduled_task_execution(conn, task.id, start, start)?;
            }
            Ok(())
        })
        .await
        .expect("freeze the scheduled tasks");
    state.set_now(Some(start));
    state.start_runtime().await.expect("the runtime");
    hold_scheduler(&state);
    let commands = state.commands().expect("the runtime").clone();
    if let Some(watching) = commands.root_folder_watching() {
        watching.set_debounce(Duration::from_secs(24 * 3600));
    }
    let router = unarr_api::router(state.clone());
    let second = chrono::Duration::seconds(1);
    let began = Utc::now() - second;

    let mut ids = std::collections::HashMap::new();
    let mut failures = Vec::new();
    let mut runs = 0;
    for g in &goldens {
        if g.method == "sleep" {
            let mut seconds: i64 = g.path.parse().expect("sleep seconds");
            // The original's refresh of each minute goes on in a long
            // pause: the clients that fail it have a status by its end.
            while app != Personality::Prowlarr && seconds > 60 {
                state.set_now(Some(state.now() + chrono::Duration::minutes(1)));
                seconds -= 60;
                let body = CommandBody::RefreshMonitoredDownloads;
                let (priority, trigger) = (CommandPriority::Low, CommandTrigger::Scheduled);
                let pushed = commands.queue().push(body, priority, trigger, state.now()).await;
                pushed.expect("a refresh queued");
                commands.wait_idle().await;
            }
            state.set_now(Some(state.now() + chrono::Duration::seconds(seconds)));
            tokio::time::timeout(Duration::from_secs(60), commands.wait_idle())
                .await
                .expect("commands finish within a minute");
            continue;
        }
        if g.method == "script" {
            let expected = g.body.clone();
            // The replay's clock is the recording's; a file's time is real.
            let times = [
                (start - second, end + chrono::Duration::minutes(1)),
                (began, Utc::now() + second),
            ];
            let got = script_runs(
                &app_data.join("scripts/runs"),
                expected.as_array().map_or(0, Vec::len),
                &times,
            )
            .await;
            let got = unmap_paths(&got, &mappings);
            // Which of the health checks speaks first is not the same.
            let (expected, got) = if list == "golden-script-health" {
                (sorted_list(expected), sorted_list(got))
            } else {
                (expected, got)
            };
            let expected = expected.as_array().expect("a list of runs");
            let got = got.as_array().unwrap();
            runs += got.len();
            if std::env::var("UNARR_CONTRACT_DUMP").is_ok_and(|v| v.split(',').any(|n| n == g.name)) {
                eprintln!("--- {}:\n{}", g.name, serde_json::to_string_pretty(got).unwrap());
            }
            let events = |runs: &[Value]| runs.iter().map(|r| event(r).to_string()).collect::<Vec<_>>();
            if events(expected) != events(got) {
                failures.push(format!(
                    "{}: the script ran for {:?} in the original, {:?} here",
                    g.name,
                    events(expected),
                    events(got)
                ));
                continue;
            }
            for (i, (want, got)) in expected.iter().zip(got).enumerate() {
                let mut problems = Vec::new();
                diff("", &with_own_values(want, got), got, &mut problems);
                if !problems.is_empty() {
                    failures.push(format!(
                        "{}, run {i} ({}):\n    {}",
                        g.name,
                        event(want),
                        problems.join("\n    ")
                    ));
                }
            }
            continue;
        }
        let mut sent = g.clone();
        sent.path = substitute_ids(&g.path, &ids);
        if g.to_mock {
            for (replay, recorded) in &mappings {
                sent.path = sent
                    .path
                    .replace(&format!("path={recorded}"), &format!("path={replay}"));
            }
            let (status, _) = mock.call(&g.method, &sent.path, b"");
            if !status.is_success() {
                failures.push(format!("mock {} {}: {status}", g.method, sent.path));
            }
            continue;
        }
        state.set_now(g.recorded_at);
        sent.request_body = g.request_body.as_ref().map(|body| {
            let mut body = map_paths(body, &mappings)
                .replace("{data}", &app_data.to_string_lossy())
                .replace(&RECORDED_MOCK_PORT.to_string(), &port);
            for (name, id) in &ids {
                body = body.replace(&format!("\"{{id:{name}}}\""), &id.to_string());
            }
            body
        });
        let (status, body) = send(&router, &sent).await;
        let body = unmap_paths(&body, &mappings);
        let id = body.get("id").or_else(|| body.get(0).and_then(|b| b.get("id")));
        if let Some(id) = id.and_then(Value::as_i64) {
            ids.insert(g.name.clone(), id);
        }
        if let Some((_, own, says)) = OWN_ANSWERS.iter().find(|(name, ..)| *name == g.name) {
            if status.as_u16() != *own || !body.to_string().contains(says) {
                failures.push(format!(
                    "{}: {own} and {says:?} expected, got {status}: {body}",
                    g.name
                ));
            }
            continue;
        }
        if status.as_u16() != g.status {
            failures.push(format!(
                "{}: status {} expected, {status} got: {}",
                g.name,
                g.status,
                short(&body)
            ));
        } else if g.name.starts_with("script-test") {
            // The folder the process runs in, in .NET's error.
            let here = std::env::current_dir().unwrap_or_default();
            let here = [(format!("'{}'", here.display()), "'<cwd>'")];
            let problems = compare(Mode::Exact(&[]), &g.body, &unmap_paths(&body, &here));
            if !problems.is_empty() {
                failures.push(format!("{}:\n    {}", g.name, problems.join("\n    ")));
            }
        }
    }
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
    assert!(runs > 0, "the script never ran");
    assert!(
        failures.is_empty(),
        "{name}'s {list}: {} differences from the original:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn sonarrs_scripts_receive_what_the_originals_do() {
    replay(Personality::Sonarr, "sonarr", "/tv", "golden-script").await;
}

#[tokio::test]
async fn radarrs_scripts_receive_what_the_originals_do() {
    replay(Personality::Radarr, "radarr", "/movies", "golden-script").await;
}

#[tokio::test]
async fn lidarrs_scripts_receive_what_the_originals_do() {
    replay(Personality::Lidarr, "lidarr", "/music", "golden-script").await;
}

#[tokio::test]
async fn prowlarrs_scripts_receive_what_the_originals_do() {
    // Prowlarr has no library.
    replay(Personality::Prowlarr, "prowlarr", "/no-library", "golden-script").await;
}

#[tokio::test]
async fn the_health_reaches_the_scripts_as_the_originals() {
    for (app, name, library) in [
        (Personality::Sonarr, "sonarr", "/tv"),
        (Personality::Radarr, "radarr", "/movies"),
        (Personality::Lidarr, "lidarr", "/music"),
        (Personality::Prowlarr, "prowlarr", "/no-library"),
    ] {
        replay(app, name, library, "golden-script-health").await;
    }
}
