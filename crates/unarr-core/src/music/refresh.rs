//! Lidarr's refresh of the library from the metadata server:
//! `RefreshArtistService`, `RefreshAlbumService`, `RefreshAlbumReleaseService`
//! and `RefreshTrackService` over `RefreshEntityServiceBase`, with
//! `ArtistMetadataRepository.UpsertMany` and `MonitorNewAlbumService`.
//!
//! An entity is compared with the server's by its MusicBrainz id or one
//! of its old ids: the matched ones are updated, the new ones added, the
//! ones the server no longer has deleted (an artist or album only when no
//! file is left). What the server fetches over the network happens
//! outside the database's thread; each level is written in one call.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::metadata::{LidarrMetadata, MetadataError};
use super::remote::{self, RemoteAlbum, RemoteMetadata, RemoteRelease, RemoteTrack};
use crate::Db;

/// What a refresh changed, for the hub and the commands after it.
#[derive(Debug, Clone, PartialEq)]
pub enum LibraryEvent {
    /// `ArtistUpdatedEvent`.
    ArtistUpdated(i64),
    /// `AlbumUpdatedEvent`.
    AlbumUpdated(i64),
    /// `ArtistsDeletedEvent` of `DeleteArtist(id, true)`: the artist and
    /// its albums, read before their rows went, was gone from the server
    /// and had no file; its folder is left to remove.
    ArtistDeleted(
        Box<super::store::Artist>,
        Vec<super::store::Album>,
        super::manage::Deleted,
    ),
    /// `AlbumDeletedEvent`.
    AlbumDeleted(DeletedAlbum),
    /// `ArtistRefreshCompleteEvent`: the covers are fetched on it, from the
    /// images the server gave the artist (the row may have lost them to
    /// the album credits' metadata since).
    ArtistRefreshed(i64, serde_json::Value),
    /// `AlbumInfoRefreshedEvent`'s added albums: the artist and the
    /// albums the refresh found new.
    AlbumsAdded(i64, Vec<i64>),
}

/// What a refresh reads and where it reports.
pub struct RefreshEnv<'a> {
    pub db: &'a Db,
    pub metadata: &'a LidarrMetadata,
    pub now: DateTime<Utc>,
    pub progress: &'a (dyn Fn(String) + Sync),
}

fn stamp(now: DateTime<Utc>) -> String {
    crate::time::format_utc_precise(now)
}

/// `DateTime.MinValue` as the original stores it.
const NEVER: &str = "0001-01-01T00:00:00Z";

fn parse_time(s: Option<&str>) -> Option<DateTime<Utc>> {
    let s = s?;
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|t| t.and_utc())
        })
}

fn ids_json(ids: &[String]) -> String {
    json!(ids).to_string()
}

fn json_text(v: &Value) -> Option<String> {
    (!v.is_null()).then(|| v.to_string())
}

fn stored_strings(text: Option<String>) -> Vec<String> {
    text.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn stored_json(text: Option<String>) -> Value {
    text.and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

// --- artist metadata

/// The stored metadata row, as compared with the server's.
fn stored_metadata(conn: &Connection, foreign_id: &str) -> anyhow::Result<Option<(i64, RemoteMetadata)>> {
    Ok(conn
        .query_row(
            "SELECT id, foreign_artist_id, old_foreign_artist_ids, name, overview, disambiguation, type, status,
                    images, links, genres, ratings, aliases
               FROM artist_metadata WHERE foreign_artist_id = ?1",
            [foreign_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    RemoteMetadata {
                        foreign_artist_id: r.get(1)?,
                        old_foreign_artist_ids: stored_strings(r.get(2)?),
                        name: r.get(3)?,
                        overview: r.get(4)?,
                        disambiguation: r.get(5)?,
                        artist_type: r.get(6)?,
                        status: r.get(7)?,
                        images: stored_json(r.get(8)?),
                        links: stored_json(r.get(9)?),
                        genres: stored_json(r.get(10)?),
                        ratings: stored_json(r.get(11)?),
                        aliases: stored_json(r.get(12)?),
                    },
                ))
            },
        )
        .optional()?)
}

/// `IsPlaceholderData`: the server's stand-in for an artist it could not
/// read, which never replaces real data.
fn is_placeholder(m: &RemoteMetadata) -> bool {
    m.name.is_empty() || m.name == "[unknown]"
}

/// `ArtistMetadataRepository.UpsertMany`: each artist's metadata written
/// unless it is up to date. Returns whether a row was added or changed.
pub fn upsert_metadata(conn: &Connection, data: &[RemoteMetadata]) -> anyhow::Result<bool> {
    let mut seen = HashSet::new();
    let mut changed = false;
    for meta in data {
        if !seen.insert(meta.foreign_artist_id.clone()) {
            continue;
        }
        match stored_metadata(conn, &meta.foreign_artist_id)? {
            Some((_, existing)) if is_placeholder(meta) && !is_placeholder(&existing) => {}
            Some((_, existing)) if existing == *meta => {}
            Some((id, _)) => {
                conn.execute(
                    "UPDATE artist_metadata SET old_foreign_artist_ids = ?2, name = ?3, overview = ?4,
                         disambiguation = ?5, type = ?6, status = ?7, images = ?8, links = ?9, genres = ?10,
                         ratings = ?11, aliases = ?12, members = coalesce(members, '[]')
                     WHERE id = ?1",
                    params![
                        id,
                        ids_json(&meta.old_foreign_artist_ids),
                        meta.name,
                        meta.overview,
                        meta.disambiguation,
                        meta.artist_type,
                        meta.status,
                        meta.images.to_string(),
                        json_text(&meta.links),
                        json_text(&meta.genres),
                        json_text(&meta.ratings),
                        meta.aliases.to_string(),
                    ],
                )?;
                changed = true;
            }
            None => {
                let id = crate::store::sequence::next_id(conn, "artist_metadata")?;
                conn.execute(
                    "INSERT INTO artist_metadata (id, foreign_artist_id, old_foreign_artist_ids, name, overview,
                         disambiguation, type, status, images, links, genres, ratings, members, aliases)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, '[]', ?13)",
                    params![
                        id,
                        meta.foreign_artist_id,
                        ids_json(&meta.old_foreign_artist_ids),
                        meta.name,
                        meta.overview,
                        meta.disambiguation,
                        meta.artist_type,
                        meta.status,
                        meta.images.to_string(),
                        json_text(&meta.links),
                        json_text(&meta.genres),
                        json_text(&meta.ratings),
                        meta.aliases.to_string(),
                    ],
                )?;
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn metadata_id(conn: &Connection, foreign_id: &str) -> anyhow::Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM artist_metadata WHERE foreign_artist_id = ?1",
            [foreign_id],
            |r| r.get(0),
        )
        .optional()?)
}

// --- the stored rows a refresh compares

#[derive(Debug, Clone)]
struct LocalArtist {
    metadata_id: i64,
    foreign_artist_id: String,
    name: String,
    status: i64,
    monitor_new_items: i64,
    quality_profile_id: i64,
    metadata_profile_id: i64,
}

fn local_artist(conn: &Connection, id: i64) -> anyhow::Result<Option<LocalArtist>> {
    Ok(conn
        .query_row(
            "SELECT a.artist_metadata_id, m.foreign_artist_id, m.name, m.status,
                    a.monitor_new_items, a.quality_profile_id, a.metadata_profile_id
               FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id WHERE a.id = ?1",
            [id],
            |r| {
                Ok(LocalArtist {
                    metadata_id: r.get(0)?,
                    foreign_artist_id: r.get(1)?,
                    name: r.get(2)?,
                    status: r.get(3)?,
                    monitor_new_items: r.get(4)?,
                    quality_profile_id: r.get(5)?,
                    metadata_profile_id: r.get(6)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone)]
struct LocalAlbum {
    id: i64,
    foreign_album_id: String,
    title: String,
    release_date: Option<String>,
    last_info_sync: Option<String>,
    add_type_manual: bool,
}

const ALBUM_COLUMNS: &str = "id, foreign_album_id, title, release_date, last_info_sync, add_options";

fn album_row(r: &rusqlite::Row) -> rusqlite::Result<LocalAlbum> {
    let add_options: Option<String> = r.get(5)?;
    Ok(LocalAlbum {
        id: r.get(0)?,
        foreign_album_id: r.get(1)?,
        title: r.get(2)?,
        release_date: r.get(3)?,
        last_info_sync: r.get(4)?,
        add_type_manual: stored_json(add_options)["addType"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("manual")),
    })
}

/// `GetAlbumsForRefresh`: the artist's albums and those any of the ids
/// name.
fn albums_for_refresh(
    conn: &Connection,
    metadata_id: i64,
    ids: &[String],
) -> anyhow::Result<Vec<LocalAlbum>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ALBUM_COLUMNS} FROM albums WHERE artist_metadata_id = ?1
            OR foreign_album_id IN (SELECT value FROM json_each(?2)) ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![metadata_id, json!(ids).to_string()], album_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn files_of_album(conn: &Connection, album_id: i64) -> anyhow::Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM track_files WHERE album_id = ?1",
        [album_id],
        |r| r.get(0),
    )?)
}

// --- deletions

/// An album a refresh deleted, for its *On Album Delete*.
#[derive(Debug, Clone, PartialEq)]
pub struct DeletedAlbum {
    pub id: i64,
    /// The album and its artist, read before the rows went.
    pub read: Option<Box<(super::store::Album, super::store::Artist)>>,
    /// `AlbumDeletedEvent.DeleteFiles`.
    pub delete_files: bool,
}

impl DeletedAlbum {
    /// To call before the album's rows go.
    fn read(conn: &Connection, id: i64, delete_files: bool) -> anyhow::Result<Self> {
        let artist: Option<i64> = conn
            .query_row(
                "SELECT a.id FROM artists a JOIN albums b ON b.artist_metadata_id = a.artist_metadata_id
                  WHERE b.id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let artist = match artist {
            Some(artist) => super::store::get_artist(conn, artist)?,
            None => None,
        };
        let read = super::store::get_album(conn, id)?.zip(artist).map(Box::new);
        Ok(Self {
            id,
            read,
            delete_files,
        })
    }
}

/// `AlbumService.DeleteAlbum` with its handlers: the album, its releases
/// and their tracks; its files' rows when `delete_files` (the files
/// themselves stay: what was imported is the user's), the history kept.
pub fn delete_album_rows(conn: &Connection, album_id: i64) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM tracks WHERE album_release_id IN (SELECT id FROM album_releases WHERE album_id = ?1)",
        [album_id],
    )?;
    conn.execute("DELETE FROM album_releases WHERE album_id = ?1", [album_id])?;
    conn.execute("DELETE FROM albums WHERE id = ?1", [album_id])?;
    Ok(())
}

/// `RefreshAlbumService.DeleteEntity`: `DeleteAlbum(id, true)`.
async fn delete_album(db: &Db, album_id: i64) -> anyhow::Result<LibraryEvent> {
    db.call(move |conn| {
        let tx = conn.unchecked_transaction()?;
        let deleted = DeletedAlbum::read(&tx, album_id, true)?;
        delete_album_rows(&tx, album_id)?;
        tx.commit()?;
        Ok(LibraryEvent::AlbumDeleted(deleted))
    })
    .await
}

fn delete_release_rows(conn: &Connection, release_id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM tracks WHERE album_release_id = ?1", [release_id])?;
    conn.execute("DELETE FROM album_releases WHERE id = ?1", [release_id])?;
    Ok(())
}

// --- tracks

#[derive(Debug, Clone)]
struct LocalTrack {
    id: i64,
    foreign_track_id: String,
    track_file_id: i64,
    current: RemoteTrack,
    artist_metadata_id: i64,
    album_release_id: i64,
}

fn tracks_for_refresh(conn: &Connection, release_id: i64, ids: &[String]) -> anyhow::Result<Vec<LocalTrack>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.foreign_track_id, t.track_file_id, t.old_foreign_track_ids, t.foreign_recording_id,
                t.old_foreign_recording_ids, t.title, t.track_number, t.absolute_track_number, t.duration,
                t.medium_number, coalesce(m.foreign_artist_id, ''), t.artist_metadata_id, t.album_release_id
           FROM tracks t LEFT JOIN artist_metadata m ON m.id = t.artist_metadata_id
          WHERE t.album_release_id = ?1 OR t.foreign_track_id IN (SELECT value FROM json_each(?2))
          ORDER BY t.id",
    )?;
    let rows = stmt.query_map(params![release_id, json!(ids).to_string()], |r| {
        Ok(LocalTrack {
            id: r.get(0)?,
            foreign_track_id: r.get(1)?,
            track_file_id: r.get(2)?,
            current: RemoteTrack {
                foreign_track_id: r.get(1)?,
                old_foreign_track_ids: stored_strings(r.get(3)?),
                foreign_recording_id: r.get(4)?,
                old_foreign_recording_ids: stored_strings(r.get(5)?),
                title: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                track_number: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                absolute_track_number: r.get(8)?,
                duration: r.get(9)?,
                medium_number: r.get(10)?,
                artist_foreign_id: r.get(11)?,
            },
            artist_metadata_id: r.get(12)?,
            album_release_id: r.get(13)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn write_track(
    conn: &Connection,
    id: i64,
    release_id: i64,
    metadata_id: i64,
    track_file_id: i64,
    t: &RemoteTrack,
) -> anyhow::Result<()> {
    let title = if t.title.is_empty() { "Unknown" } else { &t.title };
    conn.execute(
        "INSERT INTO tracks (id, foreign_track_id, foreign_recording_id, album_release_id, artist_metadata_id, title,
             explicit, track_file_id, ratings, duration, medium_number, absolute_track_number, track_number,
             old_foreign_recording_ids, old_foreign_track_ids)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, '{\"votes\":0,\"value\":0}', ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (id) DO UPDATE SET foreign_track_id = ?2, foreign_recording_id = ?3, album_release_id = ?4,
             artist_metadata_id = ?5, title = ?6, track_file_id = ?7, duration = ?8, medium_number = ?9,
             absolute_track_number = ?10, track_number = ?11, old_foreign_recording_ids = ?12,
             old_foreign_track_ids = ?13",
        params![
            id,
            t.foreign_track_id,
            t.foreign_recording_id,
            release_id,
            metadata_id,
            title,
            track_file_id,
            t.duration,
            t.medium_number,
            t.absolute_track_number,
            t.track_number,
            ids_json(&t.old_foreign_recording_ids),
            ids_json(&t.old_foreign_track_ids),
        ],
    )?;
    Ok(())
}

/// `RefreshAlbumReleaseService.SortChildren` with `RefreshTrackService`:
/// the release's tracks brought in line with the server's. Returns
/// whether a track was added, changed, merged or deleted.
fn refresh_tracks(conn: &Connection, release_id: i64, remote: &[RemoteTrack]) -> anyhow::Result<bool> {
    let mut seen = HashSet::new();
    let remote: Vec<&RemoteTrack> = remote
        .iter()
        .filter(|t| seen.insert(t.foreign_track_id.clone()))
        .collect();
    let ids: Vec<String> = remote
        .iter()
        .flat_map(|t| {
            std::iter::once(t.foreign_track_id.clone()).chain(t.old_foreign_track_ids.iter().cloned())
        })
        .collect();
    let local = tracks_for_refresh(conn, release_id, &ids)?;
    let mut deleted: Vec<i64> = local.iter().map(|t| t.id).collect();
    let mut changed = false;
    let mut added: Vec<(&RemoteTrack, i64)> = Vec::new();
    // (merged track, target foreign id, its file)
    let mut merged: Vec<(i64, String, i64)> = Vec::new();
    for t in &remote {
        let metadata = metadata_id(conn, &t.artist_foreign_id)?.unwrap_or(0);
        let existing = local.iter().find(|l| l.foreign_track_id == t.foreign_track_id);
        for m in local
            .iter()
            .filter(|l| t.old_foreign_track_ids.contains(&l.foreign_track_id))
        {
            deleted.retain(|id| *id != m.id);
            merged.push((m.id, t.foreign_track_id.clone(), m.track_file_id));
        }
        match existing {
            Some(l) => {
                deleted.retain(|id| *id != l.id);
                let same =
                    l.current == **t && l.artist_metadata_id == metadata && l.album_release_id == release_id;
                if !same {
                    write_track(conn, l.id, release_id, metadata, l.track_file_id, t)?;
                    changed = true;
                }
            }
            None => added.push((t, metadata)),
        }
    }
    for (t, metadata) in added {
        let id = crate::store::sequence::next_id(conn, "tracks")?;
        write_track(conn, id, release_id, metadata, 0, t)?;
        changed = true;
    }
    for (old, target, file) in &merged {
        if *file > 0 {
            conn.execute(
                "UPDATE tracks SET track_file_id = ?2 WHERE foreign_track_id = ?1 AND track_file_id = 0",
                params![target, file],
            )?;
        }
        conn.execute("DELETE FROM tracks WHERE id = ?1", [old])?;
        changed = true;
    }
    for id in deleted {
        conn.execute("DELETE FROM tracks WHERE id = ?1", [id])?;
        changed = true;
    }
    Ok(changed)
}

// --- releases

#[derive(Debug, Clone)]
struct LocalRelease {
    id: i64,
    album_id: i64,
    foreign_release_id: String,
    monitored: bool,
    current: RemoteRelease,
}

fn releases_for_refresh(
    conn: &Connection,
    album_id: i64,
    ids: &[String],
) -> anyhow::Result<Vec<LocalRelease>> {
    let mut stmt = conn.prepare(
        "SELECT id, album_id, foreign_release_id, coalesce(track_count, 0), monitored, old_foreign_release_ids,
                title, status, label, coalesce(disambiguation, ''), country, release_date, media, duration
           FROM album_releases
          WHERE album_id = ?1 OR foreign_release_id IN (SELECT value FROM json_each(?2))
          ORDER BY id",
    )?;
    let rows = stmt.query_map(params![album_id, json!(ids).to_string()], |r| {
        Ok(LocalRelease {
            id: r.get(0)?,
            album_id: r.get(1)?,
            foreign_release_id: r.get(2)?,
            monitored: r.get(4)?,
            current: RemoteRelease {
                foreign_release_id: r.get(2)?,
                old_foreign_release_ids: stored_strings(r.get(5)?),
                title: r.get(6)?,
                status: r.get(7)?,
                label: stored_json(r.get(8)?),
                disambiguation: r.get(9)?,
                country: stored_json(r.get(10)?),
                release_date: r.get(11)?,
                media: stored_json(r.get(12)?),
                track_count: r.get(3)?,
                duration: r.get(13)?,
                monitored: r.get(4)?,
                tracks: Vec::new(),
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn write_release(
    conn: &Connection,
    id: i64,
    album_id: i64,
    monitored: bool,
    r: &RemoteRelease,
) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO album_releases (id, foreign_release_id, album_id, title, status, duration, label, disambiguation,
             country, release_date, media, track_count, monitored, old_foreign_release_ids)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT (id) DO UPDATE SET foreign_release_id = ?2, album_id = ?3, title = ?4, status = ?5,
             duration = ?6, label = ?7, disambiguation = ?8, country = ?9, release_date = ?10, media = ?11,
             track_count = ?12, monitored = ?13, old_foreign_release_ids = ?14",
        params![
            id,
            r.foreign_release_id,
            album_id,
            r.title,
            r.status,
            r.duration,
            r.label.to_string(),
            r.disambiguation,
            r.country.to_string(),
            r.release_date,
            r.media.to_string(),
            r.track_count,
            monitored,
            ids_json(&r.old_foreign_release_ids),
        ],
    )?;
    Ok(())
}

fn files_of_release(conn: &Connection, release_id: i64) -> anyhow::Result<i64> {
    Ok(conn.query_row(
        "SELECT count(DISTINCT track_file_id) FROM tracks WHERE album_release_id = ?1 AND track_file_id > 0",
        [release_id],
        |r| r.get(0),
    )?)
}

/// `RefreshAlbumService.SortChildren` and `RefreshChildren`: the album's
/// releases brought in line with the server's, one of them monitored,
/// each release's tracks refreshed. Returns whether anything changed.
fn refresh_releases(conn: &Connection, album_id: i64, remote: &[RemoteRelease]) -> anyhow::Result<bool> {
    let mut seen = HashSet::new();
    let remote: Vec<&RemoteRelease> = remote
        .iter()
        .filter(|r| seen.insert(r.foreign_release_id.clone()))
        .collect();
    let ids: Vec<String> = remote
        .iter()
        .flat_map(|r| {
            std::iter::once(r.foreign_release_id.clone()).chain(r.old_foreign_release_ids.iter().cloned())
        })
        .collect();
    let local = releases_for_refresh(conn, album_id, &ids)?;
    // The files of a release that was another album's move with it.
    for release in local.iter().filter(|r| r.album_id != album_id) {
        conn.execute(
            "UPDATE track_files SET album_id = ?1
              WHERE id IN (SELECT track_file_id FROM tracks WHERE album_release_id = ?2 AND track_file_id > 0)",
            params![album_id, release.id],
        )?;
    }
    let mut deleted: Vec<i64> = local.iter().map(|r| r.id).collect();
    let mut merged: Vec<i64> = Vec::new();
    // (id, remote, monitored, new) of the releases kept.
    let mut future: Vec<(i64, &RemoteRelease, bool, bool)> = Vec::new();
    for r in &remote {
        for m in local
            .iter()
            .filter(|l| r.old_foreign_release_ids.contains(&l.foreign_release_id))
        {
            deleted.retain(|id| *id != m.id);
            merged.push(m.id);
        }
        match local
            .iter()
            .find(|l| l.foreign_release_id == r.foreign_release_id)
        {
            Some(l) => {
                deleted.retain(|id| *id != l.id);
                future.push((l.id, r, l.monitored, false));
            }
            None => future.push((0, r, r.monitored, true)),
        }
    }
    let mut changed = false;
    // `AddChildren`, in the server's order.
    for entry in future.iter_mut().filter(|e| e.3) {
        entry.0 = crate::store::sequence::next_id(conn, "album_releases")?;
        write_release(conn, entry.0, album_id, entry.2, entry.1)?;
        changed = true;
    }
    // `MonitorSingleRelease` of the releases kept: the monitored ones (all
    // when none is), the one with the most files, then the most tracks.
    let mut candidates: Vec<usize> = (0..future.len()).filter(|i| future[*i].2).collect();
    if candidates.is_empty() {
        candidates = (0..future.len()).collect();
    }
    let mut best: Option<(usize, i64, i64)> = None;
    for i in candidates {
        let files = files_of_release(conn, future[i].0)?;
        let tracks = future[i].1.track_count;
        if best.is_none_or(|(_, f, t)| (files, tracks) > (f, t)) {
            best = Some((i, files, tracks));
        }
    }
    for (i, entry) in future.iter_mut().enumerate() {
        entry.2 = Some(i) == best.map(|b| b.0);
    }
    // The releases kept: their metadata, the monitored flag, their tracks.
    for (id, r, monitored, _) in &future {
        let old = local.iter().find(|l| l.id == *id);
        let mut current = (*r).clone();
        current.tracks = Vec::new();
        current.monitored = *monitored;
        if !old.is_some_and(|l| l.current == current && l.album_id == album_id) {
            write_release(conn, *id, album_id, *monitored, r)?;
            // `UpdateEntity`: a change of the server's data, not of the
            // monitored release.
            changed |= old.is_some_and(|l| {
                let mut metadata = l.current.clone();
                metadata.monitored = *monitored;
                metadata != current
            });
        }
        changed |= refresh_tracks(conn, *id, &r.tracks)?;
    }
    for id in merged.iter().chain(deleted.iter()) {
        delete_release_rows(conn, *id)?;
        changed = true;
    }
    Ok(changed)
}

// --- albums

/// What `album/{id}` answered, mapped.
pub struct AlbumInfo {
    pub album: RemoteAlbum,
    pub artists: Vec<RemoteMetadata>,
}

/// `GetAlbumInfo`: `None` when the server does not know the album.
pub async fn album_info(
    metadata: &LidarrMetadata,
    foreign_id: &str,
) -> Result<Option<AlbumInfo>, MetadataError> {
    Ok(metadata.entity("album", foreign_id).await?.map(|r| {
        let (album, artists) = remote::map_album_info(&r);
        AlbumInfo { album, artists }
    }))
}

/// The columns `UseMetadataFrom` writes, with the album's artist and its
/// last refresh.
fn update_album_metadata(
    conn: &Connection,
    id: i64,
    metadata_id: i64,
    a: &RemoteAlbum,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE albums SET foreign_album_id = ?2, old_foreign_album_ids = ?3, title = ?4,
             overview = CASE WHEN trim(coalesce(?5, '')) = '' THEN overview ELSE ?5 END,
             disambiguation = ?6, release_date = ?7,
             images = CASE WHEN ?8 = '[]' THEN images ELSE ?8 END,
             links = ?9, genres = ?10, album_type = ?11, secondary_types = ?12, ratings = ?13, clean_title = ?14,
             artist_metadata_id = ?15, last_info_sync = ?16
         WHERE id = ?1",
        params![
            id,
            a.foreign_album_id,
            ids_json(&a.old_foreign_album_ids),
            if a.title.is_empty() { "Unknown" } else { &a.title },
            a.overview,
            a.disambiguation,
            a.release_date,
            a.images.to_string(),
            json_text(&a.links),
            json_text(&a.genres),
            a.album_type,
            a.secondary_types.to_string(),
            a.ratings.to_string(),
            a.clean_title,
            metadata_id,
            stamp(now),
        ],
    )?;
    Ok(())
}

/// `RefreshAlbumService.RefreshEntityInfo` for one album; `listed` is the
/// artist's albums when the refresh comes from the artist's (an album the
/// artist no longer lists is deleted unless it has files or was added by
/// hand). Returns whether the album changed.
pub async fn refresh_album(
    env: &RefreshEnv<'_>,
    album_id: i64,
    listed: Option<&[RemoteAlbum]>,
    events: &mut Vec<LibraryEvent>,
) -> anyhow::Result<bool> {
    let Some(local) = env
        .db
        .call(move |conn| {
            Ok(conn
                .query_row(
                    &format!("SELECT {ALBUM_COLUMNS} FROM albums WHERE id = ?1"),
                    [album_id],
                    album_row,
                )
                .optional()?)
        })
        .await?
    else {
        return Ok(false);
    };
    (env.progress)(format!(
        "Updating Info for Album '{}' [{}]",
        local.title, local.foreign_album_id
    ));
    let should_delete = |db: &Db| {
        let manual = local.add_type_manual;
        let db = db.clone();
        async move {
            let files = db.call(move |conn| files_of_album(conn, album_id)).await?;
            anyhow::Ok(!manual && files == 0)
        }
    };
    if let Some(list) = listed {
        let named = list.iter().any(|a| {
            a.foreign_album_id == local.foreign_album_id
                || a.old_foreign_album_ids.contains(&local.foreign_album_id)
        });
        if !named && should_delete(env.db).await? {
            tracing::warn!("Album {} not found in metadata and is being deleted", local.title);
            events.push(delete_album(env.db, album_id).await?);
            return Ok(false);
        }
    }
    let info = match album_info(env.metadata, &local.foreign_album_id).await {
        Ok(Some(info)) if !info.album.releases.is_empty() => Some(info),
        Ok(_) => None,
        Err(e) => return Err(e.into()),
    };
    let Some(info) = info else {
        if should_delete(env.db).await? {
            tracing::warn!("Album {} not found in metadata and is being deleted", local.title);
            events.push(delete_album(env.db, album_id).await?);
        } else {
            tracing::error!(
                "Album {} was not found, it may have been removed from Metadata sources.",
                local.title
            );
        }
        return Ok(false);
    };
    let now = env.now;
    let (id, merged) = env
        .db
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            // `DeleteMany` raises the event with the files not deleted.
            let mut merged = None;
            upsert_metadata(&tx, &info.artists)?;
            let artist_metadata = metadata_id(&tx, &info.album.artist_foreign_id)?.unwrap_or(0);
            // `IsMerge`: the server answers under another id. The album
            // takes it when no other album has it.
            let target = (info.album.foreign_album_id != local.foreign_album_id)
                .then(|| {
                    tx.query_row(
                        "SELECT id FROM albums WHERE foreign_album_id = ?1",
                        [&info.album.foreign_album_id],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()
                })
                .transpose()?
                .flatten();
            let id = match target {
                Some(target) => {
                    // `MergeEntity`: the releases, files and history go to
                    // the album that has the id; this one is deleted.
                    merged = Some(DeletedAlbum::read(&tx, album_id, false)?);
                    tx.execute(
                        "UPDATE album_releases SET album_id = ?1 WHERE album_id = ?2",
                        [target, album_id],
                    )?;
                    tx.execute(
                        "UPDATE track_files SET album_id = ?1 WHERE album_id = ?2",
                        [target, album_id],
                    )?;
                    tx.execute(
                        "UPDATE history SET album_id = ?1 WHERE album_id = ?2",
                        [target, album_id],
                    )?;
                    tx.execute("DELETE FROM albums WHERE id = ?1", [album_id])?;
                    target
                }
                None => album_id,
            };
            update_album_metadata(&tx, id, artist_metadata, &info.album, now)?;
            refresh_releases(&tx, id, &info.album.releases)?;
            tx.commit()?;
            Ok((id, merged))
        })
        .await?;
    events.extend(merged.map(LibraryEvent::AlbumDeleted));
    // `UpdateEntity`'s memberwise comparison never finds the album the
    // server answered equal to the stored one (their lazy-loaded members
    // differ): a refreshed album is always updated.
    events.push(LibraryEvent::AlbumUpdated(id));
    Ok(true)
}

/// `CheckIfAlbumShouldBeRefreshed`.
fn album_should_refresh(album: &LocalAlbum, now: DateTime<Utc>) -> bool {
    let synced = parse_time(album.last_info_sync.as_deref()).unwrap_or(DateTime::<Utc>::MIN_UTC);
    if synced < now - Duration::days(60) {
        return true;
    }
    if synced >= now - Duration::hours(12) {
        return false;
    }
    parse_time(album.release_date.as_deref()).is_some_and(|d| d > now - Duration::days(30))
}

// --- artists

/// `MonitorNewAlbumService.ShouldMonitorNewAlbum`: `monitor_new_items` is
/// `NewItemMonitorTypes` (0 all, 1 none, 2 new).
pub fn should_monitor_new_album(
    release_date: Option<&str>,
    existing: &[Option<String>],
    monitor_new_items: i64,
) -> bool {
    match monitor_new_items {
        1 => false,
        2 => {
            let newest = existing.iter().filter_map(|d| parse_time(d.as_deref())).max();
            match (parse_time(release_date), newest) {
                (None, None) => true,
                (None, Some(_)) => false,
                (Some(_), None) => true,
                (Some(d), Some(newest)) => d >= newest,
            }
        }
        _ => true,
    }
}

fn insert_album_summary(
    conn: &Connection,
    a: &RemoteAlbum,
    metadata_id: i64,
    profile_id: i64,
    monitored: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<i64> {
    let id = crate::store::sequence::next_id(conn, "albums")?;
    conn.execute(
        "INSERT INTO albums (id, foreign_album_id, artist_metadata_id, title, clean_title, overview, disambiguation,
             images, links, genres, ratings, monitored, any_release_ok, profile_id, album_type, secondary_types,
             release_date, added, add_options, last_info_sync, old_foreign_album_ids)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?14, ?15, ?16, ?17,
             '{\"addType\":\"automatic\",\"searchForNewAlbum\":false}', ?18, ?19)",
        params![
            id,
            a.foreign_album_id,
            metadata_id,
            if a.title.is_empty() { "Unknown" } else { &a.title },
            a.clean_title,
            a.overview.as_deref().unwrap_or(""),
            a.disambiguation,
            a.images.to_string(),
            json_text(&a.links),
            json_text(&a.genres),
            a.ratings.to_string(),
            monitored,
            profile_id,
            a.album_type,
            a.secondary_types.to_string(),
            a.release_date,
            stamp(now),
            NEVER,
            ids_json(&a.old_foreign_album_ids),
        ],
    )?;
    Ok(id)
}

/// `GetArtistInfo`: the artist's metadata and the albums its profile
/// allows. `None` when the server does not know the artist.
pub async fn artist_info(
    db: &Db,
    metadata: &LidarrMetadata,
    foreign_id: &str,
    metadata_profile_id: i64,
) -> Result<Option<(RemoteMetadata, Vec<RemoteAlbum>)>, MetadataError> {
    let Some(r) = metadata.entity("artist", foreign_id).await? else {
        return Ok(None);
    };
    let profiles = db
        .call(|conn| super::store::list_metadata_profiles(conn))
        .await
        .map_err(|e| MetadataError::Unavailable(e.to_string()))?;
    let profile = profiles
        .iter()
        .find(|p| p.id == metadata_profile_id)
        .or(profiles.first())
        .cloned();
    let filter = profile.map(|p| remote::ProfileFilter::of(&p));
    Ok(Some(match filter {
        Some(f) => remote::map_artist_info(&r, &f),
        None => (remote::map_metadata(&r), Vec::new()),
    }))
}

/// `RefreshArtistService.RefreshEntityInfo` for one artist: its metadata,
/// its albums (added, updated or deleted), each album refreshed when
/// `force_albums` or when it is due. Returns whether the artist changed.
pub async fn refresh_artist(
    env: &RefreshEnv<'_>,
    artist_id: i64,
    force_albums: bool,
    events: &mut Vec<LibraryEvent>,
) -> anyhow::Result<bool> {
    let Some(local) = env.db.call(move |conn| local_artist(conn, artist_id)).await? else {
        anyhow::bail!("Artist with ID {artist_id} does not exist");
    };
    (env.progress)(format!(
        "Updating Info for Artist '{}' [{}]",
        local.name, local.foreign_artist_id
    ));
    let info = artist_info(
        env.db,
        env.metadata,
        &local.foreign_artist_id,
        local.metadata_profile_id,
    )
    .await?;
    let Some((metadata, albums)) = info else {
        // `ArtistNotFoundException`: marked deleted, then deleted when it
        // has no file.
        let local2 = local.clone();
        let files = env
            .db
            .call(move |conn| {
                if local2.status != -1 {
                    conn.execute(
                        "UPDATE artist_metadata SET status = -1 WHERE id = ?1",
                        [local2.metadata_id],
                    )?;
                }
                Ok(conn.query_row(
                    "SELECT count(*) FROM track_files f JOIN albums b ON b.id = f.album_id
                      WHERE b.artist_metadata_id = ?1",
                    [local2.metadata_id],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await?;
        if local.status != -1 {
            events.push(LibraryEvent::ArtistUpdated(artist_id));
        }
        tracing::error!(
            "Artist '{}' (mbid {}) was not found, it may have been removed from MusicBrainz.",
            local.name,
            local.foreign_artist_id
        );
        if files == 0 {
            tracing::warn!("Artist {} not found in metadata and is being deleted", local.name);
            let artist = env
                .db
                .call(move |conn| {
                    let tx = conn.unchecked_transaction()?;
                    let artist = super::store::get_artist(&tx, artist_id)?;
                    let albums = super::store::albums_of_metadata(&tx, local2.metadata_id)?;
                    let mut deleted = super::manage::Deleted::default();
                    super::manage::delete_artist(&tx, artist_id, true, false, &mut deleted)?;
                    deleted.note_remaining(&tx)?;
                    tx.commit()?;
                    Ok(artist.map(|a| (a, albums, deleted)))
                })
                .await?;
            if let Some((artist, albums, deleted)) = artist {
                events.push(LibraryEvent::ArtistDeleted(Box::new(artist), albums, deleted));
            }
        }
        return Ok(false);
    };
    let now = env.now;
    let local2 = local.clone();
    let remote_albums = albums.clone();
    let images = metadata.images.clone();
    // The artist and its list of albums, in one call.
    let (mut updated, to_refresh) = env
        .db
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut updated = upsert_metadata(&tx, std::slice::from_ref(&metadata))?;
            let remote_metadata_id =
                metadata_id(&tx, &metadata.foreign_artist_id)?.unwrap_or(local2.metadata_id);
            if remote_metadata_id != local2.metadata_id {
                // `MoveEntity`: the artist takes the server's id, and an
                // exclusion of the old id follows it.
                tx.execute(
                    "UPDATE artists SET artist_metadata_id = ?2 WHERE id = ?1",
                    [artist_id, remote_metadata_id],
                )?;
                tx.execute(
                    "UPDATE import_list_exclusions SET foreign_id = ?2 WHERE foreign_id = ?1",
                    params![local2.foreign_artist_id, metadata.foreign_artist_id],
                )?;
                updated = true;
            }
            let clean = super::parser::clean_artist_name(&metadata.name);
            let sort = super::parser::normalize_title(&metadata.name);
            tx.execute(
                "UPDATE artists SET clean_name = ?2, sort_name = ?3, last_info_sync = ?4 WHERE id = ?1",
                params![artist_id, clean, sort, stamp(now)],
            )?;
            // `GetRemoteChildren`: distinct, without the excluded.
            let excluded: HashSet<String> = super::store::list_import_list_exclusions(&tx)?
                .into_iter()
                .map(|e| e.foreign_id)
                .collect();
            let mut seen = HashSet::new();
            let remote: Vec<&RemoteAlbum> = remote_albums
                .iter()
                .filter(|a| seen.insert(a.foreign_album_id.clone()))
                .filter(|a| {
                    !excluded.contains(&a.foreign_album_id)
                        && !a.old_foreign_album_ids.iter().any(|o| excluded.contains(o))
                })
                .collect();
            let ids: Vec<String> = remote
                .iter()
                .flat_map(|a| {
                    std::iter::once(a.foreign_album_id.clone()).chain(a.old_foreign_album_ids.iter().cloned())
                })
                .collect();
            let local_albums = albums_for_refresh(&tx, remote_metadata_id, &ids)?;
            let mut deleted: Vec<LocalAlbum> = local_albums.clone();
            let mut merged: Vec<LocalAlbum> = Vec::new();
            let mut kept: Vec<LocalAlbum> = Vec::new();
            let mut added: Vec<&RemoteAlbum> = Vec::new();
            for a in &remote {
                for m in local_albums
                    .iter()
                    .filter(|l| a.old_foreign_album_ids.contains(&l.foreign_album_id))
                {
                    deleted.retain(|d| d.id != m.id);
                    merged.push(m.clone());
                }
                match local_albums
                    .iter()
                    .find(|l| l.foreign_album_id == a.foreign_album_id)
                {
                    Some(l) => {
                        deleted.retain(|d| d.id != l.id);
                        tx.execute(
                            "UPDATE albums SET artist_metadata_id = ?2 WHERE id = ?1",
                            [l.id, remote_metadata_id],
                        )?;
                        kept.push(l.clone());
                    }
                    None => added.push(a),
                }
            }
            // `ProcessChildren`: whether each new album is monitored, by the
            // release dates of the albums kept.
            let existing_dates: Vec<Option<String>> = kept.iter().map(|a| a.release_date.clone()).collect();
            let mut new_albums = Vec::new();
            for a in added {
                let monitored = should_monitor_new_album(
                    a.release_date.as_deref(),
                    &existing_dates,
                    local2.monitor_new_items,
                );
                let id = insert_album_summary(
                    &tx,
                    a,
                    remote_metadata_id,
                    local2.quality_profile_id,
                    monitored,
                    now,
                )?;
                new_albums.push(id);
            }
            tx.commit()?;
            // `localChildren.All`: up to date, added, updated, merged,
            // deleted; each refreshed when forced or due.
            let mut all: Vec<(i64, bool)> = Vec::new();
            for id in &new_albums {
                all.push((*id, true));
            }
            for a in kept.iter().chain(merged.iter()).chain(deleted.iter()) {
                all.push((a.id, force_albums || album_should_refresh(a, now)));
            }
            Ok((updated, (all, new_albums)))
        })
        .await?;
    let (to_refresh, new_albums) = to_refresh;
    for (id, refresh) in to_refresh {
        if !refresh {
            continue;
        }
        match refresh_album(env, id, Some(&albums), events).await {
            Ok(changed) => updated |= changed,
            Err(e) => tracing::error!("Couldn't refresh info for Album {id}: {e:#}"),
        }
    }
    if !new_albums.is_empty() {
        events.push(LibraryEvent::AlbumsAdded(artist_id, new_albums));
    }
    if updated {
        events.push(LibraryEvent::ArtistUpdated(artist_id));
    }
    events.push(LibraryEvent::ArtistRefreshed(artist_id, images));
    Ok(updated)
}

/// `ArtistService.DeleteArtist`'s rows: the artist, its albums with their
/// releases and tracks, its files' rows. The metadata row stays, as the
/// original keeps it for the albums of others that credit the artist.
pub fn delete_artist_rows(conn: &Connection, artist_id: i64) -> anyhow::Result<()> {
    let metadata: Option<i64> = conn
        .query_row(
            "SELECT artist_metadata_id FROM artists WHERE id = ?1",
            [artist_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(metadata) = metadata else {
        return Ok(());
    };
    let albums: Vec<i64> = conn
        .prepare("SELECT id FROM albums WHERE artist_metadata_id = ?1")?
        .query_map([metadata], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for album in albums {
        conn.execute("DELETE FROM track_files WHERE album_id = ?1", [album])?;
        delete_album_rows(conn, album)?;
    }
    conn.execute("DELETE FROM artists WHERE id = ?1", [artist_id])?;
    Ok(())
}

/// `CheckIfArtistShouldBeRefreshed`.
pub fn artist_should_refresh(conn: &Connection, artist_id: i64, now: DateTime<Utc>) -> anyhow::Result<bool> {
    let row: Option<(Option<String>, i64, i64)> = conn
        .query_row(
            "SELECT a.last_info_sync, m.status, a.artist_metadata_id FROM artists a
               JOIN artist_metadata m ON m.id = a.artist_metadata_id WHERE a.id = ?1",
            [artist_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((synced, status, metadata)) = row else {
        return Ok(false);
    };
    let Some(synced) = parse_time(synced.as_deref()) else {
        return Ok(true);
    };
    if synced < now - Duration::days(30) {
        return Ok(true);
    }
    if synced >= now - Duration::hours(12) {
        return Ok(false);
    }
    if status != 1 && synced < now - Duration::days(2) {
        return Ok(true);
    }
    let last: Option<String> = conn.query_row(
        "SELECT max(release_date) FROM albums WHERE artist_metadata_id = ?1",
        [metadata],
        |r| r.get(0),
    )?;
    Ok(parse_time(last.as_deref()).is_some_and(|d| d > now - Duration::days(30)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_albums_are_monitored_as_the_artist_asks() {
        let existing = vec![Some("2020-01-01T00:00:00Z".to_string())];
        assert!(should_monitor_new_album(None, &existing, 0));
        assert!(!should_monitor_new_album(
            Some("2021-01-01T00:00:00Z"),
            &existing,
            1
        ));
        assert!(should_monitor_new_album(
            Some("2021-01-01T00:00:00Z"),
            &existing,
            2
        ));
        assert!(!should_monitor_new_album(
            Some("2019-01-01T00:00:00Z"),
            &existing,
            2
        ));
        assert!(!should_monitor_new_album(None, &existing, 2));
        assert!(should_monitor_new_album(None, &[], 2));
    }
}
