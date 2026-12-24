//! Sonarr's *Custom Script* connection, after its `CustomScript` and
//! `CustomScriptSettings`: the environment variables of each event, the
//! rules of the settings and the test. `script` runs it. The settings, the
//! test and the events with no media in them are the same in the four
//! applications, each variable named after its own (`sonarr_`, `radarr_`);
//! the other events of Radarr, Prowlarr and Lidarr are in
//! `movies::notifications::custom_script`, `prowlarr::notifications` and
//! `music::custom_script`.
//!
//! Existing scripts read these variables, so each has the original's name
//! and form: enumerations by name, booleans `True` and `False`, dates as
//! .NET writes them in the invariant culture, what is missing empty. Where
//! the original's code throws before it starts the script, the event fails
//! here with the same message.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::script::{self, Variables};
use super::{
    quality_name, ApplicationUpdateMessage, Context, DeleteMessage, DownloadMessage, GrabMessage,
    ImportCompleteMessage, ManualInteractionMessage, TestOutcome,
};
use crate::downloadclients::ItemClientInfo;
use crate::downloads::failed::pascal;
use crate::downloads::grab::file_flag_names;
use crate::health::HealthCheck;
use crate::mediafiles::events::EpisodeFileRenamed;
use crate::mediafiles::{format, join, relative_path, system_folder_of};
use crate::model::{Episode, EpisodeFile, Series};
use crate::validation::ValidationFailure;

pub(crate) const NULL_REFERENCE: &str = "Object reference not set to an instance of an object.";
const EMPTY_SEQUENCE: &str = "Sequence contains no elements";

/// `CustomScriptSettings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub path: String,
    pub arguments: String,
}

impl Settings {
    pub fn from_value(v: &Value) -> Settings {
        let text = |key: &str| v[key].as_str().unwrap_or("").to_string();
        Settings {
            path: text("path"),
            arguments: text("arguments"),
        }
    }

    /// `CustomScriptSettingsValidator`. An invalid path is said to be one
    /// and no more: the original goes on to compare it with the system
    /// folders, which throws on such a path. Those are `personality`'s.
    pub fn validate(&self, personality: crate::Personality) -> Vec<ValidationFailure> {
        let mut failures = Vec::new();
        let path = &self.path;
        if !path.starts_with('/') || path.contains('\0') {
            failures.push(ValidationFailure::setting(
                "Path",
                &format!("Invalid Path: '{path}'"),
                path.as_str().into(),
            ));
        } else if let Some((_, system)) = system_folder_of(personality, path) {
            failures.push(ValidationFailure::setting(
                "Path",
                &format!("Must not be a descendant of '{system}'"),
                path.as_str().into(),
            ));
        }
        if !self.arguments.trim().is_empty() {
            failures.push(ValidationFailure::setting(
                "Arguments",
                "Arguments are no longer supported for custom scripts",
                self.arguments.as_str().into(),
            ));
        }
        failures
    }
}

/// `DateTime.ToString()` in the invariant culture, the one of a process
/// whose locale is not set, as in a container.
pub(crate) fn date(d: DateTime<Utc>) -> String {
    d.format("%m/%d/%Y %H:%M:%S").to_string()
}

/// `bool.ToString()`.
pub(crate) fn boolean(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

/// `string.Join`: a null among the values is empty.
pub(crate) fn joined<T>(separator: &str, items: &[T], text: impl Fn(&T) -> String) -> String {
    items.iter().map(text).collect::<Vec<_>>().join(separator)
}

/// `Path.GetDirectoryName`, empty where it is null.
pub(crate) fn directory_name(path: &str) -> String {
    let Some(slash) = path.rfind('/') else {
        return String::new();
    };
    let parent = path[..slash].trim_end_matches('/');
    let absolute = path.starts_with('/');
    let folders: Vec<&str> = parent.split('/').filter(|s| !s.is_empty()).collect();
    match (absolute, folders.is_empty()) {
        // The root itself has none.
        (true, true) if path.trim_matches('/').is_empty() => String::new(),
        (true, _) => format!("/{}", folders.join("/")),
        (false, _) => folders.join("/"),
    }
}

/// `IsoLanguages.Get(language).ThreeLetterCode`, by the language's id.
fn three_letter_code(language: i64) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "eng", "fra", "spa", "deu", "ita", "dan", "nld", "jpn", "isl", "zho", "rus", "pol", "vie", "swe",
        "nor", "fin", "tur", "por", "nld", "ell", "kor", "hun", "heb", "lit", "ces", "ara", "hin", "bul",
        "mal", "ukr", "slk", "tha", "por", "spa", "ron", "lav", "fas", "cat", "hrv", "srp", "bos", "est",
        "tam", "ind", "mkd", "slv",
    ];
    usize::try_from(language - 1)
        .ok()
        .and_then(|i| CODES.get(i))
        .copied()
}

/// What every event of every personality has, each name after the
/// application's.
pub(crate) fn event(event_type: &str, ctx: &Context<'_>) -> Variables {
    let app = &ctx.identity.app_name;
    let mut v = Variables::default();
    v.set(&format!("{app}_EventType"), event_type)
        .set(&format!("{app}_InstanceName"), &ctx.identity.instance_name)
        .set(&format!("{app}_ApplicationUrl"), ctx.application_url);
    v
}

/// The series' variables, but for its path (a grab has none). A series
/// whose original language has no code (`Unknown`) stops the original.
fn set_series(v: &mut Variables, series: &Series, ctx: &Context<'_>) -> Result<(), String> {
    let language = three_letter_code(series.original_language_id).ok_or(NULL_REFERENCE)?;
    v.set("Sonarr_Series_Id", series.id.to_string())
        .set("Sonarr_Series_Title", &series.title)
        .set("Sonarr_Series_TitleSlug", &series.title_slug)
        .set("Sonarr_Series_TvdbId", series.tvdb_id.to_string())
        .set("Sonarr_Series_TvMazeId", series.tv_maze_id.to_string())
        .set("Sonarr_Series_TmdbId", series.tmdb_id.to_string())
        .set("Sonarr_Series_ImdbId", series.imdb_id.as_deref().unwrap_or(""))
        .set("Sonarr_Series_Type", pascal(series.series_type.as_str()))
        .set("Sonarr_Series_Year", series.year.to_string())
        .set("Sonarr_Series_OriginalLanguage", language)
        .set("Sonarr_Series_Genres", series.genres.join("|"))
        .set("Sonarr_Series_Tags", ctx.tag_labels(series).join("|"));
    Ok(())
}

fn series_event(event_type: &str, series: &Series, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = event(event_type, ctx);
    set_series(&mut v, series, ctx)?;
    v.set("Sonarr_Series_Path", &series.path);
    Ok(v)
}

/// What a list of episodes says, each variable's name after `prefix`.
fn set_episodes(v: &mut Variables, prefix: &str, episodes: &[Episode]) {
    let name = |what: &str| format!("{prefix}_Episode{what}");
    v.set(
        &name("Numbers"),
        joined(",", episodes, |e| e.episode_number.to_string()),
    )
    .set(
        &name("AirDates"),
        joined(",", episodes, |e| {
            e.air_date.map(|d| d.to_string()).unwrap_or_default()
        }),
    )
    .set(
        &name("AirDatesUtc"),
        joined(",", episodes, |e| e.air_date_utc.map(date).unwrap_or_default()),
    )
    .set(
        &name("Titles"),
        joined("|", episodes, |e| e.title.clone().unwrap_or_default()),
    )
    .set(
        &name("Overviews"),
        joined("|", episodes, |e| e.overview.clone().unwrap_or_default()),
    );
}

fn episode_ids(episodes: &[Episode]) -> String {
    joined(",", episodes, |e| e.id.to_string())
}

/// The variables an imported file and a deleted one share.
fn set_file(v: &mut Variables, series: &Series, file: &EpisodeFile, episodes: &[Episode]) {
    v.set("Sonarr_EpisodeFile_Id", file.id.to_string())
        .set("Sonarr_EpisodeFile_EpisodeCount", episodes.len().to_string())
        .set("Sonarr_EpisodeFile_RelativePath", &file.relative_path)
        .set("Sonarr_EpisodeFile_Path", join(&series.path, &file.relative_path))
        .set("Sonarr_EpisodeFile_EpisodeIds", episode_ids(episodes))
        .set("Sonarr_EpisodeFile_SeasonNumber", file.season_number.to_string());
    set_episodes(v, "Sonarr_EpisodeFile", episodes);
    v.set("Sonarr_EpisodeFile_Quality", quality_name(&file.quality))
        .set(
            "Sonarr_EpisodeFile_QualityVersion",
            file.quality.version.to_string(),
        )
        .set(
            "Sonarr_EpisodeFile_ReleaseGroup",
            file.release_group.as_deref().unwrap_or(""),
        )
        .set(
            "Sonarr_EpisodeFile_SceneName",
            file.scene_name.as_deref().unwrap_or(""),
        );
}

/// The client a download came from, for the application `app`.
pub(crate) fn set_client(
    v: &mut Variables,
    app: &str,
    client: Option<&ItemClientInfo>,
    download_id: Option<&str>,
) {
    v.set(
        &format!("{app}_Download_Client"),
        client.map_or("", |c| c.name.as_str()),
    )
    .set(
        &format!("{app}_Download_Client_Type"),
        client.map_or("", |c| c.kind.display_name()),
    )
    .set(&format!("{app}_Download_Id"), download_id.unwrap_or(""));
}

/// `OnGrab`.
pub fn grab(m: &GrabMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let (remote, release) = (m.remote, &m.remote.release);
    let parsed = remote.parsed.as_ref().ok_or(NULL_REFERENCE)?;
    let first = m.episodes.first().ok_or(EMPTY_SEQUENCE)?;
    let mut v = event("Grab", ctx);
    set_series(&mut v, m.series, ctx)?;
    v.set("Sonarr_Release_EpisodeCount", m.episodes.len().to_string())
        .set("Sonarr_Release_SeasonNumber", first.season_number.to_string());
    set_episodes(&mut v, "Sonarr_Release", m.episodes);
    v.set(
        "Sonarr_Release_AbsoluteEpisodeNumbers",
        joined(",", m.episodes, |e| {
            e.absolute_episode_number
                .map(|n| n.to_string())
                .unwrap_or_default()
        }),
    )
    .set("Sonarr_Release_Title", &release.title)
    .set("Sonarr_Release_Indexer", &release.indexer)
    .set("Sonarr_Release_Size", release.size.to_string())
    .set("Sonarr_Release_Quality", quality_name(&m.quality))
    .set("Sonarr_Release_QualityVersion", m.quality.version.to_string())
    .set(
        "Sonarr_Release_ReleaseGroup",
        parsed.release_group.as_deref().unwrap_or(""),
    )
    .set(
        "Sonarr_Release_IndexerFlags",
        file_flag_names(release.indexer_flags),
    )
    .set("Sonarr_Download_Client", m.download_client_name)
    .set("Sonarr_Download_Client_Type", m.download_client_type)
    .set("Sonarr_Download_Id", m.download_id.unwrap_or(""))
    .set(
        "Sonarr_Release_CustomFormat",
        joined("|", &remote.custom_formats, |f| f.name.clone()),
    )
    .set(
        "Sonarr_Release_CustomFormatScore",
        remote.custom_format_score.to_string(),
    )
    .set(
        "Sonarr_Release_ReleaseType",
        pascal(parsed.release_type().as_str()),
    );
    Ok(v)
}

/// The media info of an imported file, each variable's name after
/// `prefix`. Without any, the variables are empty: the originals, which
/// always have their ffprobe, throw then.
pub(crate) fn set_media_info(
    v: &mut Variables,
    prefix: &str,
    raw: Option<&Value>,
    personality: crate::Personality,
) {
    let mut set = |name: &str, value: Option<String>| {
        v.set(&format!("{prefix}_MediaInfo_{name}"), value.unwrap_or_default());
    };
    let languages = raw.map(format::audio_languages).unwrap_or_default();
    let mut distinct: Vec<String> = Vec::new();
    for language in &languages {
        if !distinct.contains(language) {
            distinct.push(language.clone());
        }
    }
    set("AudioChannels", raw.map(format::audio_channels_text));
    set(
        "AudioCodec",
        raw.and_then(|r| format::primary_audio(r).codec_for(personality)),
    );
    set("AudioLanguages", Some(distinct.join(" / ")));
    set("Languages", Some(languages.join(" / ")));
    set("Height", raw.map(|r| format::int(r, "height").to_string()));
    set("Width", raw.map(|r| format::int(r, "width").to_string()));
    set(
        "Subtitles",
        raw.map(|r| format::subtitle_languages(r).join(" / ")),
    );
    set(
        "VideoCodec",
        raw.and_then(|r| {
            format::video_codec(
                personality,
                format::str(r, "videoFormat"),
                format::str(r, "videoCodecID").unwrap_or(""),
                None,
            )
        }),
    );
    set(
        "VideoDynamicRangeType",
        raw.map(|r| {
            format::dynamic_range_type(format::str(r, "videoHdrFormat").unwrap_or("none")).to_string()
        }),
    );
}

/// `OnDownload`: a file imported.
pub fn download(m: &DownloadMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = series_event("Download", m.series, ctx)?;
    v.set("Sonarr_IsUpgrade", boolean(!m.old_files.is_empty()));
    set_file(&mut v, m.series, m.file, m.episodes);
    v.set("Sonarr_EpisodeFile_SourcePath", m.source_path)
        .set("Sonarr_EpisodeFile_SourceFolder", directory_name(m.source_path));
    set_client(&mut v, "Sonarr", m.client, m.download_id);
    set_media_info(
        &mut v,
        "Sonarr_EpisodeFile",
        m.file.media_info.as_ref(),
        crate::Personality::Sonarr,
    );
    v.set(
        "Sonarr_EpisodeFile_CustomFormat",
        joined("|", m.custom_formats, |f| f.name.clone()),
    )
    .set(
        "Sonarr_EpisodeFile_CustomFormatScore",
        m.custom_format_score.to_string(),
    )
    .set(
        "Sonarr_Release_Indexer",
        m.release.and_then(|r| r.indexer.as_deref()).unwrap_or(""),
    )
    .set(
        "Sonarr_Release_Size",
        m.release.map(|r| r.size.to_string()).unwrap_or_default(),
    )
    .set("Sonarr_Release_Title", m.release.map_or("", |r| r.title.as_str()))
    .set(
        "Sonarr_Release_ReleaseType",
        m.release
            .map(|r| pascal(r.release_type.as_str()))
            .unwrap_or_default(),
    );
    if !m.old_files.is_empty() {
        let old = m.old_files;
        v.set(
            "Sonarr_DeletedRelativePaths",
            joined("|", old, |d| d.file.relative_path.clone()),
        )
        .set(
            "Sonarr_DeletedPaths",
            joined("|", old, |d| join(&m.series.path, &d.file.relative_path)),
        )
        .set(
            "Sonarr_DeletedDateAdded",
            joined("|", old, |d| date(d.file.date_added)),
        )
        .set(
            "Sonarr_DeletedRecycleBinPaths",
            joined("|", old, |d| d.recycle_bin_path.clone().unwrap_or_default()),
        );
    }
    Ok(v)
}

/// `OnImportComplete`: a whole download imported. The event's name is a
/// file's, `Download`.
pub fn import_complete(m: &ImportCompleteMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let first = m.episodes.first().ok_or(EMPTY_SEQUENCE)?;
    let release_type = match m.release {
        Some(release) => release.release_type,
        None => m.files.first().ok_or(EMPTY_SEQUENCE)?.release_type,
    };
    let mut v = series_event("Download", m.series, ctx)?;
    v.set(
        "Sonarr_EpisodeFile_Ids",
        joined("|", m.files, |f| f.id.to_string()),
    )
    .set("Sonarr_EpisodeFile_Count", m.files.len().to_string())
    .set(
        "Sonarr_EpisodeFile_RelativePaths",
        joined("|", m.files, |f| f.relative_path.clone()),
    )
    .set(
        "Sonarr_EpisodeFile_Paths",
        joined("|", m.files, |f| join(&m.series.path, &f.relative_path)),
    )
    .set("Sonarr_EpisodeFile_EpisodeIds", episode_ids(m.episodes))
    .set("Sonarr_EpisodeFile_SeasonNumber", first.season_number.to_string());
    set_episodes(&mut v, "Sonarr_EpisodeFile", m.episodes);
    v.set(
        "Sonarr_EpisodeFile_Qualities",
        joined("|", m.files, |f| quality_name(&f.quality).to_string()),
    )
    .set(
        "Sonarr_EpisodeFile_QualityVersions",
        joined("|", m.files, |f| f.quality.version.to_string()),
    )
    .set(
        "Sonarr_EpisodeFile_ReleaseGroups",
        joined("|", m.files, |f| f.release_group.clone().unwrap_or_default()),
    )
    .set(
        "Sonarr_EpisodeFile_SceneNames",
        joined("|", m.files, |f| f.scene_name.clone().unwrap_or_default()),
    );
    set_client(&mut v, "Sonarr", m.client, m.download_id);
    v.set("Sonarr_Release_Group", m.release_group.unwrap_or(""))
        .set("Sonarr_Release_Quality", quality_name(&m.release_quality))
        .set(
            "Sonarr_Release_QualityVersion",
            m.release_quality.version.to_string(),
        )
        .set(
            "Sonarr_Release_Indexer",
            m.release.and_then(|r| r.indexer.as_deref()).unwrap_or(""),
        )
        .set(
            "Sonarr_Release_Size",
            m.release.map(|r| r.size.to_string()).unwrap_or_default(),
        )
        .set("Sonarr_Release_Title", m.release.map_or("", |r| r.title.as_str()))
        .set("Sonarr_Release_ReleaseType", pascal(release_type.as_str()))
        .set("Sonarr_SourcePath", m.source_path)
        .set("Sonarr_SourceFolder", directory_name(m.source_path))
        .set("Sonarr_DestinationPath", &m.destination_path)
        .set("Sonarr_DestinationFolder", directory_name(&m.destination_path));
    Ok(v)
}

/// `OnRename`.
pub fn rename(
    series: &Series,
    renamed: &[EpisodeFileRenamed],
    ctx: &Context<'_>,
) -> Result<Variables, String> {
    let mut v = series_event("Rename", series, ctx)?;
    v.set(
        "Sonarr_EpisodeFile_Ids",
        joined(",", renamed, |r| r.file.id.to_string()),
    )
    .set(
        "Sonarr_EpisodeFile_RelativePaths",
        joined("|", renamed, |r| r.file.relative_path.clone()),
    )
    .set(
        "Sonarr_EpisodeFile_Paths",
        joined("|", renamed, |r| join(&series.path, &r.file.relative_path)),
    )
    .set(
        "Sonarr_EpisodeFile_PreviousRelativePaths",
        joined("|", renamed, |r| {
            relative_path(&series.path, &r.original_path).to_string()
        }),
    )
    .set(
        "Sonarr_EpisodeFile_PreviousPaths",
        joined("|", renamed, |r| r.original_path.clone()),
    );
    Ok(v)
}

/// `OnEpisodeFileDelete`.
pub fn episode_file_delete(m: &DeleteMessage<'_>, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = series_event("EpisodeFileDelete", m.series, ctx)?;
    v.set("Sonarr_EpisodeFile_DeleteReason", m.reason.as_str());
    set_file(&mut v, m.series, m.file, m.episodes);
    Ok(v)
}

/// `OnSeriesAdd`.
pub fn series_add(series: &Series, ctx: &Context<'_>) -> Result<Variables, String> {
    series_event("SeriesAdd", series, ctx)
}

/// `OnSeriesDelete`.
pub fn series_delete(series: &Series, deleted_files: bool, ctx: &Context<'_>) -> Result<Variables, String> {
    let mut v = series_event("SeriesDelete", series, ctx)?;
    v.set("Sonarr_Series_DeletedFiles", boolean(deleted_files));
    Ok(v)
}

/// `OnHealthIssue`, and `OnHealthRestored` with the check that failed.
pub fn health(check: &HealthCheck, restored: bool, ctx: &Context<'_>) -> Variables {
    let what = if restored { "Restored" } else { "Issue" };
    let prefix = format!("{}_Health_{what}", ctx.identity.app_name);
    let mut v = event(&format!("Health{what}"), ctx);
    v.set(&format!("{prefix}_Level"), pascal(check.kind.as_str()))
        .set(&format!("{prefix}_Message"), &check.message)
        .set(&format!("{prefix}_Type"), check.source)
        .set(&format!("{prefix}_Wiki"), &check.wiki_url);
    v
}

/// `OnApplicationUpdate`.
pub fn application_update(update: &ApplicationUpdateMessage, ctx: &Context<'_>) -> Variables {
    let app = &ctx.identity.app_name;
    let mut v = event("ApplicationUpdate", ctx);
    v.set(&format!("{app}_Update_Message"), &update.message)
        .set(&format!("{app}_Update_NewVersion"), &update.new_version)
        .set(&format!("{app}_Update_PreviousVersion"), &update.previous_version);
    v
}

/// `OnManualInteractionRequired`. For a download that matches no series the
/// original throws while it joins the tags the series does not have, and
/// never starts the script.
pub fn manual_interaction_required(
    m: &ManualInteractionMessage<'_>,
    ctx: &Context<'_>,
) -> Result<Variables, String> {
    let series = m.series.ok_or("Value cannot be null. (Parameter 'values')")?;
    let item = &m.tracked.item;
    let mut v = series_event("ManualInteractionRequired", series, ctx)?;
    set_client(&mut v, "Sonarr", Some(&item.client), Some(&item.download_id));
    v.set("Sonarr_Download_Size", item.total_size.to_string())
        .set("Sonarr_Download_Title", &item.title);
    Ok(v)
}

/// `Test`: the file is there, and the script ends with 0.
pub async fn test(settings: &Settings, ctx: &Context<'_>) -> TestOutcome {
    let path = settings.path.clone();
    let is_file = tokio::task::spawn_blocking(move || std::fs::metadata(path).is_ok_and(|m| !m.is_dir()))
        .await
        .unwrap_or(false);
    if !is_file {
        return TestOutcome::Failures(vec![ValidationFailure::error("Path", "File does not exist")]);
    }
    let (path, variables) = (settings.path.clone(), event("Test", ctx));
    // On a task of its own: it is waited for, and stopped when it must be,
    // also when the client that asked is gone.
    let ran = tokio::spawn(async move { script::run(&path, &variables, script::TEST_LIMIT).await })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    TestOutcome::Failures(match ran {
        Ok(0) => Vec::new(),
        Ok(code) => vec![ValidationFailure::error(
            "",
            &format!("Script exited with code: {code}"),
        )],
        Err(message) => {
            tracing::error!("{message}");
            vec![ValidationFailure::error("", &message)]
        }
    })
}
