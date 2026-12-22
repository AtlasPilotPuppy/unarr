//! Lidarr's `ImportApprovedTracks`, with `UpgradeMediaFileService` and
//! `TrackFileMovingService`: the approved files of each album moved (or
//! copied) into the artist's folder under the name the naming settings
//! give, the files they replace recycled, the rows written, and the
//! history and events of the import.

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::json;

use super::decide::DecisionEnv;
use super::events::{AlbumImported, DeleteReason, MusicImportEvent, TrackImported};
use super::local::{MusicLocalTrack, TrackDecision, TrackImportResult};
use crate::decision::upgradable::compare_model;
use crate::downloadclients::DownloadClientItem;
use crate::mediafiles::local::ImportMode;
use crate::mediafiles::transfer::{self, TransferError, TransferMode};
use crate::model::QualityModel;
use crate::music::decision::history_event;
use crate::music::downloads::tracked::download_event;
use crate::music::store::{self, TrackFile};

/// A stored `QualityModel`, as the original serialises it.
pub fn quality_json(q: &QualityModel) -> serde_json::Value {
    json!({
        "quality": q.quality_id,
        "revision": {"version": q.version, "real": q.real, "isRepack": q.is_repack},
    })
}

/// A stored `MediaInfoModel`.
pub fn media_info_json(m: &crate::music::tags::MediaInfo) -> serde_json::Value {
    json!({
        "audioFormat": m.audio_format,
        "audioBitrate": m.audio_bitrate,
        "audioChannels": m.audio_channels,
        "audioBits": m.audio_bits,
        "audioSampleRate": m.audio_sample_rate,
    })
}

/// `MediaFileService.Add`: the row, with its id.
pub fn insert_track_file(conn: &Connection, f: &mut TrackFile) -> anyhow::Result<()> {
    let id = crate::store::sequence::next_id(conn, "track_files")?;
    conn.execute(
        "INSERT INTO track_files (id, album_id, path, size, quality, scene_name, release_group, media_info,
            date_added, modified, original_file_path, indexer_flags)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            id,
            f.album_id,
            f.path,
            f.size,
            f.quality.to_string(),
            f.scene_name,
            f.release_group,
            f.media_info.to_string(),
            f.date_added,
            f.modified,
            f.original_file_path,
            f.indexer_flags,
        ],
    )?;
    f.id = id;
    Ok(())
}

/// The tracks a file is the file of.
pub fn tracks_of_file(conn: &Connection, file_id: i64) -> anyhow::Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached("SELECT id FROM tracks WHERE track_file_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map([file_id], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `MediaFileService.Delete(file, reason)`: the row gone, its tracks
/// unlinked, and the history of the deletion where the original writes
/// one.
pub fn delete_track_file(
    conn: &Connection,
    file: &TrackFile,
    artist_id: i64,
    reason: DeleteReason,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let tracks = tracks_of_file(conn, file.id)?;
    if !matches!(
        reason,
        DeleteReason::NoLinkedEpisodes | DeleteReason::ManualOverride
    ) {
        for track in &tracks {
            let id = crate::store::sequence::next_id(conn, "history")?;
            conn.execute(
                "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    artist_id,
                    file.album_id,
                    track,
                    file.path,
                    crate::time::format_utc_precise(now),
                    file.quality.to_string(),
                    json!({
                        "reason": reason.as_str(),
                        "releaseGroup": file.release_group,
                        "size": file.size.to_string(),
                        "indexerFlags": file.indexer_flags.to_string(),
                    })
                    .to_string(),
                    history_event::TRACK_FILE_DELETED,
                ],
            )?;
        }
    }
    conn.execute(
        "UPDATE tracks SET track_file_id = 0 WHERE track_file_id = ?1",
        [file.id],
    )?;
    conn.execute("DELETE FROM track_files WHERE id = ?1", [file.id])?;
    Ok(())
}

/// `FileNameBuilder.BuildTrackFilePath`: the artist's folder and the
/// file's name, as the naming settings say.
pub fn build_track_file_path(
    conn: &Connection,
    artist: &store::Artist,
    file: &TrackFile,
    tracks: crate::music::naming::NamedTracks<'_>,
    extension: &str,
) -> anyhow::Result<String> {
    let name = super::rename::build_track_file_name(conn, artist, file, tracks, extension)?;
    Ok(crate::mediafiles::join(&artist.path, &name))
}

/// `RootFolderService.GetBestRootFolder`.
pub fn best_root_folder(conn: &Connection, path: &str) -> anyhow::Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT path FROM root_folders ORDER BY id")?;
    let roots: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(roots
        .into_iter()
        .filter(|r| crate::mediafiles::is_parent_path(r, path) || crate::mediafiles::path_equals(r, path))
        .max_by_key(|r| r.len()))
}

/// Why a file could not be imported, as the result says it.
fn failure_message(e: &TransferError) -> &'static str {
    match e {
        TransferError::RootFolderMissing(_) => "Failed to import track, Root folder missing.",
        TransferError::DestinationExists(_) => "Failed to import track, Destination already exists.",
        TransferError::RecycleBin { .. } => {
            "Failed to import track, unable to move existing file to the Recycle Bin."
        }
        TransferError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            "Failed to import track, Permissions error"
        }
        _ => "Failed to import track",
    }
}

/// `GetOriginalFilePath`.
fn original_file_path(item: Option<&DownloadClientItem>, local: &MusicLocalTrack) -> String {
    let path = local.path();
    if let Some(output) = item
        .and_then(|i| i.output_path.as_deref())
        .filter(|o| !o.is_empty())
    {
        // `OutputPath.Directory`: the folder the client's path is in.
        if let Some(directory) = crate::mediafiles::parent_path(output) {
            if crate::mediafiles::is_parent_path(directory, path) {
                return crate::mediafiles::relative_path(directory, path).to_string();
            }
        }
    }
    if let Some(folder) = &local.folder_album_info {
        let mut ancestor = crate::mediafiles::parent_path(path);
        while let Some(a) = ancestor {
            if crate::mediafiles::file_name(a) == folder.release_title {
                if let Some(parent) = crate::mediafiles::parent_path(a) {
                    return crate::mediafiles::relative_path(parent, path).to_string();
                }
            }
            ancestor = crate::mediafiles::parent_path(a);
        }
    }
    let grandparent = crate::mediafiles::parent_path(path).and_then(crate::mediafiles::parent_path);
    match grandparent {
        Some(g) => crate::mediafiles::relative_path(g, path).to_string(),
        None => crate::mediafiles::file_name(path).to_string(),
    }
}

/// The library state one file's import reads, read on the database thread.
struct Plan {
    artist: Arc<store::Artist>,
    /// The files the file's tracks have now.
    existing: Vec<TrackFile>,
    destination: String,
    root_folder: Option<String>,
}

/// `Import(decisions, replaceExisting, downloadClientItem, importMode)`.
pub fn import(
    env: &DecisionEnv,
    decisions: Vec<TrackDecision>,
    replace_existing: bool,
    item: Option<&DownloadClientItem>,
    mode: ImportMode,
) -> (Vec<TrackImportResult>, Vec<MusicImportEvent>) {
    let now = env.now;
    let db = &env.db;
    let config = &env.config;
    let mut results: Vec<TrackImportResult> = Vec::new();
    let mut events: Vec<MusicImportEvent> = Vec::new();

    // Each album: the old files gone when asked, the release picked monitored.
    let mut album_keys: Vec<(String, i64, i64, Arc<store::Artist>)> = Vec::new();
    for d in decisions.iter().filter(|d| d.approved()) {
        let Some(t) = &d.item else { continue };
        let (Some(release), Some(artist)) = (t.release(), &t.artist) else {
            continue;
        };
        let key = release.album.foreign_album_id.clone();
        if !album_keys.iter().any(|(k, ..)| *k == key) {
            album_keys.push((key, release.album_id, release.id, artist.clone()));
        }
    }
    for (i, (_, album_id, release_id, artist)) in album_keys.iter().enumerate() {
        tracing::info!("Importing album {}/{}", i + 1, album_keys.len());
        if replace_existing {
            let album_id = *album_id;
            let previous: Vec<TrackFile> = db
                .call_blocking(move |conn| {
                    store::track_files_where(conn, "WHERE f.album_id = ?1", [album_id])
                })
                .unwrap_or_default();
            let root = crate::mediafiles::parent_path(&artist.path)
                .unwrap_or("")
                .to_string();
            tracing::debug!("Deleting {} existing files for album {album_id}", previous.len());
            for f in previous {
                let parent = crate::mediafiles::parent_path(&f.path).unwrap_or("").to_string();
                let subfolder = crate::mediafiles::relative_path(&root, &parent).to_string();
                if Path::new(&f.path).is_file() {
                    tracing::debug!("Removing existing track file: {}", f.path);
                    if let Err(e) = transfer::recycle_file(config, Path::new(&f.path), &subfolder) {
                        // The file stays, and so does its row.
                        tracing::warn!(error = %e, "unable to remove {}", f.path);
                        continue;
                    }
                }
                let (file, artist_id) = (f.clone(), artist.id);
                if db
                    .call_blocking(move |conn| {
                        delete_track_file(conn, &file, artist_id, DeleteReason::Upgrade, now)
                    })
                    .is_ok()
                {
                    events.push(MusicImportEvent::TrackFileDeleted {
                        track_ids: Vec::new(),
                        file: Box::new(f),
                        artist_id: artist.id,
                        reason: DeleteReason::Upgrade,
                    });
                }
            }
        }
        let (album_id, release_id) = (*album_id, *release_id);
        tracing::debug!("Updating release to {release_id}");
        let _ = db.call_blocking(move |conn| {
            conn.execute(
                "UPDATE album_releases SET monitored = (id = ?2) WHERE album_id = ?1",
                params![album_id, release_id],
            )?;
            Ok(())
        });
        events.push(MusicImportEvent::AlbumEdited { album_id });
    }

    // The approved files, best quality first within each artist, then by
    // their first track and size.
    let profiles = db
        .call_blocking(|conn| crate::store::catalog::list_quality_profiles(conn))
        .unwrap_or_default();
    let mut qualified: Vec<&TrackDecision> = Vec::new();
    let mut artist_order: Vec<i64> = Vec::new();
    for d in decisions.iter().filter(|d| d.approved()) {
        if let Some(a) = d.item.as_ref().and_then(|t| t.artist.as_ref()) {
            if !artist_order.contains(&a.id) {
                artist_order.push(a.id);
            }
        }
    }
    for artist_id in &artist_order {
        let mut group: Vec<&TrackDecision> = decisions
            .iter()
            .filter(|d| d.approved())
            .filter(|d| d.item.as_ref().and_then(|t| t.artist.as_ref()).map(|a| a.id) == Some(*artist_id))
            .collect();
        let profile = group
            .first()
            .and_then(|d| d.item.as_ref())
            .and_then(|t| t.artist.as_ref())
            .and_then(|a| profiles.iter().find(|p| p.id == a.quality_profile_id));
        group.sort_by(|a, b| {
            let (a, b) = (
                a.item.as_ref().expect("approved"),
                b.item.as_ref().expect("approved"),
            );
            let by_quality = profile
                .map(|p| compare_model(p, &b.quality, &a.quality))
                .unwrap_or(std::cmp::Ordering::Equal);
            by_quality.then(b.local.size.cmp(&a.local.size))
        });
        qualified.extend(group);
    }
    tracing::info!("Importing {} tracks", qualified.len());
    let first_track = |d: &TrackDecision| {
        d.item
            .as_ref()
            .and_then(|t| t.local.track.as_ref())
            .map_or(0, |t| t.absolute_track_number)
    };
    qualified.sort_by(|a, b| {
        first_track(a).cmp(&first_track(b)).then(
            b.item
                .as_ref()
                .map_or(0, |t| t.local.size)
                .cmp(&a.item.as_ref().map_or(0, |t| t.local.size)),
        )
    });

    // Each imported file, the files it replaced, the index of its result.
    let mut imported: Vec<(TrackFile, &MusicLocalTrack, Vec<TrackFile>, usize)> = Vec::new();
    for decision in qualified {
        let local = decision.item.as_ref().expect("approved");
        let track_ids: Vec<i64> = local.tracks().iter().map(|t| t.id).collect();
        let already = results
            .iter()
            .filter_map(|r| r.decision.item.as_ref())
            .any(|t| t.tracks().iter().any(|x| track_ids.contains(&x.id)));
        if already {
            results.push(TrackImportResult::new(
                decision.clone(),
                vec!["Track has already been imported".into()],
            ));
            continue;
        }
        let artist = local.artist.clone().expect("approved files have an artist");
        let mut file = TrackFile {
            id: 0,
            album_id: local.album_id(),
            path: local.path().to_string(),
            size: local.local.size,
            quality: quality_json(&local.quality),
            scene_name: None,
            release_group: local.release_group.clone(),
            media_info: media_info_json(&local.local.file_track_info.media_info),
            date_added: crate::time::format_utc_precise(now),
            modified: crate::time::format_utc_precise(local.modified.unwrap_or(now)),
            original_file_path: None,
            indexer_flags: local.indexer_flags,
        };
        // The grab's flags, when the file came with a download.
        if let Some(download_id) = item
            .map(|i| i.download_id.clone())
            .filter(|d| !d.trim().is_empty())
        {
            let flags: Option<i64> = db
                .call_blocking(move |conn| {
                    Ok(
                        crate::music::downloads::tracked::history_by_download_id(conn, &download_id)?
                            .into_iter()
                            .find(|h| h.event_type == history_event::GRABBED)
                            .and_then(|h| h.data["indexerFlags"].as_str().and_then(|f| f.parse().ok())),
                    )
                })
                .ok()
                .flatten();
            file.indexer_flags = flags.unwrap_or(0);
        }
        let copy_only = match mode {
            ImportMode::Auto => item.is_some_and(|i| !i.can_move_files),
            ImportMode::Move => false,
            ImportMode::Copy => true,
        };
        let mut old_files = Vec::new();
        let outcome: Result<(), TransferError> = if !local.local.existing_file {
            file.scene_name = local.scene_name.clone();
            file.original_file_path = Some(original_file_path(item, local));
            upgrade_track_file(
                env,
                &mut file,
                local,
                &artist,
                &track_ids,
                copy_only,
                &mut old_files,
                &mut events,
            )
        } else {
            // A file of the library matched again: its old row goes.
            let (path, artist_id) = (file.path.clone(), artist.id);
            let removed = db.call_blocking(move |conn| {
                if let Some(previous) = store::track_files_where(conn, "WHERE f.path = ?1", [path])?
                    .into_iter()
                    .next()
                {
                    delete_track_file(conn, &previous, artist_id, DeleteReason::ManualOverride, now)?;
                }
                Ok(())
            });
            if let Err(e) = removed {
                tracing::warn!(error = %e, "Unable to remove the old row of {}", file.path);
            }
            Ok(())
        };
        match outcome {
            Ok(()) => {
                results.push(TrackImportResult::new(decision.clone(), Vec::new()));
                imported.push((file, local, old_files, results.len() - 1));
            }
            Err(e) => {
                tracing::warn!(error = %e, "Couldn't import track {}", local.path());
                results.push(TrackImportResult::new(
                    decision.clone(),
                    vec![failure_message(&e).to_string()],
                ));
            }
        }
    }

    // The rows, then the events of each file.
    let new_download = |t: &MusicLocalTrack| !t.local.existing_file;
    let rows: Vec<(TrackFile, Vec<i64>)> = imported
        .iter()
        .map(|(f, t, ..)| (f.clone(), t.tracks().iter().map(|x| x.id).collect()))
        .collect();
    let written = db.call_blocking(move |conn| {
        let tx = conn.transaction()?;
        let mut out = Vec::new();
        for (mut f, tracks) in rows {
            insert_track_file(&tx, &mut f)?;
            for t in tracks {
                tx.execute("UPDATE tracks SET track_file_id = ?1 WHERE id = ?2", [f.id, t])?;
            }
            out.push(f);
        }
        tx.commit()?;
        Ok(out)
    });
    let mut inserted: Vec<TrackFile> = match written {
        Ok(files) => files,
        Err(e) => {
            // The files are moved but have no row: none of them counts
            // as imported, so the download is not completed on them.
            tracing::error!(error = %e, "Failed to record {} imported track files", imported.len());
            for (.., i) in &imported {
                results[*i].errors.push("Failed to import track".into());
            }
            Vec::new()
        }
    };
    // `WriteTags`, after the move (`UpgradeTrackFile`) or on a file of the
    // library matched again; the size and time it leaves are the file's.
    for ((_, local, ..), file) in imported.iter().zip(inserted.iter_mut()) {
        match super::retag::write_tags(db, &env.tags, file.id, new_download(local), false) {
            Ok(Some(written)) => {
                file.size = written.size;
                file.modified = written.modified.clone();
                events.push(MusicImportEvent::TrackFileRetagged(Box::new(written)));
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(
                error = %e,
                "Failed to write tags for {}. Try refreshing the artist to fix missing information.",
                file.path
            ),
        }
    }
    for ((_, local, ..), file) in imported.iter().zip(inserted.iter()) {
        let artist = local.artist.as_ref().expect("approved");
        if new_download(local) {
            record_track_imported(env, file, local, artist.id, item);
        }
        events.push(MusicImportEvent::TrackImported(Box::new(TrackImported {
            artist_id: artist.id,
            album_id: file.album_id,
            track_ids: local.tracks().iter().map(|t| t.id).collect(),
            file: file.clone(),
            new_download: new_download(local),
        })));
    }

    // One `AlbumImportedEvent` per album some file of which came in.
    let mut albums: Vec<i64> = Vec::new();
    for r in &results {
        if let Some(t) = &r.decision.item {
            if t.album_id() != 0 && !albums.contains(&t.album_id()) {
                albums.push(t.album_id());
            }
        }
    }
    for album_id in albums {
        let of_album: Vec<&TrackImportResult> = results
            .iter()
            .filter(|r| r.decision.item.as_ref().is_some_and(|t| t.album_id() == album_id))
            .collect();
        let first = of_album[0].decision.item.as_ref().expect("filtered");
        let Some(artist) = &first.artist else { continue };
        if of_album.iter().any(|r| r.errors.is_empty()) {
            let files: Vec<TrackFile> = inserted
                .iter()
                .filter(|f| f.album_id == album_id)
                .cloned()
                .collect();
            let old_files: Vec<TrackFile> = imported
                .iter()
                .flat_map(|(_, _, old, _)| old.iter().cloned())
                .filter(|f| f.album_id == album_id)
                .collect();
            events.push(MusicImportEvent::AlbumImported(Box::new(AlbumImported {
                artist_id: artist.id,
                album_id,
                release_id: first.release().map_or(0, |r| r.id),
                imported: files,
                old_files,
                new_download: replace_existing,
                download: item.cloned(),
            })));
        }
    }

    // The rejected decisions, last.
    for d in decisions.into_iter().filter(|d| !d.approved()) {
        let errors = d.rejections.iter().map(|r| r.reason.clone()).collect();
        results.push(TrackImportResult::new(d, errors));
    }
    (results, events)
}

/// `UpgradeTrackFile`: the files of the tracks recycled, then the new one
/// moved or copied where the naming puts it.
#[allow(clippy::too_many_arguments)]
fn upgrade_track_file(
    env: &DecisionEnv,
    file: &mut TrackFile,
    local: &MusicLocalTrack,
    artist: &Arc<store::Artist>,
    track_ids: &[i64],
    copy_only: bool,
    old_files: &mut Vec<TrackFile>,
    events: &mut Vec<MusicImportEvent>,
) -> Result<(), TransferError> {
    let db = &env.db;
    let config = &env.config;
    let now = env.now;
    let extension = format!(
        ".{}",
        crate::mediafiles::extension(local.path()).trim_start_matches('.')
    );
    let (artist_row, ids, probe) = (artist.clone(), track_ids.to_vec(), file.clone());
    let plan: Plan = db
        .call_blocking(move |conn| {
            let marks = vec!["?"; ids.len().max(1)].join(", ");
            let mut existing = store::track_files_where(
                conn,
                &format!(
                    "WHERE f.id IN (SELECT track_file_id FROM tracks WHERE id IN ({marks}) AND track_file_id > 0) ORDER BY f.id"
                ),
                rusqlite::params_from_iter(ids.iter()),
            )?;
            existing.dedup_by_key(|f| f.id);
            // `MoveTrackFile(trackFile, localTrack)`: named after the local
            // track's own tracks, the file having no id yet.
            let destination = build_track_file_path(
                conn,
                &artist_row,
                &probe,
                crate::music::naming::NamedTracks::Ids(&ids),
                &extension,
            )?;
            let root_folder = best_root_folder(conn, &artist_row.path)?;
            Ok(Plan {
                artist: artist_row,
                existing,
                destination,
                root_folder,
            })
        })
        .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?;
    let parent_folder = crate::mediafiles::parent_path(&plan.artist.path)
        .unwrap_or("")
        .to_string();
    if !plan.existing.is_empty() && !Path::new(&parent_folder).is_dir() {
        return Err(TransferError::RootFolderMissing(parent_folder));
    }
    // `EnsureTrackFolder`, before the old files go: a move refused
    // for want of its folder must not cost them.
    let root = plan.root_folder.clone().unwrap_or_default();
    if root.trim().is_empty() {
        return Err(TransferError::RootFolderMissing(format!(
            "{}' is not a subdirectory of a defined root folder.",
            plan.artist.path
        )));
    }
    if !Path::new(&root).is_dir() {
        return Err(TransferError::RootFolderMissing(root));
    }
    let track_folder = crate::mediafiles::parent_path(&plan.destination)
        .unwrap_or("")
        .to_string();
    env.changes
        .report(&[plan.artist.path.as_str(), track_folder.as_str()]);
    for folder in [plan.artist.path.as_str(), track_folder.as_str()] {
        if !Path::new(folder).is_dir() {
            if let Err(e) = transfer::create_folder(config, Path::new(folder)) {
                tracing::error!(error = %e, "Unable to create directory: {folder}");
            }
        }
    }
    for existing in &plan.existing {
        let parent = crate::mediafiles::parent_path(&existing.path)
            .unwrap_or("")
            .to_string();
        let subfolder = crate::mediafiles::relative_path(&parent_folder, &parent).to_string();
        if Path::new(&existing.path).is_file() {
            tracing::debug!("Removing existing track file: {}", existing.path);
            transfer::recycle_file(config, Path::new(&existing.path), &subfolder)?;
        } else {
            tracing::warn!("Existing track file missing from disk: {}", existing.path);
        }
        old_files.push(existing.clone());
        let (f, artist_id) = (existing.clone(), plan.artist.id);
        db.call_blocking(move |conn| delete_track_file(conn, &f, artist_id, DeleteReason::Upgrade, now))
            .map_err(|e| TransferError::Io(std::io::Error::other(e.to_string())))?;
        events.push(MusicImportEvent::TrackFileDeleted {
            track_ids: Vec::new(),
            file: Box::new(existing.clone()),
            artist_id: plan.artist.id,
            reason: DeleteReason::Upgrade,
        });
    }
    let source = file.path.clone();
    if source == plan.destination {
        return Err(TransferError::SameFile(source));
    }
    let transfer_mode = if !copy_only {
        TransferMode::Move
    } else if config.copy_using_hardlinks {
        TransferMode::HardLinkOrCopy
    } else {
        TransferMode::Copy
    };
    tracing::debug!("Moving track file: {source} to {}", plan.destination);
    env.changes.report(&[source.as_str(), plan.destination.as_str()]);
    transfer::transfer_file(Path::new(&source), Path::new(&plan.destination), transfer_mode)?;
    file.path = plan.destination.clone();
    // `TrackFileMovingService.TransferFile`: the file's date, then the
    // artist folder's.
    super::filedate::change_file_date(db, config, &file.path, file.album_id);
    transfer::set_last_write_time(Path::new(&plan.artist.path), now);
    transfer::set_permissions(config, Path::new(&plan.destination));
    Ok(())
}

/// The history of `TrackImportedEvent`: one row per track, and the
/// download history's `FileImported` when the download is known.
fn record_track_imported(
    env: &DecisionEnv,
    file: &TrackFile,
    local: &MusicLocalTrack,
    artist_id: i64,
    item: Option<&DownloadClientItem>,
) {
    let now = env.now;
    let file = file.clone();
    let dropped = local.path().to_string();
    let source_title = file
        .scene_name
        .clone()
        .unwrap_or_else(|| crate::mediafiles::file_stem(&dropped).to_string());
    let tracks: Vec<i64> = local.tracks().iter().map(|t| t.id).collect();
    let quality = quality_json(&local.quality);
    let release_group = local.release_group.clone();
    let size = local.local.size;
    let client = item.map(|i| i.client.clone());
    let download_id = item
        .map(|i| i.download_id.clone())
        .filter(|d| !d.trim().is_empty());
    let result = env.db.call_blocking(move |conn| {
        let tx = conn.transaction()?;
        let date = crate::time::format_utc_precise(now);
        for track in &tracks {
            let id = crate::store::sequence::next_id(&tx, "history")?;
            tx.execute(
                "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type, download_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    artist_id,
                    file.album_id,
                    track,
                    source_title,
                    date,
                    quality.to_string(),
                    json!({
                        "fileId": file.id.to_string(),
                        "droppedPath": dropped,
                        "importedPath": file.path,
                        "downloadClient": client.as_ref().map(|c| c.name.clone()),
                        "releaseGroup": release_group,
                        "size": size.to_string(),
                        "indexerFlags": file.indexer_flags.to_string(),
                    })
                    .to_string(),
                    history_event::TRACK_FILE_IMPORTED,
                    download_id,
                ],
            )?;
        }
        if let (Some(download_id), Some(client)) = (&download_id, &client) {
            let id = crate::store::sequence::next_id(&tx, "download_history")?;
            tx.execute(
                "INSERT INTO download_history (id, event_type, artist_id, download_id, source_title, date, protocol,
                    download_client_id, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    download_event::FILE_IMPORTED,
                    artist_id,
                    download_id,
                    dropped,
                    date,
                    crate::music::decision::protocol_name(client.protocol),
                    client.id,
                    json!({
                        "downloadClient": client.kind.display_name(),
                        "downloadClientName": client.name,
                        "sourcePath": dropped,
                        "destinationPath": file.path,
                    })
                    .to_string(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    });
    if let Err(e) = result {
        tracing::error!(error = %e, "the import's history could not be written");
    }
}
