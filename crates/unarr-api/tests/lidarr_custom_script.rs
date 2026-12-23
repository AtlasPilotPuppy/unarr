//! A *Custom Script* connection of Lidarr's from end to end: saved through
//! the API, then run by a command that re-tags a file (issue #205).

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::commands::{CommandBody, CommandPriority, CommandTrigger};
use unarr_core::{Db, Personality};

/// Franz Ferdinand and its Remixes in the fixture.
const ARTIST: i64 = 27;
const ALBUM: i64 = 1344;
const FILE: i64 = 50001;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn build_state(root: &Path) -> AppState {
    let dir = fixture_dir().join("lidarr");
    let db = Db::open_in_memory_for(Personality::Lidarr).expect("in-memory db");
    unarr_import::lidarr::import(&dir.join("lidarr.db"), &db).expect("import fixture");
    db.call_blocking(|conn| unarr_core::music::defaults::ensure(conn))
        .expect("the start's defaults");
    let mut host =
        unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Lidarr.default_port())
            .expect("config.xml");
    host.api_key = "test-key".into();
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).expect("app data");
    let mut runtime = RuntimeInfo::detect(app_data.clone());
    runtime.media_cover_dir = app_data.join("MediaCover");
    let settings = Settings::from_host_config(host, Personality::Lidarr);
    AppState::new(Personality::Lidarr, db, settings, runtime, LogBuffer::new())
}

async fn save(app: &axum::Router, path: &str) -> (StatusCode, Value) {
    let body = json!({
        "name": "Script",
        "implementation": "CustomScript",
        "configContract": "CustomScriptSettings",
        "onTrackRetag": true,
        "fields": [{"name": "path", "value": path}, {"name": "arguments", "value": ""}],
        "tags": [],
    });
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/notification")
        .header("X-Api-Key", "test-key")
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retagged_file_runs_the_script_saved_through_the_api() {
    let root = std::env::temp_dir().join(format!("unarr-lidarr-custom-script-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let state = build_state(&root);
    let audio = root.join("01.mp3");
    std::fs::copy(fixture_dir().join("music/untagged/track01.mp3"), &audio).unwrap();
    let audio_text = audio.to_string_lossy().into_owned();
    state
        .db()
        .call(move |conn| {
            conn.execute("DELETE FROM providers WHERE kind = 'notification'", [])?;
            conn.execute(
                "INSERT INTO track_files (id, album_id, path, size, quality, date_added, modified)
                 VALUES (?1, ?2, ?3, 0, '{\"quality\": 0}', '2026-03-07T15:43:58Z', '2026-03-07T15:03:37Z')",
                rusqlite::params![FILE, ALBUM, audio_text],
            )?;
            conn.execute(
                "UPDATE tracks SET track_file_id = ?1 WHERE id =
                   (SELECT min(t.id) FROM tracks t JOIN album_releases r ON r.id = t.album_release_id
                     WHERE r.album_id = ?2 AND r.monitored = 1)",
                [FILE, ALBUM],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    state.start_runtime().await.expect("the runtime");
    state.commands().unwrap().hold_scheduler();
    let app = unarr_api::router(state.clone());

    let (code, body) = save(&app, "/bin/sh").await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body[0]["errorMessage"], "Must not be a descendant of '/bin'",
        "{body}"
    );

    // Installed by another process, which leaves no writer open here.
    let (text, script, out) = (root.join("text"), root.join("script"), root.join("out"));
    std::fs::write(
        &text,
        format!(
            "#!/bin/sh\necho \"$lidarr_eventtype|$lidarr_artist_name|$lidarr_trackfile_id|$lidarr_trackfile_path\" >> '{}'\n",
            out.display()
        ),
    )
    .unwrap();
    let installed = std::process::Command::new("install")
        .args(["-m", "755"])
        .args([&text, &script])
        .status()
        .unwrap();
    assert!(installed.success());
    let (code, body) = save(&app, script.to_str().unwrap()).await;
    assert_eq!(code, StatusCode::CREATED, "{body}");

    let runtime = state.commands().unwrap().clone();
    runtime
        .queue()
        .push(
            CommandBody::RetagFiles {
                artist_id: ARTIST,
                files: vec![FILE],
            },
            CommandPriority::Normal,
            CommandTrigger::Manual,
            runtime.now(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), runtime.wait_idle())
        .await
        .expect("commands finish within a minute");
    let ran = std::fs::read_to_string(&out).unwrap();
    // Run once to be saved, then for the file.
    let retag = format!("TrackRetag|Franz Ferdinand|{FILE}|{}", audio.display());
    assert_eq!(ran.lines().collect::<Vec<_>>(), ["Test|||", retag.as_str()]);
    std::fs::remove_dir_all(&root).unwrap();
}
