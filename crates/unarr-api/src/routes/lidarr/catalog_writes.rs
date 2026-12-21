//! Lidarr's own catalogues written: root folders (named, with the
//! defaults of the artists added there), metadata profiles and the import
//! lists' exclusions, with the validation of their controllers. The
//! catalogues shaped as Sonarr's (tags, profiles, formats) are the shared
//! handlers of `settings_writes`.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use unarr_core::music::store as music;
use unarr_core::store;
use unarr_core::validation::ValidationFailure;

use super::catalog;
use crate::error::{ApiError, ApiResult};
use crate::routes::settings_writes::{accepted, check, int, ints, object, rule, text};
use crate::state::AppState;

fn created(state: &AppState, path: &str, id: i64, body: Value) -> Response {
    let location = format!("{}/api/v1/{path}/{id}", state.settings().url_base);
    (
        StatusCode::CREATED,
        [(axum::http::header::LOCATION, location)],
        Json(body),
    )
        .into_response()
}

// --- root folders

/// `MonitorTypes` by its name.
fn monitor_type_id(name: &str) -> i64 {
    match name.to_ascii_lowercase().as_str() {
        "future" => 1,
        "missing" => 2,
        "existing" => 3,
        "latest" => 4,
        "first" => 5,
        "none" => 6,
        "unknown" => 7,
        _ => 0,
    }
}

/// `NewItemMonitorTypes` by its name.
fn new_item_monitor_id(name: &str) -> i64 {
    match name.to_ascii_lowercase().as_str() {
        "none" => 1,
        "new" => 2,
        _ => 0,
    }
}

/// `CleanFilePath`'s refusals, which the root folder rule meets first
/// (`RootFolderValidator` compares the path with every root folder's).
fn unusable_path(path: &str) -> Option<ApiError> {
    if path.trim().is_empty() {
        return Some(ApiError::ServerException {
            message:
                "The string can't be left empty, null or consist of only whitespaces. (Parameter 'path')"
                    .into(),
            exception: "System.ArgumentException".into(),
        });
    }
    (!path.starts_with('/')).then(|| ApiError::ServerException {
        message: format!(
            "value [{path}]  is not a valid *nix path. paths must start with / (Parameter 'path')"
        ),
        exception: "System.ArgumentException".into(),
    })
}

/// `RootFolderController`'s rules, every failure: the path's (the first
/// that fails), the name, the two profiles, then on a creation the path
/// as a root folder already.
async fn root_folder_failures(
    state: &AppState,
    body: &Value,
    creating: bool,
) -> ApiResult<Vec<ValidationFailure>> {
    let path = text(body, "path");
    if let Some(e) = unusable_path(&path) {
        return Err(e);
    }
    let with = |code: &str, message: String| {
        let mut f = rule("Path", code, &message, json!(path));
        f.placeholders = vec![("path".into(), json!(path))];
        f
    };
    let (roots, bin, metadata_profiles, quality_profiles) = state
        .db()
        .call(|conn| {
            Ok((
                store::catalog::list_root_folders(conn)?,
                store::config::config(conn, "recyclebin")?.unwrap_or_default(),
                music::list_metadata_profiles(conn)?
                    .into_iter()
                    .map(|p| p.id)
                    .collect::<Vec<_>>(),
                store::catalog::list_quality_profiles(conn)?
                    .into_iter()
                    .map(|p| p.id)
                    .collect::<Vec<_>>(),
            ))
        })
        .await?;
    let mut failures = Vec::new();
    let startup = state.runtime().startup_path.to_string_lossy().into_owned();
    let folder = std::path::Path::new(&path);
    if let Some(relationship) = unarr_core::mediafiles::relationship_to(&startup, &path) {
        let mut f = with(
            "StartupFolderValidator",
            format!("Path '{path}' cannot be {relationship} the start up folder"),
        );
        f.placeholders.push(("relationship".into(), json!(relationship)));
        failures.push(f);
    } else if let Some(relationship) = (!bin.trim().is_empty())
        .then(|| unarr_core::mediafiles::relationship_to(&bin, &path))
        .flatten()
    {
        let mut f = with(
            "RecycleBinValidator",
            format!("Path '{path}' is {relationship} configured recycle bin folder"),
        );
        f.placeholders.push(("relationship".into(), json!(relationship)));
        failures.push(f);
    } else if !folder.is_dir() {
        failures.push(with(
            "PathExistsValidator",
            format!("Path '{path}' does not exist"),
        ));
    } else if let Some((relationship, system)) =
        unarr_core::mediafiles::system_folder_of(unarr_core::Personality::Lidarr, &path)
    {
        let mut f = with(
            "SystemFolderValidator",
            format!("Path '{path}' is {relationship} system folder {system}"),
        );
        f.placeholders.push(("systemFolder".into(), json!(system)));
        f.placeholders.push(("relationship".into(), json!(relationship)));
        failures.push(f);
    } else if !writable(folder) {
        let user = crate::routes::settings_writes::current_user();
        let mut f = with(
            "FolderWritableValidator",
            format!("Folder '{path}' is not writable by user '{user}'"),
        );
        f.placeholders.push(("user".into(), json!(user)));
        failures.push(f);
    }
    let name = text(body, "name");
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("Name", json!(name)));
    }
    for (property, id, known, code, message) in [
        (
            "DefaultMetadataProfileId",
            int(body, "defaultMetadataProfileId"),
            &metadata_profiles,
            "MetadataProfileExistsValidator",
            "Metadata profile does not exist",
        ),
        (
            "DefaultQualityProfileId",
            int(body, "defaultQualityProfileId"),
            &quality_profiles,
            "QualityProfileExistsValidator",
            "Quality Profile does not exist",
        ),
    ] {
        if id <= 0 {
            failures.push(ValidationFailure::greater_than(property, json!(id), 0));
        } else if !known.contains(&id) {
            failures.push(rule(property, code, message, json!(id)));
        }
    }
    if creating
        && roots
            .iter()
            .any(|r| unarr_core::mediafiles::path_equals(&r.path, &path))
    {
        failures.push(with(
            "RootFolderValidator",
            format!("Path '{path}' is already configured as a root folder"),
        ));
    }
    Ok(failures)
}

fn writable(folder: &std::path::Path) -> bool {
    let probe = folder.join("lidarr_write_test.txt");
    let written = std::fs::write(&probe, "").is_ok();
    let _ = std::fs::remove_file(&probe);
    written
}

fn root_folder_values(body: &Value) -> (String, i64, i64, i64, i64, String) {
    (
        text(body, "name"),
        int(body, "defaultMetadataProfileId"),
        int(body, "defaultQualityProfileId"),
        monitor_type_id(&text(body, "defaultMonitorOption")),
        new_item_monitor_id(&text(body, "defaultNewItemMonitorOption")),
        json!(ints(body, "defaultTags")).to_string(),
    )
}

/// `POST /rootfolder`: the folder, then a scan of it (`RescanFolders`
/// with no filter, artists added as found).
pub async fn root_folder_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(root_folder_failures(&state, &body, true).await?)?;
    let path = text(&body, "path");
    let (name, metadata, quality, monitor, new_items, tags) = root_folder_values(&body);
    let stored = path.clone();
    let id = state
        .db()
        .call(move |conn| {
            let id = store::sequence::next_id(conn, "root_folders")?;
            conn.execute(
                "INSERT INTO root_folders (id, path, name, default_metadata_profile_id, default_quality_profile_id,
                     default_monitor_option, default_new_item_monitor_option, default_tags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![id, stored, name, metadata, quality, monitor, new_items, tags],
            )?;
            Ok(id)
        })
        .await?;
    if let Ok(runtime) = state.commands() {
        use unarr_core::commands::{CommandBody, CommandPriority, CommandTrigger};
        // `ModelEvent<RootFolder>`, `Created`.
        if let Some(watching) = runtime.root_folder_watching() {
            watching.root_folder_created(&path);
        }
        let body = CommandBody::RescanFolders {
            folders: Some(vec![path]),
            filter: "none".into(),
            add_new_artists: true,
            artist_ids: None,
        };
        runtime
            .queue()
            .push(
                body,
                CommandPriority::Normal,
                CommandTrigger::Unspecified,
                state.now(),
            )
            .await?;
    }
    state.check_health_after(unarr_core::health::CheckSet::RootFolders);
    let Json(out) = catalog::root_folder(State(state.clone()), Path(id)).await?;
    state
        .hub()
        .broadcast("rootfolder", json!({"action": "created", "resource": out}));
    Ok(created(&state, "rootfolder", id, out))
}

/// `PUT /rootfolder/{id}`: everything but the path.
pub async fn root_folder_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(root_folder_failures(&state, &body, false).await?)?;
    let path = text(&body, "path");
    let stored = state
        .db()
        .call(move |conn| {
            Ok(store::catalog::list_root_folders(conn)?
                .into_iter()
                .find(|r| r.id == id))
        })
        .await?;
    let Some(stored) = stored else {
        return Err(ApiError::ModelNotFound(format!(
            "RootFolder with ID {id} does not exist"
        )));
    };
    if stored.path != path {
        return Err(ApiError::BadRequest("Cannot edit root folder path".into()));
    }
    let (name, metadata, quality, monitor, new_items, tags) = root_folder_values(&body);
    state
        .db()
        .call(move |conn| {
            conn.execute(
                "UPDATE root_folders SET name = ?2, default_metadata_profile_id = ?3, default_quality_profile_id = ?4,
                     default_monitor_option = ?5, default_new_item_monitor_option = ?6, default_tags = ?7
                 WHERE id = ?1",
                rusqlite::params![id, name, metadata, quality, monitor, new_items, tags],
            )?;
            Ok(())
        })
        .await?;
    let Json(out) = catalog::root_folder(State(state.clone()), Path(id)).await?;
    state
        .hub()
        .broadcast("rootfolder", json!({"action": "updated", "resource": out}));
    Ok(accepted(out))
}

/// `DELETE /rootfolder/{id}`.
pub async fn root_folder_delete(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Response> {
    let deleted = state
        .db()
        .call(move |conn| {
            let Some(path) = store::catalog::list_root_folders(conn)?
                .into_iter()
                .find(|r| r.id == id)
                .map(|r| r.path)
            else {
                return Ok(None);
            };
            Ok(store::catalog::delete_row(conn, "root_folders", id)?.then_some(path))
        })
        .await?;
    let Some(path) = deleted else {
        return Err(ApiError::ModelNotFound(format!(
            "RootFolder with ID {id} does not exist"
        )));
    };
    // `ModelEvent<RootFolder>`, `Deleted`.
    if let Some(watching) = state.commands().ok().and_then(|r| r.root_folder_watching()) {
        watching.root_folder_deleted(&path);
    }
    state
        .hub()
        .broadcast("rootfolder", json!({"action": "deleted", "resource": {"id": id}}));
    Ok(StatusCode::OK.into_response())
}

// --- metadata profiles

/// The resource's items stored as the original stores them: the type's
/// number under `key`, and whether it is allowed.
fn stored_items(body: &Value, list: &str, item: &str, key: &str) -> Value {
    Value::Array(
        body[list]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                json!({
                    key: i[item]["id"].as_i64().unwrap_or(0),
                    "allowed": i["allowed"].as_bool().unwrap_or(false),
                })
            })
            .collect(),
    )
}

fn metadata_profile_failures(body: &Value) -> Vec<ValidationFailure> {
    let mut failures = Vec::new();
    let name = text(body, "name");
    if name == "None" {
        let mut f = rule(
            "Name",
            "NotEqualValidator",
            "'None' is a reserved profile name",
            json!(name),
        );
        f.placeholders = vec![
            ("comparisonProperty".into(), json!("")),
            ("comparisonValue".into(), json!("None")),
        ];
        failures.push(f);
    }
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("Name", json!(name)));
    }
    for (list, property, code, message) in [
        (
            "primaryAlbumTypes",
            "PrimaryAlbumTypes",
            "PrimaryTypeValidator`1",
            "Must have at least one allowed primary type",
        ),
        (
            "secondaryAlbumTypes",
            "SecondaryAlbumTypes",
            "SecondaryTypeValidator`1",
            "Must have at least one allowed secondary type",
        ),
        (
            "releaseStatuses",
            "ReleaseStatuses",
            "ReleaseStatusValidator`1",
            "Must have at least one allowed release status",
        ),
    ] {
        let items = body[list].clone();
        let empty = items.as_array().is_none_or(Vec::is_empty);
        if empty {
            failures.push(ValidationFailure::not_empty(property, items.clone()));
        }
        let allowed = items
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["allowed"].as_bool() == Some(true)));
        if !allowed {
            failures.push(rule(property, code, message, items));
        }
    }
    failures
}

fn metadata_profile_from(body: &Value, id: i64) -> music::MetadataProfile {
    music::MetadataProfile {
        id,
        name: text(body, "name"),
        primary_album_types: stored_items(body, "primaryAlbumTypes", "albumType", "primaryAlbumType"),
        secondary_album_types: stored_items(body, "secondaryAlbumTypes", "albumType", "secondaryAlbumType"),
        release_statuses: stored_items(body, "releaseStatuses", "releaseStatus", "releaseStatus"),
    }
}

pub async fn metadata_profile_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(metadata_profile_failures(&body))?;
    let profile = metadata_profile_from(&body, 0);
    let id = state
        .db()
        .call(move |conn| {
            let id = store::sequence::next_id(conn, "metadata_profiles")?;
            music::save_metadata_profile(conn, &music::MetadataProfile { id, ..profile })?;
            Ok(id)
        })
        .await
        .map_err(conflict)?;
    let Json(out) = catalog::metadata_profile_one(State(state.clone()), Path(id)).await?;
    Ok(created(&state, "metadataprofile", id, out))
}

/// A unique constraint the database refuses: the original's 409.
fn conflict(e: anyhow::Error) -> ApiError {
    let text = format!("{e:#}");
    if text.contains("UNIQUE constraint failed") {
        let column = text
            .split("UNIQUE constraint failed: ")
            .nth(1)
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        let column = match column.as_str() {
            "metadata_profiles.name" => "MetadataProfiles.Name".to_string(),
            "import_list_exclusions.foreign_id" => "ImportListExclusions.ForeignId".to_string(),
            other => other.to_string(),
        };
        return crate::error::database_conflict(&format!(
            "constraint failed\nUNIQUE constraint failed: {column}"
        ));
    }
    ApiError::Internal(e)
}

pub async fn metadata_profile_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(metadata_profile_failures(&body))?;
    let profile = metadata_profile_from(&body, id);
    let exists = state
        .db()
        .call(move |conn| {
            if music::get_metadata_profile(conn, id)?.is_none() {
                return Ok(false);
            }
            music::save_metadata_profile(conn, &profile)?;
            Ok(true)
        })
        .await
        .map_err(conflict)?;
    if !exists {
        return Err(ApiError::ModelNotFound(format!(
            "MetadataProfile with ID {id} does not exist"
        )));
    }
    let Json(out) = catalog::metadata_profile_one(State(state.clone()), Path(id)).await?;
    Ok(accepted(out))
}

/// `MetadataProfileService.Delete`: not the "None" profile, nor one an
/// artist, an import list or a root folder uses.
pub async fn metadata_profile_delete(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Response> {
    let outcome = state
        .db()
        .call(move |conn| {
            let Some(profile) = music::get_metadata_profile(conn, id)? else {
                return Ok(Err(None));
            };
            let used: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM artists WHERE metadata_profile_id = ?1)
                     OR EXISTS (SELECT 1 FROM root_folders WHERE default_metadata_profile_id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            let listed = store::providers::list_providers(conn, unarr_core::model::ProviderKind::ImportList)?
                .iter()
                .any(|l| l.attributes["metadataProfileId"].as_i64() == Some(id));
            if profile.name == "None" || used || listed {
                return Ok(Err(Some(profile.name)));
            }
            music::delete_metadata_profile(conn, id)?;
            Ok(Ok(()))
        })
        .await?;
    match outcome {
        Ok(()) => Ok(StatusCode::OK.into_response()),
        Err(None) => Err(ApiError::ModelNotFound(format!(
            "MetadataProfile with ID {id} does not exist"
        ))),
        Err(Some(name)) => Err(ApiError::ClientException {
            message: format!("Metadata profile [{name}] is in use."),
            exception: "NzbDrone.Core.Profiles.Metadata.MetadataProfileInUseException".into(),
        }),
    }
}

// --- import list exclusions

async fn exclusion_failures(
    state: &AppState,
    body: &Value,
    own_id: i64,
) -> ApiResult<Vec<ValidationFailure>> {
    let mut failures = Vec::new();
    let foreign = text(body, "foreignId");
    if foreign.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("ForeignId", json!(foreign)));
    } else {
        let wanted = foreign.clone();
        let taken = state
            .db()
            .call(move |conn| {
                Ok(music::list_import_list_exclusions(conn)?
                    .iter()
                    .any(|e| e.foreign_id == wanted && e.id != own_id))
            })
            .await?;
        if taken {
            failures.push(rule(
                "ForeignId",
                "ImportListExclusionExistsValidator",
                "This exclusion has already been added.",
                json!(foreign),
            ));
        }
    }
    let name = text(body, "artistName");
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("ArtistName", json!(name)));
    }
    Ok(failures)
}

pub async fn exclusion_create(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    check(exclusion_failures(&state, &body, 0).await?)?;
    let (foreign_id, name) = (text(&body, "foreignId"), text(&body, "artistName"));
    let id = state
        .db()
        .call(move |conn| {
            let id = store::sequence::next_id(conn, "import_list_exclusions")?;
            music::save_import_list_exclusion(conn, &music::ImportListExclusion { id, foreign_id, name })?;
            Ok(id)
        })
        .await
        .map_err(conflict)?;
    let Json(out) = catalog::exclusion_one(State(state.clone()), Path(id)).await?;
    Ok(created(&state, "importlistexclusion", id, out))
}

pub async fn exclusion_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(exclusion_failures(&state, &body, id).await?)?;
    let row = music::ImportListExclusion {
        id,
        foreign_id: text(&body, "foreignId"),
        name: text(&body, "artistName"),
    };
    state
        .db()
        .call(move |conn| music::save_import_list_exclusion(conn, &row))
        .await
        .map_err(conflict)?;
    let Json(out) = catalog::exclusion_one(State(state.clone()), Path(id)).await?;
    Ok(accepted(out))
}

/// `DELETE /importlistexclusion/{id}`: a missing one is no error.
pub async fn exclusion_delete(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Response> {
    state
        .db()
        .call(move |conn| music::delete_import_list_exclusion(conn, id))
        .await?;
    Ok(StatusCode::OK.into_response())
}

// --- delay profiles

/// `DelayProfileController`'s rules.
async fn delay_profile_failures(
    state: &AppState,
    body: &Value,
    id: i64,
) -> ApiResult<Vec<ValidationFailure>> {
    let mut failures = Vec::new();
    let tags = ints(body, "tags");
    if id != 1 && tags.is_empty() {
        failures.push(ValidationFailure::not_empty("Tags", json!(tags)));
    }
    if id == 1 && !tags.is_empty() {
        failures.push(rule(
            "Tags",
            "EmptyCollectionValidator",
            "'Tags' must be empty.",
            json!(tags),
        ));
    }
    let wanted = tags.clone();
    let taken = state
        .db()
        .call(move |conn| {
            let mut stmt = conn.prepare("SELECT id, tags FROM delay_profiles")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let mut taken = false;
            for row in rows {
                let (other, stored) = row?;
                let stored: Vec<i64> = serde_json::from_str(&stored).unwrap_or_default();
                taken |= other != id && stored.iter().any(|t| wanted.contains(t));
            }
            Ok(taken)
        })
        .await?;
    if taken {
        failures.push(rule(
            "Tags",
            "DelayProfileTagInUseValidator",
            "One or more tags is used in another profile",
            json!(tags),
        ));
    }
    let items = body.get("items").cloned().unwrap_or(Value::Null);
    match items.as_array() {
        None => failures.push(ValidationFailure::not_null("Items")),
        Some(list) if list.iter().any(|i| i["delay"].as_i64().unwrap_or(0) < 0) => {
            failures.push(rule(
                "Items",
                "PredicateValidator",
                "Protocols cannot have a negative delay",
                items.clone(),
            ));
        }
        Some(list) if !list.iter().any(|i| i["allowed"].as_bool() == Some(true)) => {
            failures.push(rule(
                "Items",
                "PredicateValidator",
                "At least one protocol must be enabled",
                items.clone(),
            ));
        }
        Some(_) => {}
    }
    Ok(failures)
}

/// The protocols as the original stores them.
fn delay_items(body: &Value) -> String {
    let items: Vec<Value> = body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            json!({
                "name": i["name"],
                "protocol": i["protocol"],
                "allowed": i["allowed"].as_bool().unwrap_or(false),
                "delay": i["delay"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    Value::Array(items).to_string()
}

fn write_delay_profile(conn: &rusqlite::Connection, id: i64, order: i64, body: &Value) -> anyhow::Result<()> {
    let flag = |k: &str| body.get(k).and_then(Value::as_bool).unwrap_or(false);
    conn.execute(
        "INSERT OR REPLACE INTO delay_profiles (id, name, items, sort_order, tags, bypass_if_highest_quality,
             bypass_if_above_custom_format_score, minimum_custom_format_score)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            id,
            body.get("name").and_then(Value::as_str),
            delay_items(body),
            order,
            json!(ints(body, "tags")).to_string(),
            flag("bypassIfHighestQuality"),
            flag("bypassIfAboveCustomFormatScore"),
            int(body, "minimumCustomFormatScore"),
        ],
    )?;
    Ok(())
}

/// `DelayProfileService.Add`: the new profile's order is the count.
pub async fn delay_profile_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(delay_profile_failures(&state, &body, 0).await?)?;
    let b = body.clone();
    let id = state
        .db()
        .call(move |conn| {
            let order: i64 = conn.query_row("SELECT count(*) FROM delay_profiles", [], |r| r.get(0))?;
            let id = store::sequence::next_id(conn, "delay_profiles")?;
            write_delay_profile(conn, id, order, &b)?;
            Ok(id)
        })
        .await?;
    let Json(out) = catalog::delay_profile(State(state.clone()), Path(id)).await?;
    Ok(created(&state, "delayprofile", id, out))
}

/// `PUT /delayprofile/{id}`: the order the resource carries.
pub async fn delay_profile_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    object(&body)?;
    check(delay_profile_failures(&state, &body, id).await?)?;
    let b = body.clone();
    let found = state
        .db()
        .call(move |conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM delay_profiles WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(false);
            }
            // The order the resource carries, 0 when it carries none.
            let order = int(&b, "order");
            write_delay_profile(conn, id, order, &b)?;
            Ok(true)
        })
        .await?;
    if !found {
        return Err(ApiError::ModelNotFound(format!(
            "DelayProfile with ID {id} does not exist"
        )));
    }
    let Json(out) = catalog::delay_profile(State(state.clone()), Path(id)).await?;
    Ok(accepted(out))
}

fn orders(conn: &rusqlite::Connection) -> anyhow::Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare("SELECT id, sort_order FROM delay_profiles ORDER BY sort_order, id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn set_orders(conn: &rusqlite::Connection, all: &[(i64, i64)]) -> anyhow::Result<()> {
    for (id, order) in all {
        conn.execute(
            "UPDATE delay_profiles SET sort_order = ?2 WHERE id = ?1",
            [id, order],
        )?;
    }
    Ok(())
}

/// `DELETE /delayprofile/{id}`: the global one cannot go; the others are
/// numbered again.
pub async fn delay_profile_delete(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Response> {
    if id == 1 {
        return Err(ApiError::MethodNotAllowed(
            "Cannot delete global delay profile".into(),
        ));
    }
    state
        .db()
        .call(move |conn| {
            store::catalog::delete_row(conn, "delay_profiles", id)?;
            let mut all = orders(conn)?;
            for (i, (pid, order)) in all.iter_mut().enumerate() {
                if *pid != 1 {
                    *order = i as i64 + 1;
                }
            }
            set_orders(conn, &all)
        })
        .await?;
    Ok(StatusCode::OK.into_response())
}

/// `PUT /delayprofile/reorder/{id}?after=`: `DelayProfileService.Reorder`.
pub async fn delay_profile_reorder(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    uri: axum::http::Uri,
) -> ApiResult<Json<Vec<Value>>> {
    let after = crate::query::Params::from_uri(&uri).i64("after");
    state
        .db()
        .call(move |conn| {
            let mut all = orders(conn)?;
            let Some(&(_, moving)) = all.iter().find(|(p, _)| *p == id) else {
                return Ok(());
            };
            let after_profile = after.and_then(|a| all.iter().find(|(p, _)| *p == a).copied());
            let after_order = match after_profile {
                None => 0,
                Some((_, a)) if moving < a => a - 1,
                Some((_, a)) => a,
            };
            let mut after_count = after_order + 2;
            for (pid, order) in all.iter_mut() {
                if *pid == 1 {
                    continue;
                }
                if *pid == id {
                    *order = after_order + 1;
                } else if Some(*pid) == after_profile.map(|a| a.0) {
                    *order = after_order;
                } else if *order > after_order {
                    *order = after_count;
                    after_count += 1;
                } else if *order > moving {
                    *order -= 1;
                }
            }
            set_orders(conn, &all)
        })
        .await?;
    catalog::delay_profiles(State(state)).await
}
