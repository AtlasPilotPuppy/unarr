//! Lidarr's `config/*` pages saved: the UI's settings, media management,
//! naming (and its examples), the metadata source and tag writing, the
//! indexer options. Each validates as its controller in the original does
//! and answers 202 with the page as it reads afterwards.

use std::sync::LazyLock;

use axum::extract::{Query, State};
use axum::response::Response;
use axum::Json;
use fancy_regex::Regex;
use serde_json::{json, Map, Value};
use unarr_core::music::store as music;
use unarr_core::validation::ValidationFailure;

use super::config;
use crate::error::{ApiError, ApiResult};
use crate::routes::settings_writes::{
    accepted, at_least, check, host_overrides, int, object, recycle_bin_failures, rule, save_config,
    save_host_overrides, text, Kind,
};
use crate::state::AppState;

/// `PUT /config/ui/{id}`: the theme lives with the host settings.
pub async fn ui(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    let language = int(&body, "uiLanguage");
    let mut failures = Vec::new();
    // `Language.All`: Unknown (0) to Arabic (31), Any (-1), Original (-2).
    if !(-2..=31).contains(&language) {
        failures.push(ValidationFailure::bare("UILanguage", "Invalid UI Language value"));
    }
    if language < 1 {
        let mut f = rule(
            "UILanguage",
            "GreaterThanOrEqualValidator",
            "The UI Language value cannot be less than 1",
            json!(language),
        );
        f.placeholders = vec![
            ("comparisonProperty".into(), json!("")),
            ("comparisonValue".into(), json!(1)),
        ];
        failures.push(f);
    }
    check(failures)?;
    use Kind::*;
    save_config(
        &state,
        &body,
        &[
            ("firstDayOfWeek", Int),
            ("calendarWeekColumnHeader", Str),
            ("shortDateFormat", Str),
            ("longDateFormat", Str),
            ("timeFormat", Str),
            ("showRelativeDates", Bool),
            ("enableColorImpairedMode", Bool),
            ("expandAlbumByDefault", Bool),
            ("expandSingleByDefault", Bool),
            ("expandEPByDefault", Bool),
            ("expandBroadcastByDefault", Bool),
            ("expandOtherByDefault", Bool),
        ],
    )
    .await?;
    if let Some(theme) = body.get("theme").and_then(Value::as_str) {
        let mut overrides = host_overrides(&state).await?;
        overrides.insert("theme".into(), json!(theme));
        save_host_overrides(&state, overrides).await?;
    }
    if let Some(v) = body.get("uiLanguage").and_then(Value::as_i64) {
        state
            .db()
            .call(move |conn| unarr_core::store::config::set_config(conn, "uilanguage", &v.to_string()))
            .await?;
    }
    let Json(out) = config::ui(State(state)).await?;
    Ok(accepted(out))
}

/// `IsValidFolderPermissionMask`: an octal of access permissions only,
/// with everything for the owner at least.
fn valid_folder_mask(mask: &str) -> bool {
    !mask.is_empty()
        && mask.chars().all(|c| ('0'..='7').contains(&c))
        && u32::from_str_radix(mask, 8).is_ok_and(|bits| bits & !0o777 == 0 && bits & 0o700 == 0o700)
}

/// `PUT /config/mediamanagement/{id}`.
pub async fn media_management(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    let mut failures = Vec::new();
    // The original's path validator throws on a relative recycling bin
    // before it can report it.
    let bin = text(&body, "recycleBin");
    if !bin.trim().is_empty() && !bin.starts_with('/') {
        return Err(ApiError::ServerException {
            message: format!(
                "value [{bin}]  is not a valid *nix path. paths must start with / (Parameter 'path')"
            ),
            exception: "System.ArgumentException".into(),
        });
    }
    if !bin.trim().is_empty() {
        let own_id = body.get("id").and_then(Value::as_i64).unwrap_or(0);
        let (roots, paths) = state
            .db()
            .call(move |conn| {
                Ok((
                    unarr_core::store::catalog::list_root_folders(conn)?,
                    music::all_artist_paths(conn)?,
                ))
            })
            .await?;
        let roots: Vec<String> = roots.into_iter().map(|r| r.path).collect();
        let startup = state.runtime().startup_path.to_string_lossy().into_owned();
        let mut bin_failures = recycle_bin_failures(
            unarr_core::Personality::Lidarr,
            &bin,
            &roots,
            &paths,
            own_id,
            &startup,
        );
        // The same rule in Lidarr's words.
        for failure in &mut bin_failures {
            if failure.error_code.as_deref() == Some("SeriesPathValidator") {
                failure.error_code = Some("ArtistPathValidator".into());
                failure.error_message = format!("Path '{bin}' is already configured for an existing artist");
            }
        }
        failures.extend(bin_failures);
    }
    failures.extend(at_least(
        "RecycleBinCleanupDays",
        int(&body, "recycleBinCleanupDays"),
        0,
    ));
    let chmod = text(&body, "chmodFolder");
    if !chmod.is_empty() && !valid_folder_mask(&chmod) {
        failures.push(rule(
            "ChmodFolder",
            "FolderChmodValidator",
            "Must contain a valid Unix permissions octal",
            json!(chmod),
        ));
    }
    if body["useScriptImport"].as_bool().unwrap_or(false) {
        let script = text(&body, "scriptImportPath");
        if !script.starts_with('/') {
            let mut f = rule(
                "ScriptImportPath",
                "PathValidator",
                &format!("Invalid Path: '{script}'"),
                json!(script),
            );
            f.placeholders = vec![("path".into(), json!(script))];
            failures.push(f);
        }
    }
    failures.extend(at_least(
        "MinimumFreeSpaceWhenImporting",
        int(&body, "minimumFreeSpaceWhenImporting"),
        100,
    ));
    check(failures)?;
    use Kind::*;
    save_config(
        &state,
        &body,
        &[
            ("autoUnmonitorPreviouslyDownloadedTracks", Bool),
            ("recycleBin", Str),
            ("recycleBinCleanupDays", Int),
            ("downloadPropersAndRepacks", Enum),
            ("createEmptyArtistFolders", Bool),
            ("deleteEmptyFolders", Bool),
            ("fileDate", Enum),
            ("watchLibraryForChanges", Bool),
            ("rescanAfterRefresh", Enum),
            ("allowFingerprinting", Enum),
            ("setPermissionsLinux", Bool),
            ("chmodFolder", Str),
            ("chownGroup", Str),
            ("skipFreeSpaceCheckWhenImporting", Bool),
            ("minimumFreeSpaceWhenImporting", Int),
            ("copyUsingHardlinks", Bool),
            ("enableMediaInfo", Bool),
            ("useScriptImport", Bool),
            ("scriptImportPath", Str),
            ("importExtraFiles", Bool),
            ("extraFileExtensions", Str),
        ],
    )
    .await?;
    let Json(out) = config::media_management(State(state)).await?;
    Ok(accepted(out))
}

/// `FileNameBuilder.TrackTitleRegex`.
static TRACK_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?<token>\{(?:Track)(?<separator>[- ._])(Clean)?Title(?::(?<customFormat>[0-9-]+))?\})")
        .unwrap()
});
/// `FileNameBuilder.TrackRegex`.
static TRACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?<track>\{track(?::0+)?\})").unwrap());
/// `FileNameValidation.OriginalTokenRegex`.
static ORIGINAL_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\{original[- ._](?:title|filename)\})").unwrap());
/// `FileNameBuilder.ArtistNameRegex`, as the validator's placeholder writes it.
const ARTIST_NAME: &str =
    r"(?<token>\{(?:Artist)(?<separator>[- ._])(Clean)?Name(The)?(?::(?<customFormat>[0-9-]+))?\})";
static ARTIST_NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){ARTIST_NAME}")).unwrap());

fn matches(pattern: &Regex, text: &str) -> bool {
    pattern.is_match(text).unwrap_or(false)
}

/// `Path.GetInvalidPathChars` on Linux: the null character alone.
fn illegal_characters(property: &str, value: &str) -> Option<ValidationFailure> {
    value.contains('\0').then(|| {
        let mut f = rule(
            property,
            "IllegalCharactersValidator",
            "Contains illegal characters: \0",
            json!(value),
        );
        f.placeholders = vec![("InvalidCharacters".into(), json!("\0"))];
        f
    })
}

/// `ValidTrackFormat` (both track formats) and `ValidArtistFolderFormat`,
/// every rule that fails.
fn naming_failures(body: &Value) -> Vec<ValidationFailure> {
    let mut failures = Vec::new();
    for (key, property) in [
        ("standardTrackFormat", "StandardTrackFormat"),
        ("multiDiscTrackFormat", "MultiDiscTrackFormat"),
    ] {
        let format = text(body, key);
        if format.trim().is_empty() {
            failures.push(ValidationFailure::not_empty(property, json!(format)));
        }
        failures.extend(illegal_characters(property, &format));
        let valid =
            (matches(&TRACK_TITLE, &format) && matches(&TRACK, &format)) || matches(&ORIGINAL_TOKEN, &format);
        if !valid {
            failures.push(rule(
                property,
                "ValidStandardTrackFormatValidator",
                "Must contain Track Title and Track numbers OR Original Title",
                json!(format),
            ));
        }
    }
    let folder = text(body, "artistFolderFormat");
    if folder.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("ArtistFolderFormat", json!(folder)));
    }
    failures.extend(illegal_characters("ArtistFolderFormat", &folder));
    if !matches(&ARTIST_NAME_RE, &folder) {
        let mut f = rule(
            "ArtistFolderFormat",
            "RegularExpressionValidator",
            "Must contain Artist name",
            json!(folder),
        );
        f.placeholders = vec![("regularExpression".into(), json!(ARTIST_NAME))];
        failures.push(f);
    }
    failures
}

/// The naming resource read into the settings, what it leaves out kept
/// from `base` (`NamingConfigResource.ToModel`).
fn naming_from(body: &Map<String, Value>, base: &music::NamingConfig) -> music::NamingConfig {
    let mut n = base.clone();
    let flag = |key: &str| match body.get(key) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => s.parse::<bool>().ok(),
        _ => None,
    };
    if let Some(v) = flag("renameTracks") {
        n.rename_tracks = v;
    }
    if let Some(v) = flag("replaceIllegalCharacters") {
        n.replace_illegal_characters = v;
    }
    match body.get("colonReplacementFormat") {
        Some(Value::Number(v)) => n.colon_replacement_format = v.as_i64().unwrap_or(4),
        Some(Value::String(s)) => {
            if let Ok(v) = s.parse() {
                n.colon_replacement_format = v;
            }
        }
        _ => {}
    }
    let format = |key: &str| match body.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) => Some(String::new()),
        _ => None,
    };
    if let Some(v) = format("standardTrackFormat") {
        n.standard_track_format = v;
    }
    if let Some(v) = format("multiDiscTrackFormat") {
        n.multi_disc_track_format = v;
    }
    if let Some(v) = format("artistFolderFormat") {
        n.artist_folder_format = v;
    }
    n
}

/// `PUT /config/naming/{id}`.
pub async fn naming(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let map = object(&body)?.clone();
    check(naming_failures(&body))?;
    state
        .db()
        .call(move |conn| {
            let n = naming_from(&map, &music::naming(conn)?);
            music::set_naming(conn, &n)
        })
        .await?;
    state.check_health_after(unarr_core::health::CheckSet::NamingSaved);
    let Json(out) = config::naming(State(state)).await?;
    Ok(accepted(out))
}

/// `GET /config/naming/examples`: the samples of the settings in the
/// query, or of those saved when the query has no id.
pub async fn naming_examples(
    State(state): State<AppState>,
    Query(query): Query<Vec<(String, String)>>,
) -> ApiResult<Json<Value>> {
    let mut given = Map::new();
    for (k, v) in query {
        given.insert(k, Value::String(v));
    }
    let id = given
        .get("id")
        .and_then(Value::as_str)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let today = state.now().date_naive();
    let examples = state
        .db()
        .call(move |conn| {
            let saved = music::naming(conn)?;
            // The query binds into a blank resource: what it leaves out is
            // empty, not the saved value.
            let naming = if id == 0 {
                saved
            } else {
                let blank = music::NamingConfig {
                    rename_tracks: false,
                    replace_illegal_characters: false,
                    colon_replacement_format: 0,
                    standard_track_format: String::new(),
                    multi_disc_track_format: String::new(),
                    artist_folder_format: String::new(),
                };
                naming_from(&given, &blank)
            };
            unarr_core::music::naming::naming_examples(&naming, today)
        })
        .await?;
    let mut out = Map::new();
    if let Some(v) = examples.single_track {
        out.insert("singleTrackExample".into(), json!(v));
    }
    if let Some(v) = examples.multi_disc_track {
        out.insert("multiDiscTrackExample".into(), json!(v));
    }
    if let Some(v) = examples.artist_folder {
        out.insert("artistFolderExample".into(), json!(v));
    }
    Ok(Json(Value::Object(out)))
}

/// `PUT /config/metadataprovider/{id}`.
pub async fn metadata_provider(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    let source = text(&body, "metadataSource");
    if !source.trim().is_empty() {
        if let Some(mut f) = unarr_core::notifications::valid_url("MetadataSource", &source) {
            f.error_code = Some("UrlValidator".into());
            f.placeholders = vec![("url".into(), json!(source))];
            check(vec![f])?;
        }
    }
    use Kind::*;
    save_config(
        &state,
        &body,
        &[
            ("metadataSource", Str),
            ("writeAudioTags", Enum),
            ("scrubAudioTags", Bool),
            ("embedCoverArt", Bool),
        ],
    )
    .await?;
    let Json(out) = config::metadata_provider(State(state)).await?;
    Ok(accepted(out))
}

/// `PUT /config/indexer/{id}`.
pub async fn indexer(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    let mut failures = Vec::new();
    failures.extend(at_least("MinimumAge", int(&body, "minimumAge"), 0));
    failures.extend(at_least("MaximumSize", int(&body, "maximumSize"), 0));
    failures.extend(at_least("Retention", int(&body, "retention"), 0));
    let rss = int(&body, "rssSyncInterval");
    if rss != 0 && !(10..=120).contains(&rss) {
        failures.push(rule(
            "RssSyncInterval",
            "RssSyncIntervalValidator",
            "Must be between 10 and 120 or 0 to disable",
            json!(rss),
        ));
    }
    check(failures)?;
    use Kind::*;
    save_config(
        &state,
        &body,
        &[
            ("minimumAge", Int),
            ("maximumSize", Int),
            ("retention", Int),
            ("rssSyncInterval", Int),
        ],
    )
    .await?;
    let Json(out) = config::indexer(State(state)).await?;
    Ok(accepted(out))
}
