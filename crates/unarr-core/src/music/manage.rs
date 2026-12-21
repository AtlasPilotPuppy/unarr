//! Lidarr's library edited: artists and albums added (`AddArtistService`,
//! `AddAlbumService`), the monitoring an add asks for once the artist is
//! scanned (`AlbumMonitoredService`), and deletions with their handlers
//! (the rows, the files when asked, the import list exclusions).

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::remote::{RemoteAlbum, RemoteMetadata};
use crate::store::config::MediaManagementConfig;

/// `MonitorTypes` by its API name.
pub fn monitor_type(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "future" => "future",
        "missing" => "missing",
        "existing" => "existing",
        "latest" => "latest",
        "first" => "first",
        "none" => "none",
        "unknown" => "unknown",
        _ => "all",
    }
}

/// `NewItemMonitorTypes` (0 all, 1 none, 2 new) by its API name.
pub fn new_item_monitor(name: &str) -> i64 {
    match name.to_ascii_lowercase().as_str() {
        "none" => 1,
        "new" => 2,
        _ => 0,
    }
}

/// What an artist is added with: the user's side of it.
#[derive(Debug, Clone)]
pub struct NewArtist {
    pub path: String,
    pub monitored: bool,
    pub monitor_new_items: i64,
    pub quality_profile_id: i64,
    pub metadata_profile_id: i64,
    pub tags: Vec<i64>,
    /// `AddArtistOptions` as the original stores it, `None` for none.
    pub add_options: Option<Value>,
}

/// `ArtistService.AddArtist`'s rows: the metadata upserted, the artist
/// inserted. Returns the artist's id.
pub fn insert_artist(
    conn: &Connection,
    metadata: &RemoteMetadata,
    new: &NewArtist,
    now: DateTime<Utc>,
) -> anyhow::Result<i64> {
    super::refresh::upsert_metadata(conn, std::slice::from_ref(metadata))?;
    let metadata_id: i64 = conn.query_row(
        "SELECT id FROM artist_metadata WHERE foreign_artist_id = ?1",
        [&metadata.foreign_artist_id],
        |r| r.get(0),
    )?;
    let id = crate::store::sequence::next_id(conn, "artists")?;
    conn.execute(
        "INSERT INTO artists (id, artist_metadata_id, clean_name, sort_name, path, monitored, monitor_new_items,
             quality_profile_id, metadata_profile_id, tags, added, add_options, last_info_sync)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)",
        params![
            id,
            metadata_id,
            super::parser::clean_artist_name(&metadata.name),
            super::parser::normalize_title(&metadata.name).to_lowercase(),
            new.path,
            new.monitored,
            new.monitor_new_items,
            new.quality_profile_id,
            new.metadata_profile_id,
            json!(new.tags).to_string(),
            crate::time::format_utc_precise(now),
            new.add_options.as_ref().map(Value::to_string),
        ],
    )?;
    Ok(id)
}

/// Whether a path is an artist's already (`ArtistPathExists`).
pub fn artist_path_exists(conn: &Connection, path: &str) -> anyhow::Result<bool> {
    Ok(super::store::all_artist_paths(conn)?
        .iter()
        .any(|(_, p)| crate::mediafiles::path_equals(p, path)))
}

/// `AddArtistService.SetPropertiesAndValidate`'s path: the root folder and
/// the artist's folder, with the disambiguation then a number when the
/// path is taken.
pub fn new_artist_path(conn: &Connection, root: &str, metadata: &RemoteMetadata) -> anyhow::Result<String> {
    let naming = super::store::naming(conn)?;
    let folder = super::naming::artist_folder(
        &metadata.name,
        metadata.genres.get(0).and_then(Value::as_str),
        &metadata.foreign_artist_id,
        metadata.disambiguation.as_deref(),
        &naming,
    );
    let mut path = format!("{}/{folder}", root.trim_end_matches('/'));
    if artist_path_exists(conn, &path)? {
        if let Some(d) = metadata
            .disambiguation
            .as_deref()
            .filter(|d| !d.trim().is_empty())
        {
            path.push_str(&format!(" ({d})"));
        }
        if artist_path_exists(conn, &path)? {
            let base = path.clone();
            let mut i = 0;
            loop {
                i += 1;
                path = format!("{base} ({i})");
                if !artist_path_exists(conn, &path)? {
                    break;
                }
            }
        }
    }
    Ok(path)
}

/// `AlbumService.AddAlbum`'s row: an album added by hand (`AddType`
/// manual) under an artist's metadata, its releases left to the refresh.
#[allow(clippy::too_many_arguments)]
pub fn insert_album(
    conn: &Connection,
    album: &RemoteAlbum,
    metadata_id: i64,
    profile_id: i64,
    monitored: bool,
    any_release_ok: bool,
    search_for_new_album: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<i64> {
    let id = crate::store::sequence::next_id(conn, "albums")?;
    conn.execute(
        "INSERT INTO albums (id, foreign_album_id, artist_metadata_id, title, clean_title, overview, disambiguation,
             images, links, genres, ratings, monitored, any_release_ok, profile_id, album_type, secondary_types,
             release_date, added, add_options, last_info_sync, old_foreign_album_ids)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL, ?20)",
        params![
            id,
            album.foreign_album_id,
            metadata_id,
            album.title,
            album.clean_title,
            album.overview.as_deref().unwrap_or(""),
            album.disambiguation,
            album.images.to_string(),
            (!album.links.is_null()).then(|| album.links.to_string()),
            album.genres.to_string(),
            album.ratings.to_string(),
            monitored,
            any_release_ok,
            profile_id,
            album.album_type,
            album.secondary_types.to_string(),
            album.release_date,
            crate::time::format_utc_precise(now),
            json!({"addType": "manual", "searchForNewAlbum": search_for_new_album}).to_string(),
            json!(album.old_foreign_album_ids).to_string(),
        ],
    )?;
    // `AddAlbumService`: the album and its artist are no longer excluded.
    conn.execute(
        "DELETE FROM import_list_exclusions WHERE foreign_id = ?1
            OR foreign_id = (SELECT foreign_artist_id FROM artist_metadata WHERE id = ?2)",
        params![album.foreign_album_id, metadata_id],
    )?;
    Ok(id)
}

/// `ArtistScannedHandler.HandleScanEvents` for an artist added with
/// options: `AlbumMonitoredService.SetAlbumMonitoredStatus`, then the
/// options removed. `None` when the artist has no options; else whether
/// its missing albums are to be searched for.
pub fn apply_add_options(
    conn: &Connection,
    artist_id: i64,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<bool>> {
    let options: Option<String> = conn
        .query_row(
            "SELECT add_options FROM artists WHERE id = ?1",
            [artist_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(options) = options.and_then(|o| serde_json::from_str::<Value>(&o).ok()) else {
        return Ok(None);
    };
    if !options.is_object() {
        return Ok(None);
    }
    let to_monitor: Vec<String> = options["albumsToMonitor"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let monitor = monitor_type(options["monitor"].as_str().unwrap_or("all"));
    if monitor != "unknown" || !to_monitor.is_empty() {
        set_album_monitored_status(conn, artist_id, monitor, &to_monitor, now)?;
    }
    conn.execute("UPDATE artists SET add_options = NULL WHERE id = ?1", [artist_id])?;
    Ok(Some(options["searchForMissingAlbums"].as_bool().unwrap_or(false)))
}

/// `AlbumMonitoredService.SetAlbumMonitoredStatus`.
pub fn set_album_monitored_status(
    conn: &Connection,
    artist_id: i64,
    monitor: &str,
    albums_to_monitor: &[String],
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    // (id, foreign id, release date, has files)
    let albums: Vec<(i64, String, Option<String>, bool)> = conn
        .prepare(
            "SELECT b.id, b.foreign_album_id, b.release_date,
                    EXISTS (SELECT 1 FROM track_files f WHERE f.album_id = b.id)
               FROM albums b JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
              WHERE a.id = ?1 ORDER BY b.id",
        )?
        .query_map([artist_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let today = crate::time::format_utc_precise(now);
    let released = |d: &Option<String>| d.as_deref().is_some_and(|d| d <= today.as_str());
    let mut state: Vec<(i64, Option<bool>)> = albums.iter().map(|a| (a.0, None)).collect();
    type Row = (i64, String, Option<String>, bool);
    let mut set = |pred: &dyn Fn(&Row) -> bool, value: bool| {
        for (i, a) in albums.iter().enumerate() {
            if pred(a) {
                state[i].1 = Some(value);
            }
        }
    };
    if !albums_to_monitor.is_empty() {
        set(&|a| albums_to_monitor.contains(&a.1), true);
        set(&|a| !albums_to_monitor.contains(&a.1), false);
    } else {
        let without_files = |a: &Row| !a.3 && released(&a.2);
        match monitor {
            "all" => set(&|_| true, true),
            "future" => {
                set(&|a| a.3, false);
                set(&without_files, false);
            }
            "missing" => {
                set(&|a| a.3, false);
                set(&without_files, true);
            }
            "existing" => {
                set(&|a| a.3, true);
                set(&without_files, false);
            }
            "latest" | "first" => {
                set(&|_| true, false);
                // `OrderBy(ReleaseDate)`: albums with no date first, the
                // first of equal dates kept (a stable sort).
                let mut order: Vec<&(i64, String, Option<String>, bool)> = albums.iter().collect();
                order.sort_by(|a, b| a.2.cmp(&b.2));
                let pick = if monitor == "latest" {
                    // `OrderByDescending(...).Take(1)`: the first of the
                    // latest date.
                    let max = order.last().map(|a| a.2.clone());
                    order.iter().find(|a| Some(a.2.clone()) == max).map(|a| a.0)
                } else {
                    order.first().map(|a| a.0)
                };
                if let Some(pick) = pick {
                    set(&|a| a.0 == pick, true);
                }
            }
            "none" => set(&|_| true, false),
            _ => {}
        }
    }
    for (id, value) in state {
        if let Some(v) = value {
            conn.execute("UPDATE albums SET monitored = ?2 WHERE id = ?1", params![id, v])?;
        }
    }
    Ok(())
}

/// What a deletion leaves for the caller: the artist's or album's files
/// on disk to remove when asked.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Deleted {
    pub artist_ids: Vec<i64>,
    pub album_ids: Vec<i64>,
    /// The folder of each artist deleted with its files.
    pub folders: Vec<String>,
    /// The files of an album deleted with its files.
    pub files: Vec<String>,
    /// For each album deleted with its files: its artist's folder and the
    /// folder of its first file, for `DeleteEmptyFolders`.
    pub album_folders: Vec<(String, Option<String>)>,
    /// The artists left after the deletion, whose folders an artist's
    /// deletion must not take with it.
    pub remaining_paths: Vec<String>,
}

impl Deleted {
    /// The artists left, once the rows are gone.
    pub fn note_remaining(&mut self, conn: &Connection) -> anyhow::Result<()> {
        self.remaining_paths = super::store::all_artist_paths(conn)?
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        Ok(())
    }
}

fn add_exclusion(conn: &Connection, foreign_id: &str, name: &str) -> anyhow::Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM import_list_exclusions WHERE foreign_id = ?1)",
        [foreign_id],
        |r| r.get(0),
    )?;
    if !exists {
        let id = crate::store::sequence::next_id(conn, "import_list_exclusions")?;
        conn.execute(
            "INSERT INTO import_list_exclusions (id, foreign_id, name) VALUES (?1, ?2, ?3)",
            params![id, foreign_id, name],
        )?;
    }
    Ok(())
}

/// `ArtistService.DeleteArtist(s)` with the handlers of
/// `ArtistsDeletedEvent`: the rows, an exclusion when asked, the folder to
/// remove when its files go too. Returns `None` for an artist that is not
/// there.
pub fn delete_artist(
    conn: &Connection,
    artist_id: i64,
    delete_files: bool,
    add_exclusion_too: bool,
    deleted: &mut Deleted,
) -> anyhow::Result<bool> {
    let row: Option<(String, String, String, i64)> = conn
        .query_row(
            "SELECT a.path, m.foreign_artist_id, m.name, m.id FROM artists a
               JOIN artist_metadata m ON m.id = a.artist_metadata_id WHERE a.id = ?1",
            [artist_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((path, foreign_id, name, metadata_id)) = row else {
        return Ok(false);
    };
    let albums: Vec<i64> = conn
        .prepare("SELECT id FROM albums WHERE artist_metadata_id = ?1 ORDER BY id")?
        .query_map([metadata_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    super::refresh::delete_artist_rows(conn, artist_id)?;
    conn.execute("DELETE FROM history WHERE artist_id = ?1", [artist_id])?;
    if add_exclusion_too {
        add_exclusion(conn, &foreign_id, &name)?;
    }
    deleted.artist_ids.push(artist_id);
    deleted.album_ids.extend(albums);
    if delete_files {
        deleted.folders.push(path);
    }
    Ok(true)
}

/// `AlbumService.DeleteAlbum` with its handlers: the rows, an exclusion
/// when asked (named "artist - album"), the files to remove when asked.
/// Returns the album's artist, `None` for an album that is not there.
pub fn delete_album(
    conn: &Connection,
    album_id: i64,
    delete_files: bool,
    add_exclusion_too: bool,
    deleted: &mut Deleted,
) -> anyhow::Result<Option<i64>> {
    let row: Option<(String, String, String, i64, String)> = conn
        .query_row(
            "SELECT b.foreign_album_id, b.title, coalesce(m.name, ''), coalesce(a.id, 0), coalesce(a.path, '')
               FROM albums b
               LEFT JOIN artist_metadata m ON m.id = b.artist_metadata_id
               LEFT JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
              WHERE b.id = ?1",
            [album_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((foreign_id, title, artist_name, artist_id, artist_path)) = row else {
        return Ok(None);
    };
    let files: Vec<String> = conn
        .prepare("SELECT path FROM track_files WHERE album_id = ?1 ORDER BY id")?
        .query_map([album_id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    conn.execute("DELETE FROM track_files WHERE album_id = ?1", [album_id])?;
    super::refresh::delete_album_rows(conn, album_id)?;
    if add_exclusion_too {
        add_exclusion(conn, &foreign_id, &format!("{artist_name} - {title}"))?;
    }
    deleted.album_ids.push(album_id);
    if delete_files {
        let album_folder = files
            .first()
            .and_then(|f| crate::mediafiles::parent_path(f))
            .map(String::from);
        deleted.album_folders.push((artist_path, album_folder));
        deleted.files.extend(files);
    }
    Ok(Some(artist_id))
}

/// The files of a deletion removed from disk, through the recycling bin:
/// `MediaFileDeletionService` on `ArtistsDeletedEvent` (the artist's
/// folder, unless another artist lives at or in it: then no folder at all
/// goes, as the original stops there) and `AlbumDeletedEvent` (each file,
/// flat in the bin, then the empty folders when `DeleteEmptyFolders`).
pub fn remove_deleted_files(config: &MediaManagementConfig, deleted: &Deleted) {
    use crate::mediafiles::{is_parent_path, path_equals, transfer};
    'artists: for folder in &deleted.folders {
        for other in &deleted.remaining_paths {
            if is_parent_path(folder, other) {
                tracing::error!("Artist path: '{folder}' is a parent of another artist, not deleting files.");
                break 'artists;
            }
            if path_equals(folder, other) {
                tracing::error!("Artist path: '{folder}' is the same as another artist, not deleting files.");
                break 'artists;
            }
        }
        let path = std::path::Path::new(folder);
        if path.is_dir() {
            if let Err(e) = transfer::recycle_folder(config, path) {
                tracing::warn!("Unable to delete the folder of the artist {folder}: {e}");
            }
        }
    }
    for file in &deleted.files {
        let path = std::path::Path::new(file);
        if path.is_file() {
            if let Err(e) = transfer::recycle_file(config, path, "") {
                tracing::warn!("Unable to delete the file {file}: {e}");
            }
        }
    }
    if config.delete_empty_folders {
        for (artist, album) in &deleted.album_folders {
            let artist_path = std::path::Path::new(artist);
            if artist_path.is_dir() && transfer::files_under(artist_path).is_empty() {
                let _ = std::fs::remove_dir_all(artist_path);
            } else if let Some(album) = album {
                let album_path = std::path::Path::new(album);
                if album_path.is_dir() && transfer::files_under(album_path).is_empty() {
                    transfer::remove_empty_subfolders(album_path);
                }
            }
        }
    }
}

/// Albums monitored or not (`AlbumService.SetMonitored`).
pub fn set_albums_monitored(conn: &Connection, album_ids: &[i64], monitored: bool) -> anyhow::Result<()> {
    for id in album_ids {
        conn.execute(
            "UPDATE albums SET monitored = ?2 WHERE id = ?1",
            params![id, monitored],
        )?;
    }
    Ok(())
}

/// Why `MediaFileDeletionService.DeleteTrackFile` refused: the status
/// and message of its `NzbDroneClientException`.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

/// `TrackFileController.DeleteTrackFile`: a track file deleted by hand,
/// into the recycling bin under its folder below the root folder (an
/// unmapped one under `Unmapped_Files`), its row gone even when the file
/// was not on disk; then `DeleteEmptyFolders`. `None` for a file that is
/// not there.
pub fn delete_track_file_by_hand(
    db: &crate::db::Db,
    config: &MediaManagementConfig,
    file_id: i64,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<Result<crate::music::import::events::MusicImportEvent, Refused>>> {
    use crate::mediafiles::{parent_path, relative_path, transfer};
    use crate::music::import::events::{DeleteReason, MusicImportEvent};
    let found = db.call_blocking(move |conn| {
        let Some(file) = super::store::track_files_where(conn, "WHERE f.id = ?1", [file_id])?.pop() else {
            return Ok(None);
        };
        let artist = if file.album_id > 0 {
            match super::store::get_album(conn, file.album_id)? {
                Some(album) => super::store::get_artist(conn, album.artist_id)?,
                None => None,
            }
        } else {
            None
        };
        let tracks = crate::music::import::approve::tracks_of_file(conn, file_id)?;
        Ok(Some((file, artist, tracks)))
    })?;
    let Some((file, artist, track_ids)) = found else {
        return Ok(None);
    };
    let refused = |status: u16, message: String| Ok(Some(Err(Refused { status, message })));
    let path = std::path::Path::new(&file.path);
    let on_disk = |subfolder: &str| -> Result<(), Refused> {
        if path.is_file() {
            tracing::info!("Deleting track file: {}", file.path);
            if let Err(e) = transfer::recycle_file(config, path, subfolder) {
                tracing::error!(error = %e, "Unable to delete track file");
                return Err(Refused {
                    status: 500,
                    message: "Unable to delete track file".into(),
                });
            }
        }
        Ok(())
    };
    match &artist {
        Some(artist) => {
            let root = parent_path(&artist.path).unwrap_or("").to_string();
            let root_path = std::path::Path::new(&root);
            if !root_path.is_dir() {
                tracing::warn!("Artist's root folder ({root}) doesn't exist.");
                return refused(409, format!("Artist's root folder ({root}) doesn't exist."));
            }
            if transfer::directories_under(root_path).is_empty() {
                tracing::warn!("Artist's root folder ({root}) is empty.");
                return refused(409, format!("Artist's root folder ({root}) is empty."));
            }
            if std::path::Path::new(&artist.path).is_dir() {
                let folder = parent_path(&file.path).unwrap_or("");
                if let Err(r) = on_disk(relative_path(&root, folder)) {
                    return Ok(Some(Err(r)));
                }
            }
        }
        None => {
            if let Err(r) = on_disk("Unmapped_Files") {
                return Ok(Some(Err(r)));
            }
        }
    }
    let artist_id = artist.as_ref().map_or(0, |a| a.id);
    let row = file.clone();
    db.call_blocking(move |conn| {
        let tx = conn.unchecked_transaction()?;
        crate::music::import::approve::delete_track_file(&tx, &row, artist_id, DeleteReason::Manual, now)?;
        Ok(tx.commit()?)
    })?;
    // `MediaFileDeletionService.Handle(TrackFileDeletedEvent)`.
    if config.delete_empty_folders {
        if let Some(artist) = &artist {
            let artist_path = std::path::Path::new(&artist.path);
            let album_folder = parent_path(&file.path).map(std::path::PathBuf::from);
            if artist_path.is_dir() && transfer::files_under(artist_path).is_empty() {
                let _ = std::fs::remove_dir_all(artist_path);
            } else if let Some(album) = album_folder.filter(|a| a.is_dir()) {
                if transfer::files_under(&album).is_empty() {
                    transfer::remove_empty_subfolders(&album);
                }
            }
        }
    }
    Ok(Some(Ok(MusicImportEvent::TrackFileDeleted {
        file: Box::new(file),
        artist_id,
        reason: DeleteReason::Manual,
        track_ids,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artist_folder_holding_another_artist_stays() {
        let root = std::env::temp_dir().join(format!("unarr-manage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let a = root.join("music/A");
        std::fs::create_dir_all(a.join("B")).unwrap();
        std::fs::write(a.join("B/track.flac"), b"x").unwrap();
        let config = MediaManagementConfig::default();
        let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
        // B lives in A: A's deletion takes nothing.
        let mut deleted = Deleted {
            folders: vec![text(&a)],
            remaining_paths: vec![text(&a.join("B"))],
            ..Default::default()
        };
        remove_deleted_files(&config, &deleted);
        assert!(a.join("B/track.flac").is_file());
        // At the same path: nothing either.
        deleted.remaining_paths = vec![text(&a)];
        remove_deleted_files(&config, &deleted);
        assert!(a.join("B/track.flac").is_file());
        // Alone: the folder goes (no recycle bin: deleted).
        deleted.remaining_paths = vec![text(&root.join("music/C"))];
        remove_deleted_files(&config, &deleted);
        assert!(!a.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
