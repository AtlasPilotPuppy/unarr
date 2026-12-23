//! Lidarr's import as the API shows it: the hub messages of an import
//! (`TrackFileController`, `TrackController`, `AlbumController` and
//! `ArtistController` on the import's events), `manualimport`
//! (`ManualImportController`), and the two previews, `rename` and
//! `retag`.

use axum::extract::{Path, State};
use axum::http::Uri;
use axum::Json;
use serde_json::{json, Value};

use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::state::AppState;
use unarr_core::music::import::decide::FilterFiles;
use unarr_core::music::import::events::MusicImportEvent;
use unarr_core::music::import::manual::ManualItem;

use super::library;

async fn resource_of<F, Fut>(f: F) -> Option<Value>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ApiResult<Json<Value>>>,
{
    f().await.ok().map(|Json(v)| v)
}

fn send(state: &AppState, name: &str, action: &str, resource: Value) {
    state
        .hub()
        .broadcast(name, json!({"action": action, "resource": resource}));
}

async fn album_updated(state: &AppState, id: i64) {
    if let Some(r) = resource_of(|| library::album(State(state.clone()), Path(id))).await {
        send(state, "album", "updated", r);
    }
}

async fn artist_updated(state: &AppState, id: i64) {
    if let Some(r) = resource_of(|| library::artist(State(state.clone()), Path(id))).await {
        send(state, "artist", "updated", r);
    }
}

/// What the UI is told of one of the import's events.
pub async fn broadcast_import(state: &AppState, e: &MusicImportEvent) {
    match e {
        MusicImportEvent::AlbumEdited { album_id } => album_updated(state, *album_id).await,
        MusicImportEvent::TrackImported(ev) => {
            if let Some(r) = resource_of(|| library::track_file(State(state.clone()), Path(ev.file.id))).await
            {
                send(state, "trackfile", "updated", r);
            }
            for id in &ev.track_ids {
                if let Some(r) = resource_of(|| library::track(State(state.clone()), Path(*id))).await {
                    send(state, "track", "updated", r);
                }
            }
            album_updated(state, ev.album_id).await;
            artist_updated(state, ev.artist_id).await;
        }
        MusicImportEvent::TrackFileDeleted {
            file,
            artist_id,
            track_ids,
            ..
        } => {
            for id in track_ids {
                if let Some(r) = resource_of(|| library::track(State(state.clone()), Path(*id))).await {
                    send(state, "track", "updated", r);
                }
            }
            send(state, "trackfile", "deleted", json!({"id": file.id}));
            if *artist_id > 0 {
                artist_updated(state, *artist_id).await;
            }
            if file.album_id > 0 {
                album_updated(state, file.album_id).await;
            }
        }
        // The track files' controller does not listen to renames; the
        // artist's does, once for the artist.
        MusicImportEvent::ArtistRenamed { artist_id, .. } => artist_updated(state, *artist_id).await,
        MusicImportEvent::AlbumImported(ev) => artist_updated(state, ev.artist_id).await,
        MusicImportEvent::ArtistScanned { artist_id } | MusicImportEvent::ArtistUpdated { artist_id } => {
            artist_updated(state, *artist_id).await
        }
        MusicImportEvent::AlbumUpdated { album_id } => album_updated(state, *album_id).await,
        // The albums' controller does not tell the UI of a deletion; the
        // artist's tells it the artist changed, then that it is gone.
        MusicImportEvent::AlbumDeleted { .. } => {}
        MusicImportEvent::ArtistDeleted { artist_id } => {
            send(state, "artist", "updated", json!({"id": artist_id}));
            send(state, "artist", "deleted", json!({"id": artist_id}));
        }
        MusicImportEvent::DownloadCompleted { .. }
        | MusicImportEvent::AlbumImportIncomplete(_)
        | MusicImportEvent::FolderImported { .. }
        | MusicImportEvent::TrackFileRenamed { .. }
        | MusicImportEvent::TrackFileRetagged(_) => {}
    }
}

/// `ManualImportResource` of one item.
async fn manual_resource(state: &AppState, item: &ManualItem) -> Value {
    let decision = &item.decision;
    let Some(t) = &decision.item else {
        return json!({});
    };
    let path = t.path().to_string();
    let mut m = serde_json::Map::new();
    m.insert(
        "id".into(),
        json!(unarr_core::downloads::queue::hash_int31(&path)),
    );
    m.insert("path".into(), json!(path));
    m.insert("name".into(), json!(unarr_core::mediafiles::file_stem(&path)));
    m.insert("size".into(), json!(item.size));
    if let Some(artist) = &t.artist {
        if let Some(mut r) = resource_of(|| library::artist(State(state.clone()), Path(artist.id))).await {
            // `artist.ToResource()`: no statistics, root folder or
            // neighbouring albums.
            if let Some(o) = r.as_object_mut() {
                o.remove("statistics");
                o.remove("rootFolderPath");
                o.insert("nextAlbum".into(), Value::Null);
                o.insert("lastAlbum".into(), Value::Null);
            }
            m.insert("artist".into(), r);
        }
    }
    if let Some(release) = t.release() {
        if let Some(mut r) =
            resource_of(|| library::album(State(state.clone()), Path(release.album_id))).await
        {
            // `album.ToResource()`: the images as stored.
            if let Some(o) = r.as_object_mut() {
                o.remove("statistics");
                if let Some(artist) = m.get("artist") {
                    o.insert("artist".into(), artist.clone());
                }
                let album_id = release.album_id;
                if let Ok(Some(album)) = state
                    .db()
                    .call(move |conn| unarr_core::music::store::get_album(conn, album_id))
                    .await
                {
                    o.insert("images".into(), super::resources::raw_images(&album.images));
                }
            }
            m.insert("album".into(), r);
        }
        m.insert("albumReleaseId".into(), json!(release.id));
    }
    let mut tracks = Vec::new();
    for track in t.tracks() {
        if let Some(mut r) = resource_of(|| library::track(State(state.clone()), Path(track.id))).await {
            if let Some(o) = r.as_object_mut() {
                o.remove("artist");
            }
            tracks.push(r);
        }
    }
    m.insert("tracks".into(), Value::Array(tracks));
    let quality = json!({
        "quality": unarr_core::music::quality::resource(t.quality.quality_id),
        "revision": {"version": t.quality.version, "real": t.quality.real, "isRepack": t.quality.is_repack},
    });
    let weight = unarr_core::music::quality::by_id(t.quality.quality_id).weight
        + t.quality.real * 10
        + t.quality.version;
    m.insert("quality".into(), quality);
    m.insert("qualityWeight".into(), json!(weight));
    if let Some(g) = t.release_group.as_ref().filter(|g| !g.is_empty()) {
        m.insert("releaseGroup".into(), json!(g));
    }
    if let Some(d) = &item.download_id {
        m.insert("downloadId".into(), json!(d));
    }
    m.insert("indexerFlags".into(), json!(t.indexer_flags));
    m.insert(
        "rejections".into(),
        Value::Array(
            decision
                .rejections
                .iter()
                .map(|r| json!({"reason": r.reason, "type": if r.temporary { "temporary" } else { "permanent" }}))
                .collect(),
        ),
    );
    m.insert(
        "audioTags".into(),
        unarr_core::music::tags::parsed_track_info_resource(&t.local.file_track_info),
    );
    m.insert("additionalFile".into(), json!(t.local.additional_file));
    m.insert("replaceExistingFiles".into(), json!(item.replace_existing_files));
    m.insert(
        "disableReleaseSwitching".into(),
        json!(item.disable_release_switching),
    );
    Value::Object(m)
}

/// `GET /manualimport?folder=|downloadId=&artistId=&filterExistingFiles=&replaceExistingFiles=`.
pub async fn manual_import(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let folder = p.get("folder").map(String::from);
    let download_id = p.get("downloadId").map(String::from);
    let artist_id = p
        .get("artistId")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|id| *id > 0);
    let filter = if p.bool("filterExistingFiles", true) {
        FilterFiles::Matched
    } else {
        FilterFiles::None
    };
    let replace = p.bool("replaceExistingFiles", true);
    let env = state.commands()?.music_env().await?;
    let downloads = state.music_downloads().clone();
    let items = tokio::task::spawn_blocking(move || {
        unarr_core::music::import::manual::media_files(
            &env,
            &downloads,
            folder.as_deref(),
            download_id.as_deref(),
            artist_id,
            filter,
            replace,
        )
    })
    .await
    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        out.push(manual_resource(&state, item).await);
    }
    Ok(Json(out))
}

/// `POST /manualimport`: the items sent back by the interactive import
/// once an artist, album or release was picked, decided again.
pub async fn manual_import_update(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<axum::response::Response> {
    let items: Vec<unarr_core::music::import::manual::UpdateItem> = body
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let id = |k: &str| r[k].as_i64().filter(|v| *v > 0);
            unarr_core::music::import::manual::UpdateItem {
                path: r["path"].as_str().unwrap_or("").to_string(),
                artist_id: id("artistId"),
                album_id: id("albumId"),
                release_id: id("albumReleaseId"),
                quality: r["quality"]["quality"]["id"]
                    .as_i64()
                    .map(|q| unarr_core::model::QualityModel {
                        quality_id: q,
                        version: r["quality"]["revision"]["version"].as_i64().unwrap_or(1),
                        real: r["quality"]["revision"]["real"].as_i64().unwrap_or(0),
                        is_repack: r["quality"]["revision"]["isRepack"].as_bool().unwrap_or(false),
                    }),
                release_group: r["releaseGroup"].as_str().map(str::to_string),
                download_id: r["downloadId"].as_str().map(str::to_string),
                additional_file: r["additionalFile"].as_bool().unwrap_or(false),
                replace_existing_files: r["replaceExistingFiles"].as_bool().unwrap_or(false),
                disable_release_switching: r["disableReleaseSwitching"].as_bool().unwrap_or(false),
            }
        })
        .collect();
    // `ManualImportItem.ToResource` keeps the id each item was sent with.
    let sent_ids: Vec<(String, i64)> = body
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            (
                r["path"].as_str().unwrap_or("").to_string(),
                r["id"].as_i64().unwrap_or(0),
            )
        })
        .collect();
    let env = state.commands()?.music_env().await?;
    let items =
        tokio::task::spawn_blocking(move || unarr_core::music::import::manual::update_items(&env, &items))
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let mut r = manual_resource(&state, item).await;
        if let Some(o) = r.as_object_mut() {
            // What the reprocessing answers: no tags, no weight.
            o.remove("audioTags");
            o.insert("qualityWeight".into(), json!(0));
            let path = o.get("path").and_then(Value::as_str).unwrap_or("").to_string();
            match sent_ids
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, id)| *id)
                .filter(|id| *id > 0)
            {
                Some(id) => {
                    o.insert("id".into(), json!(id));
                }
                None => {
                    o.remove("id");
                }
            }
        }
        out.push(r);
    }
    Ok(crate::routes::settings_writes::accepted(Value::Array(out)))
}

/// `GET /rename?artistId=[&albumId=]`.
pub async fn rename(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let artist_id = p.get("artistId").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let album_id = p.get("albumId").and_then(|v| v.parse::<i64>().ok());
    let previews = state
        .db()
        .call(move |conn| unarr_core::music::import::rename::previews(conn, artist_id, album_id))
        .await?
        .ok_or_else(|| ApiError::ModelNotFound(format!("Artist with ID {artist_id} does not exist")))?;
    Ok(Json(previews.iter().map(|p| p.resource()).collect()))
}

/// `GET /retag?artistId=[&albumId=]`.
pub async fn retag(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let artist_id = p.get("artistId").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let album_id = p.get("albumId").and_then(|v| v.parse::<i64>().ok());
    let covers = Some(state.runtime().media_cover_dir.clone());
    let (files, scrub) = state
        .db()
        .call(move |conn| {
            use unarr_core::music::import::retag;
            let settings = retag::TagSettings::load(conn, covers)?;
            Ok(retag::load(conn, artist_id, album_id, &settings)?.map(|f| (f, settings.scrub)))
        })
        .await?
        .ok_or_else(|| ApiError::ModelNotFound(format!("Artist with ID {artist_id} does not exist")))?;
    // The files' tags are read off the database's thread.
    let previews =
        tokio::task::spawn_blocking(move || unarr_core::music::import::retag::previews(files, scrub))
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    Ok(Json(previews))
}
