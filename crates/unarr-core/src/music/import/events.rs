//! What an import raises, for the hub and the notifications: the
//! original's `AlbumEditedEvent`, `TrackImportedEvent`,
//! `TrackFileDeletedEvent`, `AlbumImportedEvent`, `DownloadCompletedEvent`
//! and `AlbumImportIncompleteEvent`. The history rows they stand for are
//! written with the import itself.

use crate::downloadclients::DownloadClientItem;
use crate::downloads::StatusMessage;
use crate::music::store::TrackFile;

/// `DeleteMediaFileReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteReason {
    MissingFromDisk,
    Manual,
    Upgrade,
    NoLinkedEpisodes,
    ManualOverride,
}

impl DeleteReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DeleteReason::MissingFromDisk => "MissingFromDisk",
            DeleteReason::Manual => "Manual",
            DeleteReason::Upgrade => "Upgrade",
            DeleteReason::NoLinkedEpisodes => "NoLinkedEpisodes",
            DeleteReason::ManualOverride => "ManualOverride",
        }
    }
}

/// A file imported: `TrackImportedEvent`.
#[derive(Debug, Clone)]
pub struct TrackImported {
    pub artist_id: i64,
    pub album_id: i64,
    pub track_ids: Vec<i64>,
    pub file: TrackFile,
    pub new_download: bool,
}

/// An album's files imported: `AlbumImportedEvent`.
#[derive(Debug, Clone)]
pub struct AlbumImported {
    pub artist_id: i64,
    pub album_id: i64,
    pub release_id: i64,
    pub imported: Vec<TrackFile>,
    pub old_files: Vec<TrackFile>,
    pub new_download: bool,
    pub download: Option<DownloadClientItem>,
}

/// A download's import that left tracks behind: `AlbumImportIncompleteEvent`.
#[derive(Debug, Clone)]
pub struct ImportIncomplete {
    pub artist_id: i64,
    pub album_ids: Vec<i64>,
    pub item: DownloadClientItem,
    pub status_messages: Vec<StatusMessage>,
    pub release_title: String,
    pub quality: crate::model::QualityModel,
    pub release_group: Option<String>,
    pub indexer: Option<String>,
}

#[derive(Debug, Clone)]
pub enum MusicImportEvent {
    /// `AlbumEditedEvent`: the release the import picked is now monitored.
    AlbumEdited {
        album_id: i64,
    },
    TrackImported(Box<TrackImported>),
    /// `TrackFileDeletedEvent`.
    TrackFileDeleted {
        file: Box<TrackFile>,
        artist_id: i64,
        reason: DeleteReason,
        /// The tracks the file had, told to the UI as updated (the track
        /// file routes' deletions; the import's and the scan's tell none).
        track_ids: Vec<i64>,
    },
    AlbumImported(Box<AlbumImported>),
    /// The import of a download's folder is done, and the original deletes
    /// it here if no music is left: after the notifications of its files,
    /// before `DownloadCompletedEvent`. The runtime does.
    FolderImported {
        folder: String,
    },
    /// `DownloadCompletedEvent`.
    DownloadCompleted {
        artist_id: i64,
        download_id: String,
    },
    AlbumImportIncomplete(Box<ImportIncomplete>),
    /// `ArtistScannedEvent` and the statistics it refreshes.
    ArtistScanned {
        artist_id: i64,
    },
    /// `TrackFileRenamedEvent`.
    TrackFileRenamed {
        file: Box<TrackFile>,
        artist_id: i64,
        previous_path: String,
    },
    /// `ArtistUpdatedEvent` (a refresh, an edit, a move).
    ArtistUpdated {
        artist_id: i64,
    },
    /// `AlbumUpdatedEvent`.
    AlbumUpdated {
        album_id: i64,
    },
    /// `AlbumDeletedEvent`.
    AlbumDeleted {
        album_id: i64,
    },
    /// `ArtistsDeletedEvent`, one artist.
    ArtistDeleted {
        artist_id: i64,
    },
    /// `TrackFileRetaggedEvent`.
    TrackFileRetagged(Box<super::retag::Retagged>),
    /// `ArtistRenamedEvent`: the files of an artist renamed.
    ArtistRenamed {
        artist_id: i64,
        renamed: Vec<(TrackFile, String)>,
    },
}
