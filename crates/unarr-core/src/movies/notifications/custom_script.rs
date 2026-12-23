//! The variables of Radarr's *Custom Script* connection, after its
//! `CustomScript`. The settings, the test, the health and update events,
//! and the forms of the values are the series side's
//! (`crate::notifications::custom_script`); `script` runs it.
//!
//! What Radarr does its own way: it runs on .NET 10, where a null value
//! leaves the variable out instead of giving it empty (`set_if_some`), and
//! a download that matches no movie still starts the script.

use super::{
    quality_name, tag_labels, webhook, DownloadMessage, GrabMessage, ManualInteractionMessage,
    MovieDeleteMessage, MovieFileDeleteMessage,
};
use crate::downloads::failed::pascal;
use crate::mediafiles::{join, relative_path};
use crate::movies::import::events::MovieFileRenamed;
use crate::movies::model::{Movie, MovieFile};
use crate::movies::naming::three_letter_code;
use crate::movies::quality::indexer_flags_text;
use crate::notifications::custom_script::{
    boolean, date, directory_name, event, joined, set_client, set_media_info, NULL_REFERENCE,
};
use crate::notifications::script::Variables;
use crate::notifications::Context;

/// What every event about a movie says of it, but for its path (a grab has
/// none). A movie whose original language has no code (`Unknown`,
/// `Flemish`) stops the original.
fn movie_event(event_type: &str, movie: &Movie, ctx: &Context<'_>) -> Result<Variables, String> {
    let language = three_letter_code(movie.metadata.original_language_id).ok_or(NULL_REFERENCE)?;
    let mut v = event(event_type, ctx);
    set_movie(&mut v, movie, ctx);
    v.set("Radarr_Movie_OriginalLanguage", language);
    Ok(v)
}

fn set_movie(v: &mut Variables, movie: &Movie, ctx: &Context<'_>) {
    let md = &movie.metadata;
    v.set("Radarr_Movie_Id", movie.id.to_string())
        .set("Radarr_Movie_Title", &md.title)
        .set("Radarr_Movie_Year", md.year.to_string())
        .set("Radarr_Movie_Genres", md.genres.join("|"))
        .set("Radarr_Movie_Tags", tag_labels(ctx.tags, movie).join("|"))
        .set("Radarr_Movie_ImdbId", md.imdb_id.as_deref().unwrap_or(""))
        .set("Radarr_Movie_TmdbId", md.tmdb_id.to_string());
}

/// The dates a grab, an import and a rename have. A missing one is empty:
/// `ToString()` of a nullable date gives no null.
fn set_dates(v: &mut Variables, movie: &Movie) {
    let md = &movie.metadata;
    v.set(
        "Radarr_Movie_In_Cinemas_Date",
        md.in_cinemas.map(date).unwrap_or_default(),
    )
    .set(
        "Radarr_Movie_Physical_Release_Date",
        md.physical_release.map(date).unwrap_or_default(),
    );
}

fn set_overview(v: &mut Variables, movie: &Movie) {
    v.set_if_some("Radarr_Movie_Overview", movie.metadata.overview.as_deref());
}

/// The variables an imported file and a deleted one share.
fn set_file(v: &mut Variables, movie: &Movie, file: &MovieFile) {
    v.set("Radarr_MovieFile_Id", file.id.to_string())
        .set("Radarr_MovieFile_RelativePath", &file.relative_path)
        .set("Radarr_MovieFile_Path", join(&movie.path, &file.relative_path))
        .set("Radarr_MovieFile_Quality", quality_name(&file.quality))
        .set(
            "Radarr_MovieFile_QualityVersion",
            file.quality.version.to_string(),
        )
        .set(
            "Radarr_MovieFile_ReleaseGroup",
            file.release_group.as_deref().unwrap_or(""),
        )
        .set(
            "Radarr_MovieFile_SceneName",
            file.scene_name.as_deref().unwrap_or(""),
        );
}

/// `OnGrab`.
pub fn grab(m: &GrabMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let (remote, release) = (m.remote, &m.remote.release);
    let parsed = remote.parsed.as_ref().ok_or(NULL_REFERENCE)?;
    let mut v = movie_event("Grab", m.movie, ctx)?;
    set_dates(&mut v, m.movie);
    set_overview(&mut v, m.movie);
    v.set("Radarr_Release_Title", &release.title)
        .set("Radarr_Release_Indexer", &release.indexer)
        .set("Radarr_Release_Size", release.size.to_string())
        .set(
            "Radarr_Release_ReleaseGroup",
            parsed.release_group.as_deref().unwrap_or(""),
        )
        .set("Radarr_Release_Quality", quality_name(&m.quality))
        .set("Radarr_Release_QualityVersion", m.quality.version.to_string())
        // Not `Radarr_Release_IndexerFlags`.
        .set("Radarr_IndexerFlags", indexer_flags_text(release.indexer_flags))
        .set("Radarr_Download_Client", m.download_client_name)
        .set("Radarr_Download_Client_Type", m.download_client_type)
        .set("Radarr_Download_Id", m.download_id.unwrap_or(""))
        .set(
            "Radarr_Release_CustomFormat",
            joined("|", &remote.custom_formats, |f| f.name.clone()),
        )
        .set(
            "Radarr_Release_CustomFormatScore",
            remote.custom_format_score.to_string(),
        );
    Ok(v)
}

/// `OnDownload`: a file imported.
pub fn download(m: &DownloadMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = movie_event("Download", m.movie, ctx)?;
    v.set("Radarr_IsUpgrade", boolean(!m.old_files.is_empty()))
        .set("Radarr_Movie_Path", &m.movie.path);
    set_dates(&mut v, m.movie);
    set_overview(&mut v, m.movie);
    set_file(&mut v, m.movie, m.file);
    v.set("Radarr_MovieFile_SourcePath", m.source_path)
        .set("Radarr_MovieFile_SourceFolder", directory_name(m.source_path));
    set_client(&mut v, "Radarr", m.client, m.download_id);
    set_media_info(
        &mut v,
        "Radarr_MovieFile",
        m.file.media_info.as_ref(),
        crate::Personality::Radarr,
    );
    v.set(
        "Radarr_MovieFile_CustomFormat",
        joined("|", m.custom_formats, |f| f.name.clone()),
    )
    .set(
        "Radarr_MovieFile_CustomFormatScore",
        m.custom_format_score.to_string(),
    )
    .set_if_some(
        "Radarr_Release_Indexer",
        m.release.and_then(|r| r.indexer.as_deref()),
    )
    .set_if_some("Radarr_Release_Size", m.release.map(|r| r.size.to_string()))
    .set_if_some("Radarr_Release_Title", m.release.map(|r| r.title.as_str()));
    if !m.old_files.is_empty() {
        let old = m.old_files;
        v.set(
            "Radarr_DeletedRelativePaths",
            joined("|", old, |d| d.file.relative_path.clone()),
        )
        .set(
            "Radarr_DeletedPaths",
            joined("|", old, |d| join(&m.movie.path, &d.file.relative_path)),
        )
        .set(
            "Radarr_DeletedDateAdded",
            joined("|", old, |d| date(d.file.date_added)),
        )
        .set(
            "Radarr_DeletedRecycleBinPaths",
            joined("|", old, |d| d.recycle_bin_path.clone().unwrap_or_default()),
        );
    }
    Ok(v)
}

/// `OnMovieRename`.
pub fn rename(movie: &Movie, renamed: &[MovieFileRenamed], ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = movie_event("Rename", movie, ctx)?;
    v.set("Radarr_Movie_Path", &movie.path);
    set_dates(&mut v, movie);
    v.set(
        "Radarr_MovieFile_Ids",
        joined(",", renamed, |r| r.file.id.to_string()),
    )
    .set(
        "Radarr_MovieFile_RelativePaths",
        joined("|", renamed, |r| r.file.relative_path.clone()),
    )
    .set(
        "Radarr_MovieFile_Paths",
        joined("|", renamed, |r| join(&movie.path, &r.file.relative_path)),
    )
    .set(
        "Radarr_MovieFile_PreviousRelativePaths",
        joined("|", renamed, |r| {
            relative_path(&r.movie.path, &r.original_path).to_string()
        }),
    )
    .set(
        "Radarr_MovieFile_PreviousPaths",
        joined("|", renamed, |r| r.original_path.clone()),
    );
    Ok(v)
}

/// `OnMovieAdded`. A movie without its options stops the original.
pub fn movie_added(movie: &Movie, ctx: &Context<'_>) -> Result<Variables, String> {
    let method = webhook::movie_add_method(movie)?;
    let mut v = movie_event("MovieAdded", movie, ctx)?;
    v.set("Radarr_Movie_Path", &movie.path)
        .set("Radarr_Movie_AddMethod", pascal(&method));
    Ok(v)
}

/// `OnMovieFileDelete`.
pub fn movie_file_delete(m: &MovieFileDeleteMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = movie_event("MovieFileDelete", m.movie, ctx)?;
    v.set("Radarr_MovieFile_DeleteReason", m.reason.as_str())
        .set("Radarr_Movie_Path", &m.movie.path);
    set_overview(&mut v, m.movie);
    set_file(&mut v, m.movie, m.file);
    v.set("Radarr_MovieFile_Size", m.file.size.to_string());
    Ok(v)
}

/// `OnMovieDelete`. The folder's size is the size of the movie's file, and
/// only there when that file went.
pub fn movie_delete(m: &MovieDeleteMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = movie_event("MovieDelete", m.movie, ctx)?;
    v.set("Radarr_Movie_Path", &m.movie.path)
        .set("Radarr_Movie_DeletedFiles", boolean(m.deleted_files));
    set_overview(&mut v, m.movie);
    let size = m.file_size.filter(|_| m.deleted_files);
    v.set_if_some("Radarr_Movie_Folder_Size", size.map(|s| s.to_string()));
    Ok(v)
}

/// `OnManualInteractionRequired`. Unlike the other events it goes on
/// without a code for the language, and without a movie.
pub fn manual_interaction_required(m: &ManualInteractionMessage<'_>, ctx: &Context<'_>) -> Variables {
    let item = &m.tracked.item;
    let mut v = event("ManualInteractionRequired", ctx);
    match m.movie {
        Some(movie) => {
            set_movie(&mut v, movie, ctx);
            v.set_if_some(
                "Radarr_Movie_OriginalLanguage",
                three_letter_code(movie.metadata.original_language_id),
            )
            .set("Radarr_Movie_Path", &movie.path);
            set_overview(&mut v, movie);
        }
        None => {
            v.set("Radarr_Movie_Genres", "")
                .set("Radarr_Movie_Tags", "")
                .set("Radarr_Movie_ImdbId", "");
        }
    }
    set_client(&mut v, "Radarr", Some(&item.client), Some(&item.download_id));
    v.set("Radarr_Download_Size", item.total_size.to_string())
        .set("Radarr_Download_Title", &item.title);
    v
}
