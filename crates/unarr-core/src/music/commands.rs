//! What Lidarr's commands do, after its `RssSyncService`,
//! `AlbumSearchService` and `ArtistSearchService`. The command queue, its
//! workers and the scheduler are `crate::commands`, shared; they call in
//! here for the commands whose work is about music.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::db::Db;
use crate::indexers::IndexerService;
use crate::music::downloads::{pending, process_decisions, MusicDownloads, ProcessedAlbums};
use crate::music::search::MusicSearchService;
use crate::music::store;

/// What the runtime needs of Lidarr.
#[derive(Clone)]
pub struct MusicSide {
    pub downloads: Arc<MusicDownloads>,
    pub search: MusicSearchService,
    pub indexers: IndexerService,
    /// The application's own HTTP client, for its lookups.
    pub http: Option<reqwest::Client>,
    /// The same, following no redirect, for its notifications (see
    /// [`crate::movies::commands::MovieSide::notification_http`]).
    pub notification_http: Option<reqwest::Client>,
}

/// What a command did that its caller acts on.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub grabbed: usize,
    pub pending_changed: bool,
}

impl Outcome {
    fn add(&mut self, processed: &ProcessedAlbums) {
        self.grabbed += processed.grabbed.len();
        self.pending_changed |= !processed.pending.is_empty();
    }
}

/// `RssSyncService.Sync`.
pub async fn rss_sync(
    side: &MusicSide,
    db: &Db,
    now: DateTime<Utc>,
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    progress("Starting RSS Sync".into());
    let mut reports = side.search.fetch_recent(now).await?;
    reports.extend(db.call(|conn| pending::get_pending(conn)).await?);
    let count = reports.len();
    let decisions = side.search.decide_rss(reports, false, now).await?;
    let processed = process_decisions(&side.downloads, decisions, now).await?;
    let mut message = format!(
        "RSS Sync Completed. Reports found: {}, Reports grabbed: {}",
        count,
        processed.grabbed.len()
    );
    if !processed.pending.is_empty() {
        message.push_str(&format!(", Reports pending: {}", processed.pending.len()));
    }
    progress(message);
    let mut outcome = Outcome::default();
    outcome.add(&processed);
    let rejected = processed.rejected;
    outcome.pending_changed |= db
        .call(move |conn| pending::remove_rejected(conn, &rejected))
        .await?;
    Ok(outcome)
}

/// `Execute(AlbumSearchCommand)`: each album in turn.
pub async fn album_search(
    side: &MusicSide,
    album_ids: &[i64],
    user_invoked: bool,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    let mut outcome = Outcome::default();
    for album_id in album_ids {
        let now = clock();
        let decisions = side
            .search
            .album_search(*album_id, user_invoked, false, now)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let processed = process_decisions(&side.downloads, decisions, now).await?;
        progress(format!(
            "Album search completed. {} reports downloaded.",
            processed.grabbed.len()
        ));
        outcome.add(&processed);
    }
    Ok(outcome)
}

/// `Execute(ArtistSearchCommand)`.
pub async fn artist_search(
    side: &MusicSide,
    artist_id: i64,
    user_invoked: bool,
    now: DateTime<Utc>,
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    let decisions = side
        .search
        .artist_search(artist_id, user_invoked, false, now)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let processed = process_decisions(&side.downloads, decisions, now).await?;
    progress(format!(
        "Artist search completed. {} reports downloaded.",
        processed.grabbed.len()
    ));
    let mut outcome = Outcome::default();
    outcome.add(&processed);
    Ok(outcome)
}

/// `SearchForBulkAlbums`: the albums one after the other, the one searched
/// longest ago first, each at its own time (as
/// [`crate::movies::commands::search_bulk`]).
pub(crate) async fn search_bulk(
    side: &MusicSide,
    mut albums: Vec<store::Album>,
    user_invoked: bool,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    progress(format!("Performing missing search for {} albums", albums.len()));
    albums.sort_by(|a, b| {
        let key = |x: &store::Album| x.last_search_time.clone().unwrap_or_default();
        key(a).cmp(&key(b))
    });
    let mut outcome = Outcome::default();
    for album in &albums {
        let now = clock();
        let decisions = match side.search.album_search(album.id, user_invoked, false, now).await {
            Ok(d) => d,
            Err(e) => {
                tracing::error!(album = album.id, error = %e, "unable to search for album");
                continue;
            }
        };
        outcome.add(&process_decisions(&side.downloads, decisions, now).await?);
    }
    progress(format!(
        "Completed search for {} albums. {} reports downloaded.",
        albums.len(),
        outcome.grabbed
    ));
    Ok(outcome)
}

/// The monitored albums of monitored artists that `wanted` picks, without
/// those the queue holds, by id.
async fn wanted(
    side: &MusicSide,
    db: &Db,
    artist_id: Option<i64>,
    cutoff: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<store::Album>> {
    let queued: Vec<i64> = side.downloads.queue().iter().filter_map(|q| q.album_id).collect();
    db.call(move |conn| wanted_albums(conn, &queued, artist_id, cutoff, now))
        .await
}

/// The albums of the missing list (`cutoff` false) or of the cutoff-unmet
/// one (true), monitored, of monitored artists, without `queued`, by id.
pub(crate) fn wanted_albums(
    conn: &rusqlite::Connection,
    queued: &[i64],
    artist_id: Option<i64>,
    cutoff: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<store::Album>> {
    let now_text = crate::time::format_utc(now);
    // `+t.track_file_id`: each album's tracks by their release, not by
    // the index of every track without a file (see
    // `music::decision::albums_missing_tracks`).
    let filter = if cutoff {
        "WHERE b.monitored = 1 AND a.monitored = 1 AND EXISTS (SELECT 1 FROM track_files f WHERE f.album_id = b.id)"
    } else {
        "WHERE b.monitored = 1 AND a.monitored = 1 AND b.release_date <= ?1 AND EXISTS (
            SELECT 1 FROM tracks t JOIN album_releases r ON r.id = t.album_release_id
             WHERE r.album_id = b.id AND r.monitored = 1 AND +t.track_file_id = 0)"
    };
    let albums = if cutoff {
        store::albums_where(conn, &format!("{filter} ORDER BY b.id"), [])?
    } else {
        store::albums_where(conn, &format!("{filter} ORDER BY b.id"), [now_text])?
    };
    let profiles = crate::store::catalog::list_quality_profiles(conn)?;
    let artists = store::list_artists(conn)?;
    let mut out = Vec::new();
    for album in albums {
        if queued.contains(&album.id) || artist_id.is_some_and(|id| id != album.artist_id) {
            continue;
        }
        if cutoff {
            let Some(profile) = artists
                .iter()
                .find(|a| a.id == album.artist_id)
                .and_then(|a| profiles.iter().find(|p| p.id == a.quality_profile_id))
            else {
                continue;
            };
            let files = store::track_files_where(conn, "WHERE f.album_id = ?1", [album.id])?;
            let below = files.iter().any(|f| {
                crate::profile::quality_cutoff_not_met(
                    profile,
                    crate::music::decision::quality_of(&f.quality).quality_id,
                )
            });
            if !below {
                continue;
            }
        }
        out.push(album);
    }
    Ok(out)
}

/// `Execute(MissingAlbumSearchCommand)`.
pub async fn missing_album_search(
    side: &MusicSide,
    db: &Db,
    artist_id: Option<i64>,
    user_invoked: bool,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    let albums = wanted(side, db, artist_id, false, clock()).await?;
    search_bulk(side, albums, user_invoked, clock, progress).await
}

/// `Execute(CutoffUnmetAlbumSearchCommand)`.
pub async fn cutoff_unmet_album_search(
    side: &MusicSide,
    db: &Db,
    artist_id: Option<i64>,
    user_invoked: bool,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
    progress: &(dyn Fn(String) + Sync),
) -> anyhow::Result<Outcome> {
    let albums = wanted(side, db, artist_id, true, clock()).await?;
    search_bulk(side, albums, user_invoked, clock, progress).await
}
