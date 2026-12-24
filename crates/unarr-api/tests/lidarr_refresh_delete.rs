//! An artist the metadata server no longer knows, with no file, is deleted
//! by its refresh and tells the connections, as Lidarr's
//! `RefreshArtistService.DeleteEntity` does through
//! `ArtistService.DeleteArtist(id, true)` and the `ArtistsDeletedEvent`
//! `NotificationService` handles (issue #186). An album it deletes, or
//! merges into another, tells them too, through `AlbumDeletedEvent`
//! (issue #205).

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
    // A folder with no track file can still hold covers.
    let folder = root.join("music/Franz Ferdinand");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("cover.jpg"), b"not an image").unwrap();
    let folder_text = folder.to_string_lossy().into_owned();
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
            conn.execute(
                "UPDATE artists SET path = ?2 WHERE id = ?1",
                rusqlite::params![ARTIST, folder_text],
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

    let (artists, history) = state
        .db()
        .call(|conn| {
            let count = |sql: &str| conn.query_row(sql, [ARTIST], |r| r.get::<_, i64>(0));
            Ok((
                count("SELECT count(*) FROM artists WHERE id = ?1")?,
                count("SELECT count(*) FROM history WHERE artist_id = ?1")?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(artists, 0, "the refresh deletes the artist");
    // `EntityHistoryService.Handle(ArtistsDeletedEvent)`.
    assert_eq!(history, 0, "the artist's history goes with it");
    // `MediaFileDeletionService.HandleAsync(ArtistsDeletedEvent)`: no
    // recycle bin set, the folder is deleted.
    assert!(!folder.exists(), "the artist's folder is removed");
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

/// *Blue Sunshine*, the fixture's album whose artist and own metadata are
/// recorded, and its artist.
const ALBUM: i64 = 271;
const ALBUM_ARTIST: i64 = 82;
const ALBUM_ID: &str = "6e111039-2375-33a1-8625-f63d2b293bf0";
/// An id the metadata server knows nothing of.
const GONE: &str = "00000000-0000-0000-0000-000000000205";

/// The webhooks of `onAlbumDelete` a command sends, after `change` to a
/// library without files.
async fn album_deletes(
    name: &str,
    fixtures: PathBuf,
    change: String,
    command: CommandBody,
) -> (Vec<serde_json::Value>, AppState) {
    let root = std::env::temp_dir().join(format!("unarr-lidarr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mock = unarr_mock::Mock::start(fixtures, 0)
        .await
        .expect("a mock on a free port");
    let state = build_state(&root);
    state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
    let url = mock.url();
    state
        .db()
        .call(move |conn| {
            conn.execute_batch(
                "UPDATE tracks SET track_file_id = 0; DELETE FROM track_files;
                 DELETE FROM providers WHERE kind = 'notification';",
            )?;
            conn.execute_batch(&change)?;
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
                    attributes: json!({"onAlbumDelete": true}),
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    state.start_runtime().await.expect("the runtime");
    let runtime = state.commands().unwrap().clone();
    let (priority, trigger) = (CommandPriority::Normal, CommandTrigger::Manual);
    let pushed = runtime
        .queue()
        .push(command, priority, trigger, runtime.now())
        .await;
    pushed.unwrap();
    tokio::time::timeout(Duration::from_secs(60), runtime.wait_idle())
        .await
        .expect("commands finish within a minute");
    let sent = mock.clients().notifications.clone();
    let hooks = sent.iter().filter(|n| n["service"] == "webhook");
    let bodies = hooks.map(|n| n["body"].clone()).collect();
    let _ = std::fs::remove_dir_all(&root);
    (bodies, state)
}

async fn has_album(state: &AppState, id: i64) -> bool {
    let read = state
        .db()
        .call(move |conn| unarr_core::music::store::get_album(conn, id));
    read.await.unwrap().is_some()
}

fn assert_album_delete(sent: &[serde_json::Value], album: i64, artist: i64, deleted_files: bool) {
    assert_eq!(sent.len(), 1, "{sent:#?}");
    let body = &sent[0];
    assert_eq!(body["eventType"], "AlbumDelete", "{body:#}");
    assert_eq!(body["album"]["id"], album, "{body:#}");
    assert_eq!(body["artist"]["id"], artist, "{body:#}");
    assert_eq!(body["deletedFiles"], deleted_files, "{body:#}");
}

/// `RefreshAlbumService.DeleteEntity`: the server answers 404 for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_album_the_server_does_not_know_sends_on_album_delete() {
    let change = format!("UPDATE albums SET foreign_album_id = '{GONE}' WHERE id = {ALBUM};");
    let command = CommandBody::RefreshAlbum {
        album_id: Some(ALBUM),
        is_new_album: false,
    };
    let (sent, state) = album_deletes("album-gone", unarr_mock::fixtures_dir(), change, command).await;
    assert_album_delete(&sent, ALBUM, ALBUM_ARTIST, true);
    assert!(!has_album(&state, ALBUM).await);
}

/// The same for one the artist's list does not name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_album_its_artist_no_longer_has_sends_on_album_delete() {
    let change = format!(
        "DELETE FROM albums WHERE id <> {ALBUM};
         UPDATE albums SET foreign_album_id = '{GONE}' WHERE id = {ALBUM};"
    );
    let command = CommandBody::RefreshArtist {
        artist_ids: vec![ALBUM_ARTIST],
        is_new_artist: false,
    };
    let (sent, state) = album_deletes("album-unlisted", unarr_mock::fixtures_dir(), change, command).await;
    assert_album_delete(&sent, ALBUM, ALBUM_ARTIST, true);
    assert!(!has_album(&state, ALBUM).await);
}

/// `RefreshAlbumService.MergeEntity`: the server answers with the id of
/// another album of the library.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_album_merged_into_another_sends_on_album_delete() {
    // The recorded answer, also under the old id.
    let fixtures = std::env::temp_dir().join(format!("unarr-lidarr-merge-fixtures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixtures);
    let albums = "metadata/api.lidarr.audio/api/v0.4/album";
    std::fs::create_dir_all(fixtures.join(albums)).unwrap();
    for name in [ALBUM_ID, GONE] {
        let recorded = unarr_mock::fixtures_dir()
            .join(albums)
            .join(format!("{ALBUM_ID}.json"));
        std::fs::copy(recorded, fixtures.join(albums).join(format!("{name}.json"))).unwrap();
    }
    let old = 1344;
    let change = format!(
        "UPDATE albums SET foreign_album_id = '{GONE}',
                artist_metadata_id = (SELECT artist_metadata_id FROM artists WHERE id = {ALBUM_ARTIST})
          WHERE id = {old};"
    );
    let command = CommandBody::RefreshAlbum {
        album_id: Some(old),
        is_new_album: false,
    };
    let (sent, state) = album_deletes("album-merged", fixtures.clone(), change, command).await;
    assert_album_delete(&sent, old, ALBUM_ARTIST, false);
    assert!(!has_album(&state, old).await);
    assert!(has_album(&state, ALBUM).await);
    let _ = std::fs::remove_dir_all(&fixtures);
}
