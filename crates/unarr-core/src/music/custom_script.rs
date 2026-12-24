//! Lidarr's *Custom Script* connection, after its `CustomScript`: the
//! environment variables of the events about artists and albums. The
//! settings, the test, the health and update events and the runner are the
//! ones Sonarr's connections have (`crate::notifications::custom_script`,
//! `script`): Lidarr's source says the same of them, name for name.
//!
//! The names are not regular in the original either: an artist added or
//! deleted has a title where the other events have a name, and an album
//! deleted says whether the artist's files went.

use serde_json::Value;

use super::notifications::{quality_name, GrabInfo, Library};
use crate::downloads::grab::file_flag_names;
use crate::music::decision::{parse_date, quality_of};
use crate::music::import::events::AlbumImported;
use crate::music::import::retag::Retagged;
use crate::music::store::{Album, AlbumRelease, Track, TrackFile};
use crate::notifications::custom_script::{boolean, date, event, joined, NULL_REFERENCE};
use crate::notifications::script::Variables;
use crate::notifications::Context;

/// A stored date as `DateTime.ToString()` writes it; empty when missing.
fn stored_date(stored: Option<&str>) -> String {
    stored.and_then(parse_date).map(date).unwrap_or_default()
}

/// An event with the artist's variables, but for its name and its path.
fn artist_event(event_type: &str, lib: &Library, ctx: &Context<'_>) -> Variables {
    let metadata = &lib.artist.metadata;
    let genres = metadata.genres.as_array().map_or(&[][..], Vec::as_slice);
    let mut v = event(event_type, ctx);
    v.set("Lidarr_Artist_Id", lib.artist.id.to_string())
        .set("Lidarr_Artist_MBId", &metadata.foreign_artist_id)
        .set(
            "Lidarr_Artist_Type",
            metadata.artist_type.as_deref().unwrap_or(""),
        )
        .set(
            "Lidarr_Artist_Genres",
            joined("|", genres, |g| g.as_str().unwrap_or("").to_string()),
        )
        .set("Lidarr_Artist_Tags", lib.tag_labels.join("|"));
    v
}

/// The same with the artist's name and path.
fn named_artist_event(event_type: &str, lib: &Library, ctx: &Context<'_>) -> Variables {
    let mut v = artist_event(event_type, lib, ctx);
    v.set("Lidarr_Artist_Name", &lib.artist.metadata.name)
        .set("Lidarr_Artist_Path", &lib.artist.path);
    v
}

fn set_album(v: &mut Variables, album: &Album) {
    v.set("Lidarr_Album_Id", album.id.to_string())
        .set("Lidarr_Album_Title", &album.title)
        .set("Lidarr_Album_Overview", album.overview.as_deref().unwrap_or(""))
        .set("Lidarr_Album_MBId", &album.foreign_album_id)
        .set(
            "Lidarr_Album_ReleaseDate",
            stored_date(album.release_date.as_deref()),
        );
}

/// `OnGrab`. The artist's path is not among them.
pub(super) fn grab(lib: &Library, grab: &GrabInfo<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let (remote, release) = (grab.remote, &grab.remote.release);
    let parsed = remote.parsed.as_ref().ok_or(NULL_REFERENCE)?;
    let quality = remote.quality();
    // In the release's order, not the library's.
    let albums: Vec<&Album> = remote.albums.iter().map(|a| &a.album).collect();
    let mut v = artist_event("Grab", lib, ctx);
    v.set("Lidarr_Artist_Name", &lib.artist.metadata.name)
        .set("Lidarr_Release_AlbumCount", albums.len().to_string())
        .set(
            "Lidarr_Release_AlbumReleaseDates",
            joined(",", &albums, |a| stored_date(a.release_date.as_deref())),
        )
        .set(
            "Lidarr_Release_AlbumTitles",
            joined("|", &albums, |a| a.title.clone()),
        )
        .set(
            "Lidarr_Release_AlbumOverviews",
            joined("|", &albums, |a| a.overview.clone().unwrap_or_default()),
        )
        .set(
            "Lidarr_Release_AlbumMBIds",
            joined("|", &albums, |a| a.foreign_album_id.clone()),
        )
        .set("Lidarr_Release_Title", &release.title)
        .set("Lidarr_Release_Indexer", &release.indexer)
        .set("Lidarr_Release_Size", release.size.to_string())
        .set("Lidarr_Release_Quality", quality_name(&quality))
        .set("Lidarr_Release_QualityVersion", quality.version.to_string())
        .set(
            "Lidarr_Release_ReleaseGroup",
            parsed.release_group.as_deref().unwrap_or(""),
        )
        .set(
            "Lidarr_Release_IndexerFlags",
            file_flag_names(release.indexer_flags),
        )
        .set("Lidarr_Download_Client", grab.client_name)
        .set("Lidarr_Download_Client_Type", grab.client_type)
        .set("Lidarr_Download_Id", grab.download_id.unwrap_or(""))
        // Unarr's Lidarr matches no custom format (`upstream/lidarr-wontport.md`).
        .set("Lidarr_Release_CustomFormat", "")
        .set(
            "Lidarr_Release_CustomFormatScore",
            remote.custom_format_score.to_string(),
        );
    Ok(v)
}

/// `OnReleaseImport`. The original reads the release picked without
/// looking whether there is one.
pub(super) fn release_import(
    lib: &Library,
    album: &Album,
    release: Option<&AlbumRelease>,
    ev: &AlbumImported,
    ctx: &Context<'_>,
) -> Result<Variables, String> {
    let release = release.ok_or(NULL_REFERENCE)?;
    let item = ev.download.as_ref();
    let mut v = named_artist_event("AlbumDownload", lib, ctx);
    set_album(&mut v, album);
    v.set("Lidarr_AlbumRelease_MBId", &release.foreign_release_id)
        .set(
            "Lidarr_Download_Client",
            item.map_or("", |i| i.client.name.as_str()),
        )
        .set(
            "Lidarr_Download_Client_Type",
            item.map_or("", |i| i.client.kind.display_name()),
        )
        .set("Lidarr_Download_Id", item.map_or("", |i| i.download_id.as_str()));
    if !ev.imported.is_empty() {
        v.set(
            "Lidarr_AddedTrackPaths",
            joined("|", &ev.imported, |f| f.path.clone()),
        );
    }
    if !ev.old_files.is_empty() {
        v.set(
            "Lidarr_DeletedPaths",
            joined("|", &ev.old_files, |f| f.path.clone()),
        )
        .set(
            "Lidarr_DeletedDateAdded",
            joined("|", &ev.old_files, |f| stored_date(Some(&f.date_added))),
        );
    }
    Ok(v)
}

/// `OnRename`: each file with the path it had.
pub(super) fn rename(lib: &Library, renamed: &[(TrackFile, String)], ctx: &Context<'_>) -> Variables {
    let mut v = named_artist_event("Rename", lib, ctx);
    v.set(
        "Lidarr_TrackFile_Ids",
        joined(",", renamed, |(f, _)| f.id.to_string()),
    )
    .set(
        "Lidarr_TrackFile_Paths",
        joined("|", renamed, |(f, _)| f.path.clone()),
    )
    .set(
        "Lidarr_TrackFile_PreviousPaths",
        joined("|", renamed, |(_, previous)| previous.clone()),
    );
    v
}

/// `Diff.ToJson()`: a dictionary of `Tuple<string, string>` by Newtonsoft,
/// indented, the first letter of each name in lower case, nulls left out.
/// Written by hand to keep the order of the changes.
fn diff_json(changes: &[(&'static str, Option<String>, Option<String>)]) -> String {
    let entries = joined(",\n", changes, |(field, old, new)| {
        let name = field[..1].to_ascii_lowercase() + &field[1..];
        let items: Vec<String> = [("item1", old), ("item2", new)]
            .into_iter()
            .filter_map(|(item, value)| {
                let value = Value::from(value.as_deref()?);
                Some(format!("    \"{item}\": {value}"))
            })
            .collect();
        if items.is_empty() {
            format!("  \"{name}\": {{}}")
        } else {
            format!("  \"{name}\": {{\n{}\n  }}", items.join(",\n"))
        }
    });
    if entries.is_empty() {
        "{}".into()
    } else {
        format!("{{\n{entries}\n}}")
    }
}

/// `OnTrackRetag`. During an import the original tells of the file before
/// it has an id, and gives 0; here it has one.
pub(super) fn track_retag(
    lib: &Library,
    album: &Album,
    release: &AlbumRelease,
    file: &TrackFile,
    tracks: &[Track],
    ev: &Retagged,
    ctx: &Context<'_>,
) -> Variables {
    let quality = quality_of(&file.quality);
    let mut v = named_artist_event("TrackRetag", lib, ctx);
    set_album(&mut v, album);
    v.set("Lidarr_AlbumRelease_MBId", &release.foreign_release_id)
        .set("Lidarr_TrackFile_Id", file.id.to_string())
        .set("Lidarr_TrackFile_TrackCount", tracks.len().to_string())
        .set("Lidarr_TrackFile_Path", &file.path)
        .set(
            "Lidarr_TrackFile_TrackIds",
            joined(",", tracks, |t| t.id.to_string()),
        )
        .set(
            "Lidarr_TrackFile_TrackNumbers",
            joined(",", tracks, |t| t.track_number.clone().unwrap_or_default()),
        )
        .set(
            "Lidarr_TrackFile_TrackTitles",
            joined("|", tracks, |t| t.title.clone().unwrap_or_default()),
        )
        .set("Lidarr_TrackFile_Quality", quality_name(&quality))
        .set("Lidarr_TrackFile_QualityVersion", quality.version.to_string())
        .set(
            "Lidarr_TrackFile_ReleaseGroup",
            file.release_group.as_deref().unwrap_or(""),
        )
        .set(
            "Lidarr_TrackFile_SceneName",
            file.scene_name.as_deref().unwrap_or(""),
        )
        .set("Lidarr_Tags_Diff", diff_json(&ev.changes))
        .set("Lidarr_Tags_Scrubbed", boolean(ev.scrubbed));
    v
}

fn titled_artist_event(event_type: &str, lib: &Library, ctx: &Context<'_>) -> Variables {
    let mut v = artist_event(event_type, lib, ctx);
    v.set("Lidarr_Artist_Title", &lib.artist.metadata.name)
        .set("Lidarr_Artist_Path", &lib.artist.path);
    v
}

/// `OnArtistAdd`.
pub(super) fn artist_add(lib: &Library, ctx: &Context<'_>) -> Variables {
    titled_artist_event("ArtistAdd", lib, ctx)
}

/// `OnArtistDelete`.
pub(super) fn artist_delete(lib: &Library, deleted_files: bool, ctx: &Context<'_>) -> Variables {
    let mut v = titled_artist_event("ArtistDeleted", lib, ctx);
    v.set("Lidarr_Artist_DeletedFiles", boolean(deleted_files));
    v
}

/// `OnAlbumDelete`.
pub(super) fn album_delete(
    lib: &Library,
    album: &Album,
    deleted_files: bool,
    ctx: &Context<'_>,
) -> Variables {
    let mut v = named_artist_event("AlbumDeleted", lib, ctx);
    set_album(&mut v, album);
    v.set("Lidarr_Artist_DeletedFiles", boolean(deleted_files));
    v
}

#[cfg(test)]
#[path = "custom_script_tests.rs"]
pub(crate) mod tests;
