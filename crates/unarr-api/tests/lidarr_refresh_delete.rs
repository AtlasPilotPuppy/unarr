//! An artist the metadata server no longer knows, with no file, is deleted
//! by its refresh and tells the connections, as Lidarr's
//! `RefreshArtistService.DeleteEntity` does through
//! `ArtistService.DeleteArtist(id, true)` and the `ArtistsDeletedEvent`
//! `NotificationService` handles (issue #186).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::commands::{CommandBody, CommandPriority, CommandTrigger};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::{Db, Personality};

/// Franz Ferdinand in the fixture.
const ARTIST: i64 = 27;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn build_state(root: &Path) -> AppState {
    let dir = fixture_dir().join("lidarr");
    let db = Db::open_in_memory_for(Personality::Lidarr).expect("in-memory db");
    unarr_import::lidarr::import(&dir.join("lidarr.db"), &db).expect("import fixture");
    db.call_blocking(|conn| unarr_core::music::defaults::ensure(conn))
        .expect("the start's defaults");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Lidarr.default_port())
        .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Lidarr);
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).expect("app data");
    let mut runtime = RuntimeInfo::detect(app_data.clone());
    runtime.media_cover_dir = app_data.join("MediaCover");
    AppState::new(Personality::Lidarr, db, settings, runtime, LogBuffer::new())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_artist_the_refresh_deletes_sends_on_artist_delete() {
    let root = std::env::temp_dir().join(format!("unarr-lidarr-refresh-delete-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .expect("a mock on a free port");
    let state = build_state(&root);
    state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
    let url = mock.url();
    state
        .db()
        .call(move |conn| {
            // No file, and an id the metadata server answers 404 for.
            conn.execute_batch("UPDATE tracks SET track_file_id = 0; DELETE FROM track_files;")?;
            conn.execute(
                "UPDATE artist_metadata SET foreign_artist_id = '00000000-0000-0000-0000-000000000186'
                  WHERE id = (SELECT artist_metadata_id FROM artists WHERE id = ?1)",
                [ARTIST],
            )?;
            conn.execute("DELETE FROM providers WHERE kind = 'notification'", [])?;
            unarr_core::store::providers::insert_provider(
                conn,
                &Provider {
                    kind: ProviderKind::Notification,
                    id: 1,
                    name: "Mock Webhook".into(),
                    implementation: "Webhook".into(),
                    config_contract: "WebhookSettings".into(),
                    settings: json!({"url": format!("{url}/webhook"), "method": 1}),
                    tags: vec![],
                    attributes: json!({"onArtistDelete": true}),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    state.start_runtime().await.expect("the runtime");
    let runtime = state.commands().unwrap().clone();
    runtime
        .queue()
        .push(
            CommandBody::RefreshArtist {
                artist_ids: vec![ARTIST],
                is_new_artist: false,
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

    let gone = state
        .db()
        .call(|conn| {
            Ok(
                conn.query_row("SELECT count(*) FROM artists WHERE id = ?1", [ARTIST], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(gone, 0, "the refresh deletes the artist");
    let sent = mock.clients().notifications.clone();
    let hooks: Vec<_> = sent.iter().filter(|n| n["service"] == "webhook").collect();
    assert_eq!(hooks.len(), 1, "{sent:#?}");
    let body = &hooks[0]["body"];
    assert_eq!(body["eventType"], "ArtistDelete", "{body:#}");
    assert_eq!(body["deletedFiles"], true, "{body:#}");
    assert_eq!(body["artist"]["id"], ARTIST, "{body:#}");
    assert_eq!(body["artist"]["name"], "Franz Ferdinand", "{body:#}");
    let _ = std::fs::remove_dir_all(&root);
}
