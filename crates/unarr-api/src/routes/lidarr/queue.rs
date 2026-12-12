//! Lidarr's `/api/v1/queue`: the tracked downloads, one item per album
//! (`QueueController`, `QueueStatusController`, `QueueDetailsController`),
//! and their removal.

use std::cmp::Ordering;
use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::Uri;
use axum::Json;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use unarr_core::downloads::{TrackedDownloadState, TrackedDownloadStatus};
use unarr_core::music::decision::protocol_name;
use unarr_core::music::downloads::AlbumQueueItem;
use unarr_core::music::store::{self, Album, AlbumRelease, Artist};

use super::release::quality_resource;
use super::resources::{self as res, AlbumContext};
use crate::error::{ApiError, ApiResult};
use crate::query::{Binder, Params};
use crate::resources::PagingResource;
use crate::routes::queue::{culture_cmp, options, remove_error, timespan};
use crate::state::AppState;

const SORT_KEYS: &[&str] = &[
    "added",
    "album",
    "albums.releaseDate",
    "albums.title",
    "artists.sortName",
    "downloadClient",
    "estimatedCompletionTime",
    "indexer",
    "progress",
    "protocol",
    "quality",
    "size",
    "status",
    "timeleft",
    "title",
];

/// The queue, the clients asked again when something changed.
async fn fresh_queue(state: &AppState) -> ApiResult<Vec<AlbumQueueItem>> {
    let downloads = state.music_downloads();
    if downloads.refresh_if_dirty(state.now()).await? {
        broadcast_queue(state);
    }
    Ok(downloads.queue())
}

/// `PendingReleaseService.GetPendingQueue`: the releases held back, one
/// item per album.
async fn pending_queue(state: &AppState) -> ApiResult<Vec<AlbumQueueItem>> {
    let now = state.now();
    Ok(state
        .db()
        .call(move |conn| unarr_core::music::downloads::pending::pending_queue(conn, now))
        .await?)
}

/// `QueueController.Handle(QueueUpdatedEvent)` and
/// `QueueStatusController`'s debounced broadcast.
pub fn broadcast_queue(state: &AppState) {
    let hub = state.hub();
    hub.broadcast("queue", json!({"action": "sync"}));
    hub.broadcast("queue/details", json!({"action": "sync"}));
    let state = state.clone();
    unarr_core::panics::spawn_logged("queue status broadcast", async move {
        let downloads = state.music_downloads();
        if let Err(e) = downloads.refresh_if_dirty(state.now()).await {
            tracing::warn!(error = %e, "unable to refresh the queue for its status");
        }
        let queue = downloads.queue();
        state.hub().broadcast(
            "queue/status",
            json!({"action": "updated", "resource": status_resource(&queue)}),
        );
    });
}

/// `AlbumController.Handle(AlbumGrabbedEvent)`: each grabbed album, as the
/// UI reads it.
pub async fn broadcast_albums(state: &AppState, album_ids: &[i64]) {
    let ids = album_ids.to_vec();
    let found = state.db().call(move |conn| Embedded::load(conn, &ids)).await;
    let Ok(embedded) = found else {
        return;
    };
    for id in album_ids {
        if let Some(album) = embedded.album(*id) {
            state
                .hub()
                .broadcast("album", json!({"action": "updated", "resource": album}));
        }
    }
}

/// What the queue embeds: albums with their releases and artists.
#[derive(Default)]
struct Embedded {
    albums: HashMap<i64, Album>,
    releases: HashMap<i64, Vec<AlbumRelease>>,
    artists: HashMap<i64, Artist>,
    /// `(tracks of the monitored release, those with a file)` by album.
    counts: HashMap<i64, (i64, i64)>,
}

impl Embedded {
    fn load(conn: &Connection, album_ids: &[i64]) -> anyhow::Result<Embedded> {
        let albums = store::albums_by_ids(conn, album_ids)?;
        let releases = res::releases_by_album(store::releases_of_albums(conn, album_ids)?);
        let mut artist_ids: Vec<i64> = albums.iter().map(|a| a.artist_id).collect();
        artist_ids.sort_unstable();
        artist_ids.dedup();
        let artists = store::artists_by_ids(conn, &artist_ids)?
            .into_iter()
            .map(|a| (a.id, a))
            .collect();
        let mut counts = HashMap::new();
        for id in album_ids {
            let c: (i64, i64) = conn.query_row(
                "SELECT count(*), coalesce(sum(t.track_file_id > 0), 0) FROM tracks t
                  JOIN album_releases r ON r.id = t.album_release_id WHERE r.album_id = ?1 AND r.monitored = 1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            counts.insert(*id, c);
        }
        Ok(Embedded {
            albums: albums.into_iter().map(|a| (a.id, a)).collect(),
            releases,
            artists,
            counts,
        })
    }

    /// `AlbumResource.ToResource()`: no statistics, the covers as stored.
    fn album(&self, id: i64) -> Option<Value> {
        let album = self.albums.get(&id)?;
        let empty = Vec::new();
        Some(res::album_resource(
            album,
            &AlbumContext {
                releases: self.releases.get(&id).unwrap_or(&empty),
                artist: self.artists.get(&album.artist_id),
                statistics: None,
                covers: None,
            },
        ))
    }
}

async fn embedded_for(state: &AppState, items: &[&AlbumQueueItem]) -> ApiResult<Embedded> {
    let mut ids: Vec<i64> = items.iter().filter_map(|q| q.album_id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Embedded::default());
    }
    Ok(state.db().call(move |conn| Embedded::load(conn, &ids)).await?)
}

/// `QueueResource`, nulls left out.
fn queue_resource(
    q: &AlbumQueueItem,
    embedded: &Embedded,
    include_artist: bool,
    include_album: bool,
) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(q.id));
    if let Some(id) = q.artist_id {
        m.insert("artistId".into(), json!(id));
    }
    if let Some(id) = q.album_id {
        m.insert("albumId".into(), json!(id));
    }
    if include_artist {
        if let Some(artist) = q
            .remote
            .as_ref()
            .and_then(|r| r.artist.as_ref())
            .and_then(|a| embedded.artists.get(&a.id).or(Some(a)))
        {
            m.insert("artist".into(), Value::Object(res::artist_plain(artist)));
        }
    }
    if include_album {
        if let Some(album) = q.album_id.and_then(|id| embedded.album(id)) {
            m.insert("album".into(), album);
        }
    }
    m.insert("quality".into(), quality_resource(&q.quality));
    m.insert("customFormats".into(), json!([]));
    m.insert("customFormatScore".into(), json!(0));
    m.insert("size".into(), json!(q.size));
    m.insert("title".into(), json!(q.title));
    m.insert("sizeleft".into(), json!(q.size_left));
    if let Some(t) = q.time_left {
        m.insert("timeleft".into(), json!(timespan(t)));
    }
    if let Some(t) = q.estimated_completion_time {
        m.insert(
            "estimatedCompletionTime".into(),
            json!(unarr_core::time::format_utc(t)),
        );
    }
    if let Some(t) = q.added {
        m.insert("added".into(), json!(unarr_core::time::format_utc(t)));
    }
    m.insert("status".into(), json!(q.status.as_str()));
    if let Some(s) = q.tracked_download_status {
        m.insert("trackedDownloadStatus".into(), json!(s.as_str()));
    }
    if let Some(s) = q.tracked_download_state {
        m.insert("trackedDownloadState".into(), json!(state_name(s)));
    }
    // A held release has no tracked download, and no status messages.
    if q.tracked_download_status.is_some() {
        m.insert(
            "statusMessages".into(),
            json!(q
                .status_messages
                .iter()
                .map(|s| json!({"title": s.title, "messages": s.messages}))
                .collect::<Vec<_>>()),
        );
    }
    if let Some(e) = &q.error_message {
        m.insert("errorMessage".into(), json!(e));
    }
    if let Some(id) = &q.download_id {
        m.insert("downloadId".into(), json!(id));
    }
    m.insert("protocol".into(), json!(protocol_name(q.protocol)));
    if let Some(c) = &q.download_client {
        m.insert("downloadClient".into(), json!(c));
    }
    m.insert(
        "downloadClientHasPostImportCategory".into(),
        json!(q.download_client_has_post_import_category),
    );
    if let Some(i) = &q.indexer {
        m.insert("indexer".into(), json!(i));
    }
    if let Some(p) = &q.output_path {
        m.insert("outputPath".into(), json!(p));
    }
    let (tracks, with_files) = q
        .album_id
        .and_then(|id| embedded.counts.get(&id).copied())
        .unwrap_or((0, 0));
    m.insert("trackFileCount".into(), json!(tracks));
    m.insert("trackHasFileCount".into(), json!(with_files));
    m.insert("downloadForced".into(), json!(q.download_forced));
    Value::Object(m)
}

/// `TrackedDownloadState`, as Lidarr names its values.
pub fn state_name(s: TrackedDownloadState) -> &'static str {
    match s {
        TrackedDownloadState::FailedPending => "downloadFailedPending",
        TrackedDownloadState::Failed => "downloadFailed",
        other => other.as_str(),
    }
}

fn status_resource(queue: &[AlbumQueueItem]) -> Value {
    let known = |q: &&AlbumQueueItem| q.artist_id.is_some();
    let unknown = |q: &&AlbumQueueItem| q.artist_id.is_none();
    let any = |pick: &dyn Fn(&&AlbumQueueItem) -> bool, status: TrackedDownloadStatus| {
        queue
            .iter()
            .filter(|q| pick(q))
            .any(|q| q.tracked_download_status == Some(status))
    };
    json!({
        "totalCount": queue.len(),
        "count": queue.iter().filter(known).count(),
        "unknownCount": queue.iter().filter(unknown).count(),
        "errors": any(&known, TrackedDownloadStatus::Error),
        "warnings": any(&known, TrackedDownloadStatus::Warning),
        "unknownErrors": any(&unknown, TrackedDownloadStatus::Error),
        "unknownWarnings": any(&unknown, TrackedDownloadStatus::Warning),
    })
}

/// `DatetimeComparer`: unknown dates last.
fn compare_dates(x: Option<DateTime<Utc>>, y: Option<DateTime<Utc>>) -> Ordering {
    match (x, y) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => a.cmp(&b),
    }
}

fn progress(q: &AlbumQueueItem) -> f64 {
    if q.size == 0 {
        0.0
    } else {
        100.0 - q.size_left as f64 / q.size as f64 * 100.0
    }
}

/// How two queue items compare under a sort key.
type Compare<'a> = dyn Fn(&AlbumQueueItem, &AlbumQueueItem) -> Ordering + 'a;

/// The original's order: the sort key, then progress descending.
fn sort(items: &mut [AlbumQueueItem], embedded: &Embedded, key: &str, descending: bool) {
    let text = |a: Option<&str>, b: Option<&str>| {
        a.unwrap_or("")
            .to_lowercase()
            .cmp(&b.unwrap_or("").to_lowercase())
    };
    let album = |q: &AlbumQueueItem| q.album_id.and_then(|id| embedded.albums.get(&id));
    let by: Box<Compare<'_>> = match key {
        "estimatedCompletionTime" => {
            Box::new(|a, b| compare_dates(a.estimated_completion_time, b.estimated_completion_time))
        }
        "added" => Box::new(|a, b| compare_dates(a.added, b.added)),
        "protocol" => Box::new(|a, b| protocol_name(a.protocol).cmp(protocol_name(b.protocol))),
        "indexer" => Box::new(move |a, b| text(a.indexer.as_deref(), b.indexer.as_deref())),
        "downloadClient" => {
            Box::new(move |a, b| text(a.download_client.as_deref(), b.download_client.as_deref()))
        }
        "quality" => Box::new(|a, b| {
            let w = |q: &AlbumQueueItem| {
                (
                    unarr_core::music::quality::by_id(q.quality.quality_id).weight,
                    q.quality.real,
                    q.quality.version,
                )
            };
            w(a).cmp(&w(b))
        }),
        "status" => Box::new(|a, b| a.status.as_str().cmp(b.status.as_str())),
        "artists.sortName" => Box::new(|a, b| {
            let key = |q: &AlbumQueueItem| {
                q.remote
                    .as_ref()
                    .and_then(|r| r.artist.as_ref())
                    .and_then(|a| a.sort_name.clone())
                    .unwrap_or_else(|| q.title.clone())
            };
            culture_cmp(&key(a), &key(b))
        }),
        "title" => Box::new(|a, b| culture_cmp(&a.title, &b.title)),
        "albums.title" | "album" => Box::new(move |a, b| {
            let key = |q: &AlbumQueueItem| album(q).map(|x| x.title.clone()).unwrap_or_default();
            culture_cmp(&key(a), &key(b))
        }),
        "albums.releaseDate" => Box::new(move |a, b| {
            let key = |q: &AlbumQueueItem| album(q).and_then(|x| x.release_date.clone()).unwrap_or_default();
            key(a).cmp(&key(b))
        }),
        "size" => Box::new(|a, b| a.size.cmp(&b.size)),
        "progress" => Box::new(|a, b| progress(a).partial_cmp(&progress(b)).unwrap_or(Ordering::Equal)),
        _ => Box::new(|a, b| unarr_core::downloads::queue::compare_time_left(a.time_left, b.time_left)),
    };
    items.sort_by(|a, b| {
        let primary = if descending { by(b, a) } else { by(a, b) };
        primary.then_with(|| progress(b).partial_cmp(&progress(a)).unwrap_or(Ordering::Equal))
    });
}

/// `GET /queue`.
pub async fn list(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let mut paging = b.paging(SORT_KEYS, "timeleft");
    let include_unknown = b.bool("includeUnknownArtistItems", false);
    let include_artist = b.bool("includeArtist", false);
    let include_album = b.bool("includeAlbum", false);
    let artist_ids = b.ints("artistIds");
    let quality_ids = b.ints("quality");
    b.finish()?;
    let protocol = p.get("protocol").map(str::to_string);
    let queue = fresh_queue(&state).await?;
    let pending = pending_queue(&state).await?;
    let mut full: Vec<AlbumQueueItem> = queue
        .into_iter()
        .filter(|q| include_unknown || q.artist_id.is_some())
        .chain(pending)
        .filter(|q| {
            let mut include = true;
            if !artist_ids.is_empty() {
                include &= q.artist_id.is_some_and(|id| artist_ids.contains(&id));
            }
            if let Some(protocol) = protocol.as_deref().filter(|p| !p.trim().is_empty()) {
                include &= protocol_name(q.protocol) == protocol;
            }
            if !quality_ids.is_empty() {
                include &= quality_ids.contains(&q.quality.quality_id);
            }
            include
        })
        .collect();
    let total = full.len() as i64;
    let embedded = embedded_for(&state, &full.iter().collect::<Vec<_>>()).await?;
    sort(&mut full, &embedded, &paging.sort_key, paging.descending);
    let mut records = paging.slice(&full);
    if records.is_empty() && paging.page > 1 {
        paging.page = (total / paging.page_size).max(1);
        records = paging.slice(&full);
    }
    let out: Vec<Value> = records
        .iter()
        .map(|q| queue_resource(q, &embedded, include_artist, include_album))
        .collect();
    let mut out =
        serde_json::to_value(PagingResource::new(&paging, total, out)).map_err(anyhow::Error::from)?;
    if let Some(key) = p.get("sortKey") {
        out["sortKey"] = json!(key);
    }
    Ok(Json(out))
}

/// `GET /queue/status`.
pub async fn status(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let queue = fresh_queue(&state).await?;
    let pending = pending_queue(&state).await?;
    let mut out = status_resource(&queue);
    // `TotalCount` and `Count` add the held releases.
    out["totalCount"] = json!(queue.len() + pending.len());
    out["count"] = json!(queue.iter().filter(|q| q.artist_id.is_some()).count() + pending.len());
    Ok(Json(out))
}

/// `GET /queue/details?artistId&albumIds&includeArtist&includeAlbum`.
pub async fn details(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let artist_id = p.i64("artistId");
    let album_ids = p.ints("albumIds");
    let include_artist = p.bool("includeArtist", false);
    let include_album = p.bool("includeAlbum", true);
    let mut queue = fresh_queue(&state).await?;
    queue.extend(pending_queue(&state).await?);
    let selected: Vec<&AlbumQueueItem> = queue
        .iter()
        .filter(|q| match (artist_id, album_ids.is_empty()) {
            (Some(id), _) => q.artist_id == Some(id),
            (None, false) => q.album_id.is_some_and(|id| album_ids.contains(&id)),
            (None, true) => true,
        })
        .collect();
    let embedded = embedded_for(&state, &selected).await?;
    Ok(Json(
        selected
            .into_iter()
            .map(|q| queue_resource(q, &embedded, include_artist, include_album))
            .collect(),
    ))
}

/// `DELETE /queue/{id}`: an empty body.
pub async fn remove(State(state): State<AppState>, Path(id): Path<i64>, uri: Uri) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    fresh_queue(&state).await?;
    if remove_pending(&state, id, p.bool("blocklist", false)).await? {
        broadcast_queue(&state);
        return Ok(Json(Value::Null));
    }
    state
        .music_downloads()
        .remove_queue_item(id, options(&p), state.now())
        .await
        .map_err(remove_error)?;
    broadcast_queue(&state);
    Ok(Json(Value::Null))
}

/// `DELETE /queue/bulk`.
pub async fn remove_many(
    State(state): State<AppState>,
    uri: Uri,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let queue = fresh_queue(&state).await?;
    let pending = pending_queue(&state).await?;
    if ids
        .iter()
        .any(|id| !queue.iter().chain(pending.iter()).any(|q| q.id == *id))
    {
        return Err(ApiError::NotFoundException);
    }
    let blocklist = p.bool("blocklist", false);
    let mut tracked = Vec::new();
    for id in ids {
        if pending.iter().any(|q| q.id == id) {
            remove_pending(&state, id, blocklist).await?;
        } else {
            tracked.push(id);
        }
    }
    let ids = tracked;
    state
        .music_downloads()
        .remove_queue_items(&ids, options(&p), state.now())
        .await
        .map_err(remove_error)?;
    broadcast_queue(&state);
    Ok(Json(json!({})))
}

/// `QueueController.Remove(pendingRelease, blocklist)`: the held release
/// blocklisted when asked, then every pending release of its artist for
/// the same album. False when the id names no held release.
async fn remove_pending(state: &AppState, id: i64, blocklist: bool) -> ApiResult<bool> {
    let pending = pending_queue(state).await?;
    let Some(item) = pending.into_iter().find(|q| q.id == id) else {
        return Ok(false);
    };
    let now = state.now();
    state
        .db()
        .call(move |conn| {
            if blocklist {
                if let Some(remote) = &item.remote {
                    unarr_core::music::downloads::pending::block_release(
                        conn,
                        remote,
                        "Pending release manually blocklisted",
                        now,
                    )?;
                }
            }
            unarr_core::music::downloads::pending::remove_pending_queue_items(conn, id)
        })
        .await?;
    Ok(true)
}

/// `POST /queue/grab/{id}`: a held release grabbed now.
pub async fn grab(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    grab_pending(&state, id).await?;
    Ok(Json(json!({})))
}

/// `POST /queue/grab/bulk`.
pub async fn grab_many(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    for id in ids {
        match grab_pending(&state, id).await {
            // The grab of one release took the others of its album with
            // it; the remaining ids are still tried.
            Err(ApiError::NotFoundException) => continue,
            other => other?,
        }
    }
    Ok(Json(json!({})))
}

/// `QueueActionController.Grab`: `DownloadReport` of the held release; the
/// grab's handler removes what was pending for its albums.
async fn grab_pending(state: &AppState, id: i64) -> ApiResult<()> {
    let item = pending_queue(state)
        .await?
        .into_iter()
        .find(|q| q.id == id)
        .ok_or(ApiError::NotFoundException)?;
    let remote = item.remote.ok_or(ApiError::NotFoundException)?;
    unarr_core::music::downloads::grab::download_report(state.music_downloads(), &remote, None, state.now())
        .await
        .map_err(|e| match e {
            unarr_core::downloads::GrabError::ReleaseDownload(m)
            | unarr_core::downloads::GrabError::ReleaseUnavailable(m) => {
                ApiError::ClientMessage(axum::http::StatusCode::CONFLICT, m)
            }
            other => crate::routes::release::grab_error(other),
        })?;
    broadcast_queue(state);
    Ok(())
}
