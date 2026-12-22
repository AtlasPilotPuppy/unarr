//! What Prowlarr answers about itself, its settings pages, its tags and
//! its app profiles, where it differs from the shared handlers.

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use unarr_core::model::ProviderKind;
use unarr_core::store;

use crate::error::{ApiError, ApiResult};
use crate::routes::config::Values;
use crate::state::AppState;

/// `SystemResource`, with the key Prowlarr has and Sonarr does not.
pub async fn status(state: State<AppState>) -> ApiResult<Json<Value>> {
    crate::routes::radarr::system::status(state).await
}

/// `TaskController.GetResourceById`: a task that does not exist is a null
/// resource, which the framework answers with 204 and no body.
pub async fn task(state: State<AppState>, id: Path<i64>) -> ApiResult<Response> {
    match crate::routes::system::task(state, id).await {
        Ok(found) => Ok(found.into_response()),
        Err(ApiError::NotFound) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(e) => Err(e),
    }
}

const PROWLARR_LOCALIZATION_EN: &str = include_str!("../../../schemas/prowlarr/localization-en.json");

/// `GET /localization`: the strings, under the key Prowlarr spells with a
/// capital.
pub async fn localization() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        format!("{{\"Strings\":{}}}", PROWLARR_LOCALIZATION_EN.trim()),
    )
        .into_response()
}

/// `GET /localization/options`: the languages the UI offers, by their own
/// names (`LocalizationService.GetLocalizationOptions`, recorded).
pub async fn localization_options() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        include_str!("../../../schemas/prowlarr/localization-options.json").trim(),
    )
        .into_response()
}

/// `UiConfigResource`: Prowlarr's has no time zone, and its language is a
/// code.
pub async fn config_ui(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let v = Values::load(&state).await?;
    Ok(Json(json!({
        "firstDayOfWeek": v.int("FirstDayOfWeek", 0),
        "calendarWeekColumnHeader": v.str("CalendarWeekColumnHeader", "ddd M/D"),
        "shortDateFormat": v.str("ShortDateFormat", "MMM D YYYY"),
        "longDateFormat": v.str("LongDateFormat", "dddd, MMMM D YYYY"),
        "timeFormat": v.str("TimeFormat", "h(:mm)a"),
        "showRelativeDates": v.bool("ShowRelativeDates", true),
        "enableColorImpairedMode": v.bool("EnableColorImpairedMode", false),
        "uiLanguage": v.str("UILanguage", "en"),
        "theme": state.settings().host.theme,
        "id": 1,
    })))
}

/// `DevelopmentConfigResource`: the logging settings of `config.xml` and
/// whether indexer answers are logged.
pub async fn config_development(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let v = Values::load(&state).await?;
    let host = &state.settings().host;
    Ok(Json(json!({
        "consoleLogLevel": host.console_log_level,
        "logSql": false,
        "logIndexerResponse": v.bool("LogIndexerResponse", false),
        "logRotate": 50,
        "filterSentryEvents": true,
        "id": 1,
    })))
}

/// `DownloadClientConfigResource`: Prowlarr's has no setting, only its id.
pub async fn config_download_client() -> Json<Value> {
    Json(json!({"id": 1}))
}

// --- tags

/// `TagDetailsResource`: what carries each tag in Prowlarr.
pub async fn tag_details(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(tag_details_all(&state).await?))
}

pub async fn tag_detail(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let all = tag_details_all(&state).await?;
    Ok(Json(crate::error::found(
        all.into_iter().find(|t| t["id"] == id),
    )?))
}

async fn tag_details_all(state: &AppState) -> anyhow::Result<Vec<Value>> {
    state
        .db()
        .call(|conn| {
            let mut tags = store::catalog::list_tags(conn)?;
            tags.sort_by(|a, b| a.label.cmp(&b.label));
            let providers = |kind| store::providers::list_providers(conn, kind);
            let lists = [
                ("notificationIds", providers(ProviderKind::Notification)?),
                ("indexerIds", providers(ProviderKind::Indexer)?),
                ("indexerProxyIds", providers(ProviderKind::IndexerProxy)?),
                ("applicationIds", providers(ProviderKind::Application)?),
            ];
            Ok(tags
                .iter()
                .map(|t| {
                    let mut out = json!({"id": t.id, "label": t.label});
                    for (key, list) in &lists {
                        let ids: Vec<i64> = list
                            .iter()
                            .filter(|p| p.tags.contains(&t.id))
                            .map(|p| p.id)
                            .collect();
                        out[*key] = json!(ids);
                    }
                    out
                })
                .collect())
        })
        .await
}

// --- app profiles

fn app_profile_resource(p: &store::prowlarr::AppSyncProfile) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "enableRss": p.enable_rss,
        "enableInteractiveSearch": p.enable_interactive_search,
        "enableAutomaticSearch": p.enable_automatic_search,
        "minimumSeeders": p.minimum_seeders,
    })
}

pub async fn app_profiles(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let all = state
        .db()
        .call(|c| store::prowlarr::list_app_sync_profiles(c))
        .await?;
    Ok(Json(all.iter().map(app_profile_resource).collect()))
}

pub async fn app_profile(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let found = state
        .db()
        .call(move |c| store::prowlarr::get_app_sync_profile(c, id))
        .await?;
    found
        .map(|p| Json(app_profile_resource(&p)))
        .ok_or_else(|| ApiError::ModelNotFound(format!("AppSyncProfile with ID {id} does not exist")))
}

/// `GET /appprofile/schema`: a new profile, every search allowed.
pub async fn app_profile_schema() -> Json<Value> {
    Json(json!({
        "name": "",
        "enableRss": true,
        "enableInteractiveSearch": true,
        "enableAutomaticSearch": true,
        "minimumSeeders": 1,
    }))
}

/// `GET /api`: the API version Prowlarr speaks.
pub async fn api_root() -> Json<Value> {
    Json(json!({"current": "v1", "deprecated": []}))
}

/// `GET /command`: the commands queued or run lately; none while Prowlarr
/// runs no command (until milestone 5b).
pub async fn commands(state: State<AppState>) -> ApiResult<Response> {
    if state.commands().is_err() {
        return Ok(Json(Vec::<Value>::new()).into_response());
    }
    crate::routes::command::list(state)
        .await
        .map(IntoResponse::into_response)
}

/// `HostConfigResource`: Prowlarr's has how many days of history it keeps.
pub async fn config_host(state: State<AppState>) -> ApiResult<Json<Value>> {
    let v = Values::load(&state).await?;
    let Json(mut out) = crate::routes::config::host(state).await?;
    out["historyCleanupDays"] = json!(v.int("HistoryCleanupDays", 30));
    Ok(Json(out))
}

// --- app profiles written (`AppProfileController`, milestone 5e)

fn app_profile_of(body: &Value, id: i64) -> store::prowlarr::AppSyncProfile {
    let flag = |k: &str| body[k].as_bool().unwrap_or(false);
    store::prowlarr::AppSyncProfile {
        id,
        name: body["name"].as_str().unwrap_or("").to_string(),
        enable_rss: flag("enableRss"),
        enable_interactive_search: flag("enableInteractiveSearch"),
        enable_automatic_search: flag("enableAutomaticSearch"),
        minimum_seeders: body["minimumSeeders"].as_i64().unwrap_or(0),
    }
}

/// `SharedValidator.RuleFor(c => c.Name).NotEmpty()`.
fn validate_app_profile(body: &Value) -> ApiResult<()> {
    if body["name"].as_str().is_none_or(|n| n.trim().is_empty()) {
        return Err(ApiError::ValidationPascal(vec![
            unarr_core::validation::ValidationFailure::not_empty("Name", body["name"].clone()),
        ]));
    }
    Ok(())
}

fn broadcast_app_profile(state: &AppState, action: &str, resource: Value) {
    state
        .hub()
        .broadcast("appprofile", json!({ "action": action, "resource": resource }));
}

/// `POST /appprofile`: 201 with the profile.
pub async fn app_profile_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    validate_app_profile(&body)?;
    let mut profile = app_profile_of(&body, 0);
    let saved = profile.clone();
    profile.id = state
        .db()
        .call(move |c| store::prowlarr::add_app_sync_profile(c, &saved))
        .await?;
    let resource = app_profile_resource(&profile);
    broadcast_app_profile(&state, "created", resource.clone());
    Ok((axum::http::StatusCode::CREATED, Json(resource)).into_response())
}

/// `PUT /appprofile/{id}`: 202 with the profile.
pub async fn app_profile_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    validate_app_profile(&body)?;
    let id = body["id"].as_i64().filter(|i| *i > 0).unwrap_or(id);
    let saved = app_profile_of(&body, id);
    state
        .db()
        .call(move |c| store::prowlarr::update_app_sync_profile(c, &saved))
        .await?;
    // `Accepted(id)` reads it back: a profile that is not there throws.
    let Json(resource) = app_profile(State(state.clone()), Path(id)).await?;
    broadcast_app_profile(&state, "updated", resource.clone());
    Ok((axum::http::StatusCode::ACCEPTED, Json(resource)).into_response())
}

/// `DELETE /appprofile/{id}`: refused while an indexer uses the profile
/// or when it is the last one (`ProfileInUseException`).
pub async fn app_profile_delete(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let in_use = state
        .db()
        .call(move |c| {
            let indexers = store::providers::list_providers(c, unarr_core::model::ProviderKind::Indexer)?;
            let profiles = store::prowlarr::list_app_sync_profiles(c)?;
            Ok(indexers
                .iter()
                .any(|p| p.attributes["appProfileId"].as_i64() == Some(id))
                || profiles.len() == 1)
        })
        .await?;
    if in_use {
        return Err(ApiError::ServerException {
            message: format!("Profile [{id}] is in use."),
            exception: "NzbDrone.Core.Profiles.ProfileInUseException".into(),
        });
    }
    state
        .db()
        .call(move |c| store::prowlarr::delete_app_sync_profile(c, id))
        .await?;
    broadcast_app_profile(&state, "deleted", json!({ "id": id }));
    Ok(Json(json!({})))
}

/// `GET /system/routes`: the original's endpoint graph (`DfaGraphWriter`),
/// recorded from it; Unarr answers the same routes.
pub async fn routes() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain")],
        include_str!("../../../schemas/prowlarr/system-routes.txt"),
    )
        .into_response()
}

/// `GET /system/routes/duplicate`: the endpoints the original declares
/// twice (`DuplicateEndpointDetector`), recorded with the graph.
pub async fn duplicate_routes() -> Response {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        include_str!("../../../schemas/prowlarr/system-routes-duplicate.json"),
    )
        .into_response()
}
