//! Prowlarr's route table (`/api/v1`): the handlers every personality
//! shares, and those of this module for what is Prowlarr's alone (its
//! indexers and their definitions, applications, app profiles, indexer
//! proxies, history and statistics).
//!
//! Milestone 5b adds the search, the served Newznab and Torznab and the
//! indexer writes; 5e the other writes and the applications' sync.

pub mod activity;
pub mod config_writes;
pub mod indexer_writes;
pub mod indexers;
pub mod newznab;
pub mod provider_writes;
pub mod search;
pub mod system;

use axum::middleware::map_response;
use axum::routing::{delete, get, post};
use axum::Router;

use crate::http::through_mvc;
use crate::routes::{
    backup, by_id, catalog as shared_catalog, providers as shared_providers, system as shared_system,
};
use crate::state::AppState;

/// A provider kind's routes: the reads of `indexers`, the writes of
/// `provider_writes`.
macro_rules! provider_routes {
    ($base:literal, $list:ident, $schema:ident, $get:ident, $writes:ident) => {
        Router::new()
            .route($base, get(indexers::$list).post(provider_writes::$writes::create))
            .route(concat!($base, "/schema"), get(indexers::$schema))
            .route(concat!($base, "/test"), post(provider_writes::$writes::test))
            .route(
                concat!($base, "/testall"),
                post(provider_writes::$writes::test_all),
            )
            .route(
                concat!($base, "/action/{name}"),
                post(provider_writes::$writes::action),
            )
            .route(concat!($base, "/bulk"), provider_writes::$writes::bulk_routes())
            .route(
                concat!($base, "/{id}"),
                get(indexers::$get)
                    .put(provider_writes::$writes::update)
                    .delete(provider_writes::$writes::delete),
            )
    };
}

/// Prowlarr's serializer writes the placeholders of a validation failure
/// as FluentValidation names them (`PropertyName`): the handlers the
/// personalities share answer in Sonarr's spelling, made Prowlarr's here.
async fn pascal_validation(response: axum::response::Response) -> axum::response::Response {
    if response.status() != axum::http::StatusCode::BAD_REQUEST {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 1024 * 1024).await else {
        return axum::response::Response::from_parts(parts, axum::body::Body::empty());
    };
    let body = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(serde_json::Value::Array(failures))
            if failures
                .iter()
                .any(|f| f.get("formattedMessagePlaceholderValues").is_some()) =>
        {
            let failures: Vec<serde_json::Value> = failures
                .into_iter()
                .map(crate::error::pascal_placeholders)
                .collect();
            let text = serde_json::to_vec(&failures).unwrap_or_default();
            parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            axum::body::Body::from(text)
        }
        _ => axum::body::Body::from(bytes),
    };
    axum::response::Response::from_parts(parts, body)
}

/// Routes under `/api/v1`.
pub fn api_router() -> Router<AppState> {
    api_routes().layer(map_response(pascal_validation))
}

fn api_routes() -> Router<AppState> {
    Router::new()
        .fallback(crate::routes::unknown_api_route)
        .route("/system/status", get(system::status))
        .route("/system/shutdown", post(shared_system::shutdown))
        .route("/system/restart", post(shared_system::restart))
        .route("/health", get(shared_system::health))
        .route("/system/task", get(shared_system::tasks))
        .route("/system/routes", get(system::routes))
        .route("/filesystem", get(crate::routes::series_writes::filesystem))
        .route(
            "/filesystem/type",
            get(crate::routes::series_writes::filesystem_type),
        )
        .route("/system/routes/duplicate", get(system::duplicate_routes))
        .route("/system/task/{id}", get(system::task))
        .route("/system/backup", get(backup::list))
        .route("/system/backup/{id}", delete(backup::delete))
        .route(
            "/system/backup/restore/upload",
            post(backup::restore_upload).layer(axum::extract::DefaultBodyLimit::max(backup::UPLOAD_LIMIT)),
        )
        .route("/system/backup/restore/{id}", post(backup::restore))
        .route(
            "/command",
            get(system::commands).post(crate::routes::command::start),
        )
        .route(
            "/command/{id}",
            get(crate::routes::command::get).delete(crate::routes::command::cancel),
        )
        .route("/log", get(shared_system::log))
        .route("/log/file", get(backup::log_files))
        .route("/log/file/update", get(backup::update_log_files))
        .route("/log/file/{filename}", get(backup::log_file))
        .route("/update", get(shared_system::update))
        .route("/localization", get(system::localization))
        .route("/localization/options", get(system::localization_options))
        .route(
            "/config/host",
            get(system::config_host)
                .put(crate::routes::settings_writes::host)
                .layer(map_response(through_mvc)),
        )
        .route(
            "/config/host/{id}",
            get(system::config_host).put(crate::routes::settings_writes::host),
        )
        .route("/config/ui", get(system::config_ui).put(config_writes::ui))
        .route("/config/ui/{id}", get(system::config_ui).put(config_writes::ui))
        .route(
            "/config/development",
            get(system::config_development).put(config_writes::development),
        )
        .route(
            "/config/development/{id}",
            get(system::config_development).put(config_writes::development),
        )
        .route(
            "/config/downloadclient",
            get(system::config_download_client).put(config_writes::download_client),
        )
        .route(
            "/config/downloadclient/{id}",
            get(system::config_download_client).put(config_writes::download_client),
        )
        .route(
            "/tag",
            get(shared_catalog::tags).post(crate::routes::settings_writes::tag_create),
        )
        .route("/tag/detail", get(system::tag_details))
        .route("/tag/detail/{id}", by_id(system::tag_detail, "Tag"))
        .route(
            "/tag/{id}",
            by_id(shared_catalog::tag, "Tag")
                .put(crate::routes::settings_writes::tag_update)
                .delete(crate::routes::settings_writes::tag_delete),
        )
        .route(
            "/customfilter",
            get(shared_providers::custom_filters).post(crate::routes::settings_writes::custom_filter_create),
        )
        .route(
            "/customfilter/{id}",
            by_id(shared_providers::custom_filter, "CustomFilter")
                .put(crate::routes::settings_writes::custom_filter_update)
                .delete(crate::routes::settings_writes::custom_filter_delete),
        )
        .route("/indexer", get(indexers::list).post(indexer_writes::create))
        .route("/indexer/schema", get(indexers::schema))
        .route("/indexer/categories", get(indexers::categories))
        .route("/indexer/test", post(indexer_writes::test))
        .route("/indexer/testall", post(indexer_writes::test_all))
        .route("/indexer/action/{name}", post(indexer_writes::action))
        .route(
            "/indexer/bulk",
            axum::routing::put(indexer_writes::bulk_update).delete(indexer_writes::bulk_delete),
        )
        .route(
            "/indexer/{id}",
            get(indexers::get)
                .put(indexer_writes::update)
                .delete(indexer_writes::delete),
        )
        .route("/indexer/{id}/newznab", get(newznab::served_by_api_route))
        .route("/indexer/{id}/download", get(newznab::download_by_api_route))
        .route("/search", get(search::search).post(search::grab))
        .route("/search/bulk", post(search::grab_bulk))
        .route("/indexerstatus", get(indexers::statuses))
        .route("/indexerstats", get(activity::indexer_stats))
        .merge(provider_routes!(
            "/indexerproxy",
            proxies,
            proxy_schema,
            proxy,
            proxies
        ))
        .merge(provider_routes!(
            "/applications",
            applications,
            application_schema,
            application,
            applications
        ))
        .route(
            "/appprofile",
            get(system::app_profiles).post(system::app_profile_create),
        )
        .route("/appprofile/schema", get(system::app_profile_schema))
        .route(
            "/appprofile/{id}",
            get(system::app_profile)
                .put(system::app_profile_update)
                .delete(system::app_profile_delete),
        )
        .merge(provider_routes!(
            "/downloadclient",
            download_clients,
            download_client_schema,
            download_client,
            download_clients
        ))
        .merge(provider_routes!(
            "/notification",
            notifications,
            notification_schema,
            notification,
            notifications
        ))
        .route("/history", get(activity::history))
        .route("/history/since", get(activity::history_since))
        .route("/history/indexer", get(activity::history_indexer))
}

/// The served side, outside the API prefix and keyed by `apikey` like it:
/// each indexer's Newznab or Torznab API and its downloads.
pub fn served_router() -> Router<AppState> {
    Router::new()
        .route("/{id}/api", get(newznab::served))
        .route("/{id}/download", get(newznab::download))
}
