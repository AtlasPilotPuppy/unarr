//! Route tables. `api_router` holds everything under the API prefix (behind
//! the API key); `ui_router` holds what the web UI loads without a key.

pub mod activity;
pub mod backup;
pub mod catalog;
pub mod command;
pub mod config;
pub mod downloadclient_writes;
pub mod episodes;
pub mod feed;
pub mod importlist_writes;
pub mod indexer_writes;
pub mod lidarr;
pub mod mediafiles;
pub mod metadata_writes;
pub mod notification_writes;
#[cfg(feature = "panic-switch")]
pub mod panic_switch;
pub mod providers;
pub mod prowlarr;
pub mod queue;
pub mod radarr;
pub mod release;
pub mod series;
pub mod series_writes;
pub mod settings;
pub mod settings_writes;
pub mod signalr;
pub mod system;

use axum::handler::Handler;
use axum::middleware::{from_fn, map_response};
use axum::routing::{delete, get, post, put};
use axum::Router;

use unarr_core::Personality;

use crate::http::formatter_chooses;
use crate::state::AppState;

/// Routes under `/api/v3` (Sonarr, Radarr) or `/api/v1` (Prowlarr,
/// Lidarr): each personality has its own table.
pub fn api_router(state: &AppState) -> Router<AppState> {
    let api = match state.personality() {
        Personality::Sonarr => sonarr_api_router(),
        Personality::Lidarr => lidarr::api_router(),
        Personality::Radarr => radarr::api_router(),
        Personality::Prowlarr => prowlarr::api_router(),
    };
    #[cfg(feature = "panic-switch")]
    let api = api.route("/system/panic", get(panic_switch::api));
    api
}

/// What is opened with the API key outside the API prefix. The calendar feed:
/// `/feed/v3/calendar/Sonarr.ics` or `Radarr.ics`, and the lower-case
/// spelling the originals' case-insensitive routing also answers.
pub fn feed_router(state: &AppState) -> Router<AppState> {
    let name = state.personality().app_name();
    let handler = match state.personality() {
        Personality::Sonarr => get(feed::calendar),
        Personality::Lidarr => get(lidarr::feed::calendar),
        Personality::Radarr => get(radarr::feed::calendar),
        // No calendar: `GET /api` alone, with Prowlarr's version.
        Personality::Prowlarr => {
            return Router::new()
                .route("/api", get(prowlarr::system::api_root))
                .merge(prowlarr::served_router())
        }
    };
    // `GET /api`, which the originals answer with the versions they speak;
    // Lidarr's feed is under its API's version.
    let (root, version) = match state.personality() {
        Personality::Lidarr => (get(prowlarr::system::api_root), "v1"),
        _ => (get(system::api_root), "v3"),
    };
    Router::new()
        .route("/api", root)
        .route(&format!("/feed/{version}/calendar/{name}.ics"), handler.clone())
        .route(
            &format!("/feed/{version}/calendar/{}.ics", name.to_lowercase()),
            handler,
        )
}

/// The actions Sonarr 4 declares without `[Produces("application/json")]`
/// are marked [`crate::http::FormatterChooses`]: their JSON is also written as
/// `text/json` (issue #62). The others, those with `[Produces]`, and the
/// actions that answer nothing, are not.
fn sonarr_api_router() -> Router<AppState> {
    let fc = || map_response(formatter_chooses);
    Router::new()
        .fallback(unknown_api_route)
        .route("/indexerflag", get(catalog::indexer_flags.layer(fc())))
        .route("/system/status", get(system::status))
        .route("/health", get(system::health))
        .route("/config/host", get(config::host.layer(fc())))
        .route(
            "/config/host/{id}",
            get(config::host)
                .put(settings_writes::host.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/config/ui", get(config::ui))
        .route(
            "/config/ui/{id}",
            get(config::ui)
                .put(settings_writes::ui.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/config/downloadclient", get(config::download_client))
        .route(
            "/config/downloadclient/{id}",
            get(config::download_client)
                .put(settings_writes::download_client.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/config/importlist", get(config::import_list))
        .route(
            "/config/importlist/{id}",
            get(config::import_list)
                .put(settings_writes::import_list.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/series", get(series::list).post(series_writes::add))
        .route("/series/lookup", get(series_writes::lookup.layer(fc())))
        .route("/series/import", post(series_writes::import.layer(fc())))
        .route(
            "/mediacover/{series_id}/{filename}",
            get(series_writes::media_cover_api),
        )
        .route(
            "/series/editor",
            put(series_writes::editor_update.layer(fc())).delete(series_writes::editor_delete.layer(fc())),
        )
        .route(
            "/series/{id}",
            get(series::get)
                .put(series_writes::update)
                .delete(series_writes::delete),
        )
        .route("/series/{id}/folder", get(series_writes::folder.layer(fc())))
        .route("/seasonpass", post(series_writes::season_pass.layer(fc())))
        .route("/parse", get(series_writes::parse))
        .route("/filesystem", get(series_writes::filesystem))
        .route("/filesystem/type", get(series_writes::filesystem_type))
        .route(
            "/filesystem/mediafiles",
            get(series_writes::filesystem_media_files),
        )
        .route(
            "/tag",
            get(catalog::tags).post(settings_writes::tag_create.layer(fc())),
        )
        .route("/tag/detail", get(catalog::tag_details))
        .route("/tag/detail/{id}", get(catalog::tag_detail))
        .route(
            "/tag/{id}",
            get(catalog::tag)
                .put(settings_writes::tag_update.layer(fc()))
                .delete(settings_writes::tag_delete),
        )
        .route(
            "/rootfolder",
            get(catalog::root_folders).post(settings_writes::root_folder_create.layer(fc())),
        )
        .route(
            "/rootfolder/{id}",
            get(catalog::root_folder).delete(settings_writes::root_folder_delete),
        )
        .route("/language", get(catalog::languages.layer(fc())))
        .route("/language/{id}", get(catalog::language))
        .route(
            "/qualitydefinition",
            get(catalog::quality_definitions.layer(fc())),
        )
        .route(
            "/qualitydefinition/limits",
            get(catalog::quality_definition_limits.layer(fc())),
        )
        .route(
            "/qualitydefinition/update",
            put(settings_writes::quality_definition_update_many.layer(fc())),
        )
        .route(
            "/qualitydefinition/{id}",
            get(catalog::quality_definition).put(settings_writes::quality_definition_update.layer(fc())),
        )
        .route(
            "/qualityprofile",
            get(catalog::quality_profiles).post(settings_writes::quality_profile_create.layer(fc())),
        )
        .route(
            "/qualityprofile/schema",
            get(settings_writes::quality_profile_schema.layer(fc())),
        )
        .route(
            "/qualityprofile/{id}",
            get(catalog::quality_profile)
                .put(settings_writes::quality_profile_update.layer(fc()))
                .delete(settings_writes::quality_profile_delete),
        )
        .route(
            "/customformat",
            get(catalog::custom_formats).post(settings_writes::custom_format_create.layer(fc())),
        )
        .route(
            "/customformat/bulk",
            put(settings_writes::custom_format_bulk_update)
                .delete(settings_writes::custom_format_bulk_delete.layer(fc())),
        )
        .route(
            "/customformat/{id}",
            get(catalog::custom_format)
                .put(settings_writes::custom_format_update.layer(fc()))
                .delete(settings_writes::custom_format_delete),
        )
        .route("/diskspace", get(catalog::disk_space))
        .route("/episode", get(episodes::episodes))
        .route(
            "/episode/monitor",
            put(series_writes::episodes_monitor.layer(fc())),
        )
        .route(
            "/episode/{id}",
            get(episodes::episode).put(series_writes::episode_update.layer(fc())),
        )
        .route("/episodefile", get(episodes::episode_files))
        .route("/episodefile/editor", put(mediafiles::editor.layer(fc())))
        .route(
            "/episodefile/bulk",
            put(mediafiles::bulk_update.layer(fc())).delete(mediafiles::bulk_delete.layer(fc())),
        )
        .route(
            "/episodefile/{id}",
            get(episodes::episode_file)
                .put(mediafiles::update.layer(fc()))
                .delete(mediafiles::delete),
        )
        .route(
            "/manualimport",
            get(mediafiles::manual_import).post(mediafiles::reprocess.layer(fc())),
        )
        .route("/rename", get(mediafiles::rename_preview))
        .route("/calendar", get(episodes::calendar))
        // An episode by id under the calendar and the wanted lists is the
        // episode's own resource, on any list or none.
        .route("/calendar/{id}", get(episodes::episode))
        .route("/wanted/missing", get(episodes::missing))
        .route("/wanted/missing/{id}", get(episodes::episode))
        .route("/wanted/cutoff", get(episodes::cutoff))
        .route("/wanted/cutoff/{id}", get(episodes::episode))
        .route("/history", get(activity::history))
        .route("/history/since", get(activity::history_since))
        .route("/history/series", get(activity::history_series))
        .route("/queue", get(queue::list))
        .route("/queue/status", get(queue::status))
        .route("/queue/details", get(queue::details))
        .route("/queue/bulk", delete(queue::remove_many.layer(fc())))
        .route("/queue/grab/bulk", post(queue::grab_many.layer(fc())))
        .route("/queue/grab/{id}", post(queue::grab.layer(fc())))
        .route("/queue/{id}", delete(queue::remove))
        .route("/blocklist", get(activity::blocklist))
        .route("/blocklist/bulk", delete(activity::blocklist_bulk_delete))
        .route("/blocklist/{id}", delete(activity::blocklist_delete))
        .route(
            "/history/failed/{id}",
            post(activity::history_mark_failed.layer(fc())),
        )
        .route("/config/naming", get(settings::naming.layer(fc())))
        .route(
            "/config/naming/{id}",
            get(settings::naming)
                .put(settings_writes::naming.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/config/mediamanagement", get(settings::media_management))
        .route(
            "/config/mediamanagement/{id}",
            get(settings::media_management)
                .put(settings_writes::media_management.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route("/config/indexer", get(settings::indexer_config))
        .route(
            "/config/indexer/{id}",
            get(settings::indexer_config)
                .put(settings_writes::indexer.layer(fc()))
                .route_layer(from_fn(int_id)),
        )
        .route(
            "/config/naming/examples",
            get(settings::naming_examples.layer(fc())),
        )
        .route(
            "/languageprofile",
            get(settings::language_profiles)
                .post(settings::language_profile_create)
                .put(settings::language_profile_update),
        )
        .route("/languageprofile/schema", get(settings::language_profile_schema))
        .route(
            "/languageprofile/{id}",
            get(settings::language_profile)
                .put(settings::language_profile_update_id)
                .delete(settings::language_profile_delete),
        )
        .route("/indexer", get(providers::indexers).post(indexer_writes::create))
        .route("/indexer/schema", get(providers::indexer_schema))
        .route("/indexer/test", post(indexer_writes::test.layer(fc())))
        .route("/indexer/testall", post(indexer_writes::test_all))
        .route("/indexer/action/{name}", post(indexer_writes::action))
        .route(
            "/indexer/bulk",
            put(indexer_writes::bulk_update).delete(indexer_writes::bulk_delete.layer(fc())),
        )
        .route(
            "/indexer/{id}",
            get(providers::indexer)
                .put(indexer_writes::update)
                .delete(indexer_writes::delete.layer(fc())),
        )
        .route(
            "/downloadclient",
            get(providers::download_clients).post(downloadclient_writes::create),
        )
        .route("/downloadclient/schema", get(providers::download_client_schema))
        .route(
            "/downloadclient/test",
            post(downloadclient_writes::test.layer(fc())),
        )
        .route("/downloadclient/testall", post(downloadclient_writes::test_all))
        .route(
            "/downloadclient/action/{name}",
            post(downloadclient_writes::action),
        )
        .route(
            "/downloadclient/bulk",
            put(downloadclient_writes::bulk_update).delete(downloadclient_writes::bulk_delete.layer(fc())),
        )
        .route(
            "/downloadclient/{id}",
            get(providers::download_client)
                .put(downloadclient_writes::update)
                .delete(downloadclient_writes::delete.layer(fc())),
        )
        .route(
            "/notification",
            get(providers::notifications).post(notification_writes::create),
        )
        .route("/notification/schema", get(providers::notification_schema))
        .route("/notification/test", post(notification_writes::test.layer(fc())))
        .route("/notification/testall", post(notification_writes::test_all))
        .route("/notification/action/{name}", post(notification_writes::action))
        .route(
            "/notification/bulk",
            put(notification_writes::bulk_update).delete(notification_writes::bulk_delete.layer(fc())),
        )
        .route(
            "/notification/{id}",
            get(providers::notification)
                .put(notification_writes::update)
                .delete(notification_writes::delete.layer(fc())),
        )
        .route(
            "/importlist",
            get(providers::import_lists).post(importlist_writes::create),
        )
        .route("/importlist/schema", get(providers::import_list_schema))
        .route("/importlist/test", post(importlist_writes::test.layer(fc())))
        .route("/importlist/testall", post(importlist_writes::test_all))
        .route("/importlist/action/{name}", post(importlist_writes::action))
        .route(
            "/importlist/bulk",
            put(importlist_writes::bulk_update).delete(importlist_writes::bulk_delete.layer(fc())),
        )
        .route(
            "/importlist/{id}",
            get(providers::import_list)
                .put(importlist_writes::update)
                .delete(importlist_writes::delete.layer(fc())),
        )
        .route(
            "/metadata",
            get(providers::metadata_list).post(metadata_writes::create),
        )
        .route("/metadata/schema", get(providers::metadata_schema))
        .route("/metadata/test", post(metadata_writes::test.layer(fc())))
        .route("/metadata/testall", post(providers::metadata_test_all))
        .route("/metadata/action/{name}", post(metadata_writes::action))
        // No `/metadata/bulk`: Sonarr hides the base controller's bulk
        // actions, and "bulk" is no `{id}` (see `metadata_writes`).
        .route(
            "/metadata/{id}",
            get(providers::metadata)
                .put(providers::metadata_update)
                .delete(metadata_writes::delete.layer(fc())),
        )
        .route(
            "/importlistexclusion",
            get(providers::import_list_exclusions).post(settings_writes::exclusion_create.layer(fc())),
        )
        .route(
            "/importlistexclusion/paged",
            get(providers::import_list_exclusions_paged),
        )
        .route(
            "/importlistexclusion/bulk",
            delete(settings_writes::exclusion_bulk_delete),
        )
        .route(
            "/importlistexclusion/{id}",
            get(providers::import_list_exclusion)
                .put(settings_writes::exclusion_update.layer(fc()))
                .delete(settings_writes::exclusion_delete),
        )
        .route(
            "/autotagging",
            get(providers::auto_tagging).post(settings_writes::auto_tagging_create.layer(fc())),
        )
        .route(
            "/autotagging/schema",
            get(providers::auto_tagging_schema.layer(fc())),
        )
        .route(
            "/autotagging/{id}",
            get(settings_writes::auto_tagging_one)
                .put(settings_writes::auto_tagging_update.layer(fc()))
                .delete(settings_writes::auto_tagging_delete),
        )
        .route(
            "/customformat/schema",
            get(providers::custom_format_schema.layer(fc())),
        )
        .route(
            "/delayprofile",
            get(providers::delay_profiles).post(settings_writes::delay_profile_create.layer(fc())),
        )
        .route(
            "/delayprofile/reorder/{id}",
            put(settings_writes::delay_profile_reorder.layer(fc())),
        )
        .route(
            "/delayprofile/{id}",
            get(providers::delay_profile)
                .put(settings_writes::delay_profile_update.layer(fc()))
                .delete(settings_writes::delay_profile_delete),
        )
        .route("/release", get(release::list).post(release::grab.layer(fc())))
        .route("/release/push", post(release::push.layer(fc())))
        .route(
            "/releaseprofile",
            get(providers::release_profiles.layer(fc()))
                .post(settings_writes::release_profile_create.layer(fc())),
        )
        .route(
            "/releaseprofile/{id}",
            get(providers::release_profile)
                .put(settings_writes::release_profile_update.layer(fc()))
                .delete(settings_writes::release_profile_delete),
        )
        .route(
            "/remotepathmapping",
            get(providers::remote_path_mappings)
                .post(settings_writes::remote_path_mapping_create.layer(fc())),
        )
        .route(
            "/remotepathmapping/{id}",
            get(providers::remote_path_mapping)
                .put(settings_writes::remote_path_mapping_update.layer(fc()))
                .delete(settings_writes::remote_path_mapping_delete),
        )
        .route(
            "/customfilter",
            get(providers::custom_filters).post(settings_writes::custom_filter_create.layer(fc())),
        )
        .route(
            "/customfilter/{id}",
            get(providers::custom_filter)
                .put(settings_writes::custom_filter_update.layer(fc()))
                .delete(settings_writes::custom_filter_delete),
        )
        .route("/system/shutdown", post(system::shutdown.layer(fc())))
        .route("/system/restart", post(system::restart.layer(fc())))
        .route("/system/task", get(system::tasks.layer(fc())))
        .route("/system/task/{id}", get(system::task))
        .route("/command", get(command::list).post(command::start))
        .route("/command/{id}", get(command::get).delete(command::cancel))
        .route("/log", get(system::log))
        .route("/log/file", get(backup::log_files))
        .route("/log/file/update", get(backup::update_log_files))
        .route("/log/file/{filename}", get(backup::log_file))
        .route("/system/backup", get(backup::list.layer(fc())))
        .route("/system/backup/{id}", delete(backup::delete.layer(fc())))
        .route(
            "/system/backup/restore/upload",
            post(backup::restore_upload.layer(fc()))
                .layer(axum::extract::DefaultBodyLimit::max(backup::UPLOAD_LIMIT)),
        )
        .route("/system/backup/restore/{id}", post(backup::restore.layer(fc())))
        .route("/update", get(system::update))
        .route("/localization", get(system::localization))
        .route(
            "/localization/{id}",
            get(system::localization).route_layer(from_fn(int_id)),
        )
        .route("/localization/language", get(system::localization_language))
}

/// The originals' `{id:int}` on a route whose action reads no id (the
/// settings pages, the dictionary): an id that is not a number matches no
/// route, which the framework's answer turns into the empty 404.
async fn int_id(
    _: axum::extract::Path<i64>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    next.run(request).await
}

/// Routes outside the API prefix. SignalR is the same hub protocol for
/// every personality.
pub fn ui_router(_state: &AppState) -> Router<AppState> {
    let ui = Router::new()
        .route("/signalr/messages/negotiate", post(signalr::negotiate))
        .route("/signalr/messages", get(signalr::connect));
    #[cfg(feature = "panic-switch")]
    let ui = ui.route("/panic", get(panic_switch::page));
    ui
}

/// A shared handler's missing id, as Lidarr and Prowlarr answer it: the
/// repository's `ModelNotFoundException`, naming the entity, reaches the
/// exception handler, where Sonarr and Radarr answer the framework's 404.
/// (Lidarr's and Prowlarr's `RestController` makes it that 404 only for an
/// action that itself says `[RestGetById]`, and no override repeats it.)
async fn named_not_found(
    entity: &'static str,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let id = request.uri().path().rsplit('/').next().unwrap_or("").to_string();
    let response = next.run(request).await;
    if response
        .extensions()
        .get::<crate::error::NotFoundProblem>()
        .is_some()
    {
        return crate::error::ApiError::ModelNotFound(format!("{entity} with ID {id} does not exist"))
            .into_response();
    }
    response
}

/// `GET` by id of a shared handler, its missing id named after `entity`.
pub(crate) fn by_id<H, T>(handler: H, entity: &'static str) -> axum::routing::MethodRouter<AppState>
where
    H: axum::handler::Handler<T, AppState>,
    T: 'static,
{
    get(handler).layer(axum::middleware::from_fn(move |req, next| {
        named_not_found(entity, req, next)
    }))
}

/// The originals answer an unknown API path with an empty 404, and any
/// other method on it with 405 `Allow: GET`: their catch-all route takes
/// `GET` alone (recorded on Sonarr 4.0.20 and Radarr 6.4.4, under `/api/v3`
/// and under `/api/v1` alike).
pub(crate) async fn unknown_api_route(method: axum::http::Method) -> axum::response::Response {
    use axum::response::IntoResponse;
    if method == axum::http::Method::GET {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    }
    (
        axum::http::StatusCode::METHOD_NOT_ALLOWED,
        [(axum::http::header::ALLOW, "GET")],
    )
        .into_response()
}
