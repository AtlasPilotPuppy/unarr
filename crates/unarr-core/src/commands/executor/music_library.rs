//! Lidarr's commands about the library itself: `RefreshArtist`,
//! `RefreshAlbum`, `MoveArtist` and `BulkMoveArtist`, and what follows a
//! refresh (the covers, the rescan, the actions after an artist was
//! added).

use rusqlite::OptionalExtension;

use super::{CommandBody, CommandPriority, CommandTrigger, Event, Runtime};
use crate::music::import::events::MusicImportEvent;
use crate::music::import::retag::TagSettings;
use crate::music::metadata::LidarrMetadata;
use crate::music::refresh::{self, LibraryEvent, RefreshEnv};
use crate::search::Trigger;

impl Runtime {
    /// The metadata server's client: `MetadataSource`, else the official
    /// server, through the runtime's upstreams.
    pub async fn lidarr_metadata(&self) -> LidarrMetadata {
        let source = self
            .db
            .call(|conn| crate::store::config::config(conn, "metadatasource"))
            .await
            .ok()
            .flatten();
        let augment = self.augment();
        LidarrMetadata::new(
            augment.client().clone(),
            augment.upstreams().clone(),
            source.as_deref(),
        )
    }

    /// An event of the library, for the hub.
    pub fn emit_music(&self, e: MusicImportEvent) {
        self.emit(Event::MusicImport(Box::new(e)));
    }

    /// The hub and the covers of what a refresh changed.
    pub(super) async fn emit_library_events(&self, events: Vec<LibraryEvent>) {
        for e in events {
            let music = match e {
                LibraryEvent::ArtistUpdated(artist_id) => MusicImportEvent::ArtistUpdated { artist_id },
                LibraryEvent::AlbumUpdated(album_id) => {
                    self.ensure_album_covers(album_id).await;
                    MusicImportEvent::AlbumUpdated { album_id }
                }
                LibraryEvent::AlbumDeleted(deleted) => {
                    // `NotificationService.Handle(AlbumDeletedEvent)`.
                    if let (Some(notifier), Some(read)) = (&self.music_notifier, &deleted.read) {
                        let (album, artist) = read.as_ref();
                        notifier
                            .on_album_delete(album, artist, deleted.delete_files, self.now())
                            .await;
                    }
                    MusicImportEvent::AlbumDeleted { album_id: deleted.id }
                }
                LibraryEvent::ArtistDeleted(artist, albums, deleted) => {
                    // The handlers of `ArtistsDeletedEvent`, `deleteFiles:
                    // true`: the folder to the recycle bin, then the
                    // connections told, of its albums too.
                    if let Ok(config) = self
                        .db
                        .call(|c| crate::store::config::MediaManagementConfig::load(c))
                        .await
                    {
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::music::manage::remove_deleted_files(&config, &deleted)
                        })
                        .await;
                    }
                    if let Some(notifier) = &self.music_notifier {
                        notifier.on_artist_delete(&artist, true, self.now()).await;
                        for album in &albums {
                            notifier.on_album_delete(album, &artist, false, self.now()).await;
                        }
                    }
                    MusicImportEvent::ArtistDeleted { artist_id: artist.id }
                }
                LibraryEvent::AlbumsAdded(artist_id, added) => {
                    self.remember_added_albums(artist_id, added).await;
                    continue;
                }
                LibraryEvent::ArtistRefreshed(artist_id, images) => {
                    // `MediaCoverService.HandleAsync(ArtistRefreshCompleteEvent)`.
                    if self.ensure_artist_covers(artist_id, &images).await {
                        MusicImportEvent::ArtistUpdated { artist_id }
                    } else {
                        continue;
                    }
                }
            };
            self.emit(Event::MusicImport(Box::new(music)));
        }
    }

    fn cover_images(images: &serde_json::Value) -> Vec<crate::model::Image> {
        images
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                Some(crate::model::Image {
                    cover_type: i["coverType"].as_str()?.to_lowercase(),
                    remote_url: i["remoteUrl"].as_str().map(str::to_string),
                    url: None,
                })
            })
            .collect()
    }

    /// `EnsureArtistCovers`: `MediaCover/{artistId}/`. Whether a file was
    /// downloaded.
    async fn ensure_artist_covers(&self, artist_id: i64, images: &serde_json::Value) -> bool {
        let Some(root) = self.media_cover_dir.read().map(|d| d.clone()).ok().flatten() else {
            return false;
        };
        let Ok(Some(artist)) = self
            .db
            .call(move |conn| crate::music::store::get_artist(conn, artist_id))
            .await
        else {
            return false;
        };
        let images = Self::cover_images(images);
        crate::tv::covers::ensure_covers_of(&root, &self.augment(), artist_id, &artist.metadata.name, &images)
            .await
    }

    /// `EnsureAlbumCovers`: `MediaCover/Albums/{albumId}/`, the cover
    /// alone.
    async fn ensure_album_covers(&self, album_id: i64) {
        let Some(root) = self.media_cover_dir.read().map(|d| d.clone()).ok().flatten() else {
            return;
        };
        let Ok(Some(album)) = self
            .db
            .call(move |conn| crate::music::store::get_album(conn, album_id))
            .await
        else {
            return;
        };
        let images: Vec<_> = Self::cover_images(&album.images)
            .into_iter()
            .filter(|i| i.cover_type == "cover")
            .collect();
        crate::tv::covers::ensure_covers_of(
            &root.join("Albums"),
            &self.augment(),
            album_id,
            &album.title,
            &images,
        )
        .await;
    }

    /// `RefreshArtistService.Execute`: the artists named (their albums all
    /// refreshed), or every artist that is due; then the rescan.
    pub(super) async fn refresh_artists(
        &self,
        id: i64,
        artist_ids: &[i64],
        is_new: bool,
        trigger: Trigger,
    ) -> anyhow::Result<()> {
        let metadata = self.lidarr_metadata().await;
        let progress = |message: String| self.progress(id, message);
        let env = RefreshEnv {
            db: &self.db,
            metadata: &metadata,
            now: self.now(),
            progress: &progress,
        };
        let manual = trigger.user_invoked;
        let (ids, force) = if artist_ids.is_empty() {
            let now = self.now();
            let all: Vec<(i64, bool)> = self
                .db
                .call(move |conn| {
                    let ids: Vec<i64> = conn
                        .prepare("SELECT id FROM artists ORDER BY id")?
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<_, _>>()?;
                    ids.into_iter()
                        .map(|i| Ok((i, refresh::artist_should_refresh(conn, i, now)?)))
                        .collect()
                })
                .await?;
            let due: Vec<i64> = all
                .into_iter()
                .filter(|(_, due)| *due || manual)
                .map(|(i, _)| i)
                .collect();
            (due, manual)
        } else {
            (artist_ids.to_vec(), true)
        };
        let mut updated = false;
        for artist_id in &ids {
            let mut events = Vec::new();
            match refresh::refresh_artist(&env, *artist_id, force, &mut events).await {
                Ok(changed) => updated |= changed,
                Err(e) => tracing::error!("Couldn't refresh info for Artist {artist_id}: {e:#}"),
            }
            self.emit_library_events(events).await;
        }
        // `RescanArtists`.
        let paths: Vec<String> = {
            let ids = ids.clone();
            self.db
                .call(move |conn| {
                    let mut out = Vec::new();
                    for i in ids {
                        if let Some(a) = crate::music::store::get_artist(conn, i)? {
                            out.push(a.path);
                        }
                    }
                    Ok(out)
                })
                .await?
        };
        let rescan_after = self
            .db
            .call(|conn| crate::store::config::config(conn, "rescanafterrefresh"))
            .await?
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (should_rescan, filter, folders) = if is_new {
            (true, "matched", Some(paths))
        } else if rescan_after == "never"
            || (rescan_after == "aftermanual" && !manual)
            || (!updated && !manual)
        {
            (false, "matched", None)
        } else if !updated {
            (true, "known", None)
        } else {
            (true, "matched", None)
        };
        if should_rescan {
            let folders = match folders {
                Some(f) => Some(f),
                None => Some(
                    self.db
                        .call(|conn| {
                            Ok(crate::store::catalog::list_root_folders(conn)?
                                .into_iter()
                                .map(|r| r.path)
                                .collect::<Vec<_>>())
                        })
                        .await?,
                ),
            };
            self.queue
                .push(
                    CommandBody::RescanFolders {
                        folders,
                        filter: filter.into(),
                        add_new_artists: false,
                        artist_ids: Some(ids),
                    },
                    CommandPriority::Normal,
                    CommandTrigger::Unspecified,
                    self.now(),
                )
                .await?;
        }
        Ok(())
    }

    /// `RefreshAlbumService.Execute(RefreshAlbumCommand)`.
    pub(super) async fn refresh_album_command(
        &self,
        id: i64,
        album_id: Option<i64>,
        is_new: bool,
    ) -> anyhow::Result<()> {
        let Some(album_id) = album_id else {
            return Ok(());
        };
        let metadata = self.lidarr_metadata().await;
        let progress = |message: String| self.progress(id, message);
        let env = RefreshEnv {
            db: &self.db,
            metadata: &metadata,
            now: self.now(),
            progress: &progress,
        };
        let artist = self
            .db
            .call(move |conn| Ok(crate::music::store::get_album(conn, album_id)?.map(|a| a.artist_id)))
            .await?
            .ok_or_else(|| anyhow::anyhow!("Album with ID {album_id} does not exist"))?;
        let mut events = Vec::new();
        let updated = refresh::refresh_album(&env, album_id, None, &mut events).await?;
        if updated && artist > 0 {
            events.push(LibraryEvent::ArtistUpdated(artist));
        }
        self.emit_library_events(events).await;
        if is_new && artist > 0 {
            let path = self
                .db
                .call(move |conn| Ok(crate::music::store::get_artist(conn, artist)?.map(|a| a.path)))
                .await?;
            self.queue
                .push(
                    CommandBody::RescanFolders {
                        folders: path.map(|p| vec![p]),
                        filter: "matched".into(),
                        add_new_artists: false,
                        artist_ids: None,
                    },
                    CommandPriority::Normal,
                    CommandTrigger::Unspecified,
                    self.now(),
                )
                .await?;
        }
        Ok(())
    }

    /// `MoveArtistService.MoveSingleArtist`: the folder moved when asked,
    /// the files' rows following it (`ArtistMovedEvent`); the path put
    /// back when the move fails.
    pub(super) async fn move_artist(
        &self,
        id: i64,
        artist_id: i64,
        source: &str,
        destination: &str,
        move_files: bool,
        position: Option<(usize, usize)>,
    ) -> anyhow::Result<()> {
        let name = self
            .db
            .call(move |conn| Ok(crate::music::store::get_artist(conn, artist_id)?.map(|a| a.metadata.name)))
            .await?
            .ok_or_else(|| anyhow::anyhow!("Artist with ID {artist_id} does not exist"))?;
        if !std::path::Path::new(source).is_dir() {
            tracing::debug!("Folder '{source}' for '{name}' does not exist, not moving.");
            return Ok(());
        }
        if move_files {
            match position {
                Some((i, n)) => self.progress(
                    id,
                    format!("Moving {name} from '{source}' to '{destination}' ({}/{n})", i + 1),
                ),
                None => self.progress(id, format!("Moving {name} from '{source}' to '{destination}'")),
            }
            if crate::mediafiles::path_equals(source, destination) {
                self.progress(
                    id,
                    format!("{name} is already in the specified location '{destination}'."),
                );
                return Ok(());
            }
        }
        let outcome: anyhow::Result<()> = if move_files {
            self.watch_reporter().report(&[source, destination]);
            let (src, dst) = (
                std::path::PathBuf::from(source),
                std::path::PathBuf::from(destination),
            );
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                crate::mediafiles::transfer::move_folder(&src, &dst)?;
                Ok(())
            })
            .await?
        } else {
            Ok(())
        };
        match outcome {
            Ok(()) => {
                if move_files {
                    self.progress(id, format!("{name} moved successfully to {destination}"));
                }
                // `MediaFileService.HandleAsync(ArtistMovedEvent)`.
                let (from, to) = (
                    source.trim_end_matches('/').to_string(),
                    destination.trim_end_matches('/').to_string(),
                );
                self.db
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE track_files SET path = ?2 || substr(path, length(?1) + 1)
                              WHERE substr(path, 1, length(?1) + 1) = ?1 || '/'",
                            rusqlite::params![from, to],
                        )?;
                        Ok(())
                    })
                    .await?;
            }
            Err(e) => {
                tracing::error!(error = %e, "Unable to move artist from '{source}' to '{destination}'. Try moving files manually");
                let source = source.to_string();
                self.db
                    .call(move |conn| {
                        conn.execute(
                            "UPDATE artists SET path = ?2 WHERE id = ?1",
                            rusqlite::params![artist_id, source],
                        )?;
                        Ok(())
                    })
                    .await?;
                self.emit(Event::MusicImport(Box::new(MusicImportEvent::ArtistUpdated {
                    artist_id,
                })));
            }
        }
        Ok(())
    }

    /// `Execute(BulkMoveArtistCommand)`: each artist to the folder the
    /// naming gives it under the root folder.
    pub(super) async fn bulk_move_artists(
        &self,
        id: i64,
        root: &str,
        artists: &[(i64, String)],
        move_files: bool,
    ) -> anyhow::Result<()> {
        self.progress(id, format!("Moving {} artist to '{root}'", artists.len()));
        for (index, (artist_id, source)) in artists.iter().enumerate() {
            let artist_id = *artist_id;
            let folder = self
                .db
                .call(move |conn| {
                    let a = crate::music::store::get_artist(conn, artist_id)?
                        .ok_or_else(|| anyhow::anyhow!("Artist with ID {artist_id} does not exist"))?;
                    let naming = crate::music::store::naming(conn)?;
                    Ok(crate::music::naming::artist_folder(
                        &a.metadata.name,
                        a.metadata.genres.get(0).and_then(|g| g.as_str()),
                        &a.metadata.foreign_artist_id,
                        a.metadata.disambiguation.as_deref(),
                        &naming,
                    ))
                })
                .await?;
            let destination = format!("{}/{folder}", root.trim_end_matches('/'));
            self.move_artist(
                id,
                artist_id,
                source,
                &destination,
                move_files,
                Some((index, artists.len())),
            )
            .await?;
        }
        Ok(())
    }

    /// `ArtistScannedHandler`: an artist just added, scanned, gets the
    /// monitoring its add asked for, its search when asked, and loses its
    /// add options.
    pub(super) async fn after_artist_scanned(&self, artist_ids: &[i64]) -> anyhow::Result<()> {
        // `UpdateTrackFileService.Handle(ArtistScannedEvent)`: the files'
        // dates, as the settings ask.
        let config = self
            .db
            .call(|c| crate::store::config::MediaManagementConfig::load(c))
            .await?;
        if config.file_date != crate::store::config::FileDateType::None {
            let (db, ids) = (self.db.clone(), artist_ids.to_vec());
            tokio::task::spawn_blocking(move || {
                for id in ids {
                    crate::music::import::filedate::handle_scanned(&db, &config, id);
                }
            })
            .await?;
        }
        for &artist_id in artist_ids {
            let now = self.now();
            let search = self
                .db
                .call(move |conn| crate::music::manage::apply_add_options(conn, artist_id, now))
                .await?;
            let Some(search) = search else {
                // `AlbumAddedService.SearchForRecentlyAdded`: an artist
                // with no add options searches the albums flagged on add
                // and those its last refresh found already released.
                self.search_recently_added(artist_id).await?;
                continue;
            };
            self.emit(Event::MusicImport(Box::new(MusicImportEvent::ArtistUpdated {
                artist_id,
            })));
            // `ArtistAddCompletedEvent`.
            if let Some(notifier) = &self.music_notifier {
                notifier.on_artist_add(artist_id, self.now()).await;
            }
            if search {
                self.queue
                    .push(
                        CommandBody::MissingAlbumSearch {
                            artist_id: Some(artist_id),
                        },
                        CommandPriority::Normal,
                        CommandTrigger::Unspecified,
                        self.now(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// `AlbumAddedService.Handle(AlbumInfoRefreshedEvent)`: for a monitored
    /// artist with no add options, the new albums that are monitored and
    /// out (released before tomorrow), kept until the artist is scanned.
    async fn remember_added_albums(&self, artist_id: i64, added: Vec<i64>) {
        let tomorrow = self.now() + chrono::Duration::days(1);
        let found = self
            .db
            .call(move |conn| {
                let artist: Option<(bool, Option<String>)> = conn
                    .query_row(
                        "SELECT monitored, add_options FROM artists WHERE id = ?1",
                        [artist_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((monitored, options)) = artist else {
                    return Ok(Vec::new());
                };
                let has_options = options.is_some_and(|o| !o.trim().is_empty() && o.trim() != "null");
                if has_options || !monitored {
                    return Ok(Vec::new());
                }
                let mut out = Vec::new();
                for id in added {
                    let row: Option<(bool, Option<String>)> = conn
                        .query_row(
                            "SELECT monitored, release_date FROM albums WHERE id = ?1",
                            [id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((true, Some(date))) = row else { continue };
                    if crate::music::decision::parse_date(&date).is_some_and(|d| d < tomorrow) {
                        out.push(id);
                    }
                }
                Ok(out)
            })
            .await
            .unwrap_or_default();
        if !found.is_empty() {
            if let Ok(mut cache) = self.refreshed_search.lock() {
                cache.insert(artist_id, found);
            }
        }
    }

    /// `AlbumAddedService.SearchForRecentlyAdded`: the albums flagged
    /// `searchForNewAlbum` (their flag cleared) and those the last refresh
    /// remembered, searched in one `AlbumSearch`.
    async fn search_recently_added(&self, artist_id: i64) -> anyhow::Result<()> {
        let mut ids = self
            .db
            .call(move |conn| {
                let flagged: Vec<(i64, String)> = conn
                    .prepare(
                        "SELECT b.id, b.add_options FROM albums b JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
                          WHERE a.id = ?1 AND b.add_options IS NOT NULL ORDER BY b.id",
                    )?
                    .query_map([artist_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                let mut out = Vec::new();
                for (id, options) in flagged {
                    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&options) else { continue };
                    if v["searchForNewAlbum"].as_bool() == Some(true) {
                        v["searchForNewAlbum"] = serde_json::json!(false);
                        conn.execute(
                            "UPDATE albums SET add_options = ?2 WHERE id = ?1",
                            rusqlite::params![id, v.to_string()],
                        )?;
                        out.push(id);
                    }
                }
                Ok(out)
            })
            .await?;
        let remembered = self
            .refreshed_search
            .lock()
            .ok()
            .and_then(|mut cache| cache.remove(&artist_id))
            .unwrap_or_default();
        ids.extend(remembered);
        if ids.is_empty() {
            return Ok(());
        }
        self.queue
            .push(
                CommandBody::AlbumSearch { album_ids: ids },
                CommandPriority::Normal,
                CommandTrigger::Unspecified,
                self.now(),
            )
            .await?;
        Ok(())
    }

    /// What tag writing reads: the settings, this installation's covers.
    pub(super) async fn tag_settings(&self) -> anyhow::Result<TagSettings> {
        let covers = self.media_cover_dir.read().map(|d| d.clone()).ok().flatten();
        let mut settings = self.db.call(move |conn| TagSettings::load(conn, covers)).await?;
        settings.changes = self.watch_reporter();
        Ok(settings)
    }

    /// Each file re-tagged, off the runtime's threads; a file that fails is
    /// logged and the others go on.
    async fn write_tags_of(&self, settings: &TagSettings, files: Vec<i64>) {
        for file_id in files {
            let (db, settings) = (self.db.clone(), settings.clone());
            let written = tokio::task::spawn_blocking(move || {
                crate::music::import::retag::write_tags(&db, &settings, file_id, false, true)
            })
            .await;
            match written {
                Ok(Ok(None)) => {}
                Ok(Ok(Some(retagged))) => {
                    if let Some(notifier) = &self.music_notifier {
                        notifier.on_track_retag(&retagged, self.now()).await;
                    }
                }
                Ok(Err(e)) => tracing::error!(error = %e, file_id, "Failed to write tags"),
                Err(e) => tracing::error!(error = %e, file_id, "Failed to write tags"),
            }
        }
    }

    /// `AudioTagService.Execute(RetagFilesCommand)`.
    pub(super) async fn retag_files(&self, id: i64, artist_id: i64, files: &[i64]) -> anyhow::Result<()> {
        let ids = files.to_vec();
        let (name, existing) = self
            .db
            .call(move |conn| {
                let artist = crate::music::store::get_artist(conn, artist_id)?
                    .ok_or_else(|| anyhow::anyhow!("Artist with ID {artist_id} does not exist"))?;
                let mut existing = Vec::new();
                for f in ids {
                    if !crate::music::store::track_files_where(conn, "WHERE f.id = ?1", [f])?.is_empty() {
                        existing.push(f);
                    }
                }
                Ok((artist.metadata.name, existing))
            })
            .await?;
        let settings = self.tag_settings().await?;
        self.progress(id, format!("Re-tagging {} files for {}", existing.len(), name));
        self.write_tags_of(&settings, existing).await;
        self.progress(id, format!("Selected track files re-tagged for {name}"));
        Ok(())
    }

    /// `AudioTagService.Execute(RetagArtistCommand)`.
    pub(super) async fn retag_artists(&self, id: i64, artist_ids: &[i64]) -> anyhow::Result<()> {
        tracing::debug!("Re-tagging all files for selected artists");
        let settings = self.tag_settings().await?;
        for &artist_id in artist_ids {
            let found = self
                .db
                .call(move |conn| {
                    let Some(artist) = crate::music::store::get_artist(conn, artist_id)? else {
                        return Ok(None);
                    };
                    let files = crate::music::store::track_files_where(
                        conn,
                        "JOIN albums b ON b.id = f.album_id WHERE b.artist_metadata_id = ?1 ORDER BY f.id",
                        [artist.metadata.id],
                    )?;
                    Ok(Some((
                        artist.metadata.name,
                        files.into_iter().map(|f| f.id).collect::<Vec<_>>(),
                    )))
                })
                .await?;
            let Some((name, files)) = found else { continue };
            self.progress(id, format!("Re-tagging all files in artist: {name}"));
            self.write_tags_of(&settings, files).await;
            self.progress(id, format!("All track files re-tagged for {name}"));
        }
        Ok(())
    }
}
