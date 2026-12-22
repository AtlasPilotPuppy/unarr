//! Lidarr's route table (`/api/v1`): the handlers every personality
//! shares, and those of this module for the music library and what is
//! shaped otherwise in Lidarr (its profiles, root folders, settings).
//!
//! Milestone 6a made the library readable; 6b adds the acquisition: the
//! commands, releases, the queue and the indexer and download client
//! writes; 6d the settings, the catalogues and the library's writes.

pub mod activity;
pub mod catalog;
pub mod catalog_writes;
pub mod config;
pub mod config_writes;
pub mod feed;
pub mod import;
pub mod library;
pub mod library_writes;
pub mod parse;
pub mod queue;
pub mod release;
pub mod resources;
pub mod system;

use axum::handler::Handler;
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::Router;

use crate::http::through_mvc;
use crate::routes::{
    backup, by_id, catalog as shared_catalog, config as shared_config, downloadclient_writes, indexer_writes,
    providers as shared_providers, radarr, system as shared_system,
};
use crate::state::AppState;

/// Lidarr's strings, as its `LocalizationResource` writes them.
const LOCALIZATION_EN: &str = include_str!("../../../schemas/lidarr/localization-en.json");

/// The strings as `LocalizationService` loads them: into a dictionary that
/// ignores case, the first of two keys that differ only in case kept
/// (`CustomFormat` and `Customformat`). The file has one key a line.
fn strings() -> &'static str {
    static STRINGS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STRINGS.get_or_init(|| {
        let mut seen = std::collections::HashSet::new();
        let mut kept: Vec<&str> = Vec::new();
        for line in LOCALIZATION_EN.lines() {
            let t = line.trim();
            if let Some(key) = t.strip_prefix('"').and_then(|k| k.split('"').next()) {
                if !seen.insert(key.to_lowercase()) {
                    continue;
                }
            }
            kept.push(line);
        }
        // A dropped last entry leaves the one before with its comma.
        let text = kept.join("\n");
        let text = text.trim_end();
        let body = text
            .strip_suffix('}')
            .unwrap_or(text)
            .trim_end()
            .trim_end_matches(',');
        format!("{body}\n}}")
    })
}

async fn localization() -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        format!("{{\"strings\":{}}}", strings()),
    )
        .into_response()
}

/// Routes under `/api/v1`.
pub fn api_router() -> Router<AppState> {
    let router = Router::new()
        .fallback(crate::routes::unknown_api_route)
        .route("/system/status", get(radarr::system::status))
        .route("/system/shutdown", post(shared_system::shutdown))
        .route("/system/restart", post(shared_system::restart))
        .route("/system/plugins", get(system::plugins))
        .route("/health", get(shared_system::health))
        .route("/diskspace", get(shared_catalog::disk_space))
        .route("/system/task", get(shared_system::tasks))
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
            get(crate::routes::command::list).post(crate::routes::command::start),
        )
        .route(
            "/command/{id}",
            get(crate::routes::command::get).delete(crate::routes::command::cancel),
        )
        .route("/release", get(release::list).post(release::grab))
        .route("/release/push", post(release::push))
        .route("/log", get(shared_system::log))
        .route("/log/file", get(backup::log_files))
        .route("/log/file/update", get(backup::update_log_files))
        .route("/log/file/{filename}", get(backup::log_file))
        .route("/update", get(shared_system::update))
        .route("/localization", get(localization))
        // Lidarr's host and naming actions have no `[Produces]`: their JSON
        // is also written as `text/json`, as Sonarr's (issue #62).
        .route(
            "/config/host",
            get(shared_config::host.layer(map_response(crate::http::formatter_chooses)))
                .layer(map_response(through_mvc)),
        )
        .route(
            "/config/host/{id}",
            get(shared_config::host).put(
                crate::routes::settings_writes::host.layer(map_response(crate::http::formatter_chooses)),
            ),
        )
        .route("/config/ui", get(config::ui))
        .route("/config/ui/{id}", get(config::ui).put(config_writes::ui))
        .route("/config/downloadclient", get(shared_config::download_client))
        .route(
            "/config/downloadclient/{id}",
            get(shared_config::download_client).put(crate::routes::settings_writes::download_client),
        )
        .route("/config/indexer", get(config::indexer))
        .route(
            "/config/indexer/{id}",
            get(config::indexer).put(config_writes::indexer),
        )
        .route("/config/mediamanagement", get(config::media_management))
        .route(
            "/config/mediamanagement/{id}",
            get(config::media_management).put(config_writes::media_management),
        )
        .route("/config/metadataprovider", get(config::metadata_provider))
        .route(
            "/config/metadataprovider/{id}",
            get(config::metadata_provider).put(config_writes::metadata_provider),
        )
        .route(
            "/config/naming",
            get(config::naming.layer(map_response(crate::http::formatter_chooses))),
        )
        .route(
            "/config/naming/examples",
            get(config_writes::naming_examples.layer(map_response(crate::http::formatter_chooses))),
        )
        .route(
            "/config/naming/{id}",
            get(config::naming)
                .put(config_writes::naming.layer(map_response(crate::http::formatter_chooses))),
        )
        .route(
            "/tag",
            get(shared_catalog::tags).post(crate::routes::settings_writes::tag_create),
        )
        .route("/tag/detail", get(catalog::tag_details))
        .route("/tag/detail/{id}", get(catalog::tag_detail))
        .route(
            "/tag/{id}",
            by_id(shared_catalog::tag, "Tag")
                .put(crate::routes::settings_writes::tag_update)
                .delete(crate::routes::settings_writes::tag_delete),
        )
        .route(
            "/rootfolder",
            get(catalog::root_folders).post(catalog_writes::root_folder_create),
        )
        .route(
            "/rootfolder/{id}",
            get(catalog::root_folder)
                .put(catalog_writes::root_folder_update)
                .delete(catalog_writes::root_folder_delete),
        )
        .route("/language", get(catalog::languages))
        .route("/language/{id}", get(catalog::language))
        .route("/indexerflag", get(catalog::indexer_flags))
        .route("/qualitydefinition", get(catalog::quality_definitions))
        .route(
            "/qualitydefinition/update",
            put(crate::routes::settings_writes::quality_definition_update_many),
        )
        .route(
            "/qualitydefinition/{id}",
            get(catalog::quality_definition).put(crate::routes::settings_writes::quality_definition_update),
        )
        .route(
            "/qualityprofile",
            get(catalog::quality_profiles).post(crate::routes::settings_writes::quality_profile_create),
        )
        .route("/qualityprofile/schema", get(catalog::quality_profile_schema))
        .route(
            "/qualityprofile/{id}",
            get(catalog::quality_profile)
                .put(crate::routes::settings_writes::quality_profile_update)
                .delete(crate::routes::settings_writes::quality_profile_delete),
        )
        .route(
            "/metadataprofile",
            get(catalog::metadata_profiles).post(catalog_writes::metadata_profile_create),
        )
        .route("/metadataprofile/schema", get(catalog::metadata_profile_schema))
        .route(
            "/metadataprofile/{id}",
            get(catalog::metadata_profile_one)
                .put(catalog_writes::metadata_profile_update)
                .delete(catalog_writes::metadata_profile_delete),
        )
        .route(
            "/delayprofile",
            get(catalog::delay_profiles).post(catalog_writes::delay_profile_create),
        )
        .route("/delayprofile/schema", get(catalog::delay_profile_schema))
        .route(
            "/delayprofile/reorder/{id}",
            put(catalog_writes::delay_profile_reorder),
        )
        .route(
            "/delayprofile/{id}",
            get(catalog::delay_profile)
                .put(catalog_writes::delay_profile_update)
                .delete(catalog_writes::delay_profile_delete),
        )
        .route(
            "/releaseprofile",
            get(shared_providers::release_profiles)
                .post(crate::routes::settings_writes::release_profile_create),
        )
        .route(
            "/releaseprofile/{id}",
            by_id(shared_providers::release_profile, "ReleaseProfile")
                .put(crate::routes::settings_writes::release_profile_update)
                .delete(crate::routes::settings_writes::release_profile_delete),
        )
        .route(
            "/remotepathmapping",
            get(shared_providers::remote_path_mappings)
                .post(crate::routes::settings_writes::remote_path_mapping_create),
        )
        .route(
            "/remotepathmapping/{id}",
            by_id(shared_providers::remote_path_mapping, "RemotePathMapping")
                .put(crate::routes::settings_writes::remote_path_mapping_update)
                .delete(crate::routes::settings_writes::remote_path_mapping_delete),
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
        .route(
            "/customformat",
            get(shared_catalog::custom_formats).post(crate::routes::settings_writes::custom_format_create),
        )
        .route(
            "/customformat/bulk",
            put(crate::routes::settings_writes::custom_format_bulk_update)
                .delete(crate::routes::settings_writes::custom_format_bulk_delete),
        )
        .route(
            "/customformat/schema",
            get(shared_providers::custom_format_schema),
        )
        .route(
            "/customformat/{id}",
            get(shared_catalog::custom_format)
                .put(crate::routes::settings_writes::custom_format_update)
                .delete(crate::routes::settings_writes::custom_format_delete),
        )
        .route(
            "/autotagging",
            get(shared_providers::auto_tagging).post(crate::routes::settings_writes::auto_tagging_create),
        )
        .route("/autotagging/schema", get(shared_providers::auto_tagging_schema))
        .route(
            "/autotagging/{id}",
            get(crate::routes::settings_writes::auto_tagging_one)
                .put(crate::routes::settings_writes::auto_tagging_update)
                .delete(crate::routes::settings_writes::auto_tagging_delete),
        )
        .route(
            "/importlistexclusion",
            get(catalog::exclusions).post(catalog_writes::exclusion_create),
        )
        .route(
            "/importlistexclusion/{id}",
            get(catalog::exclusion_one)
                .put(catalog_writes::exclusion_update)
                .delete(catalog_writes::exclusion_delete),
        )
        .route("/filesystem", get(crate::routes::series_writes::filesystem))
        .route(
            "/filesystem/type",
            get(crate::routes::series_writes::filesystem_type),
        )
        .route(
            "/filesystem/mediafiles",
            get(crate::routes::series_writes::filesystem_media_files),
        )
        .route(
            "/artist",
            get(library::artists).post(library_writes::artist_create),
        )
        .route("/artist/lookup", get(library_writes::artist_lookup))
        .route(
            "/artist/editor",
            put(library_writes::artist_editor).delete(library_writes::artist_editor_delete),
        )
        .route(
            "/artist/{id}",
            get(library::artist)
                .put(library_writes::artist_update)
                .delete(library_writes::artist_delete),
        )
        .route("/album", get(library::albums).post(library_writes::album_create))
        .route("/album/lookup", get(library_writes::album_lookup))
        .route("/album/monitor", put(library_writes::album_monitor))
        .route(
            "/album/{id}",
            get(library::album)
                .put(library_writes::album_update)
                .delete(library_writes::album_delete),
        )
        // No `GET`: the original answers 404 for any other method.
        .route(
            "/albumstudio",
            post(library_writes::album_studio).fallback(crate::routes::unknown_api_route),
        )
        .route("/search", get(library_writes::search))
        .route("/track", get(library::tracks))
        .route("/track/{id}", get(library::track))
        .route("/trackfile", get(library::track_files))
        .route("/trackfile/bulk", delete(library_writes::track_file_bulk_delete))
        .route("/trackfile/editor", put(library_writes::track_file_editor))
        .route(
            "/trackfile/{id}",
            get(library::track_file)
                .put(library_writes::track_file_update)
                .delete(library_writes::track_file_delete),
        )
        .route("/wanted/missing", get(library::missing))
        .route("/wanted/cutoff", get(library::cutoff))
        .route("/calendar", get(library::calendar))
        .route("/history", get(activity::history))
        .route("/history/since", get(activity::history_since))
        .route("/history/artist", get(activity::history_artist))
        .route("/history/failed/{id}", post(activity::history_mark_failed))
        .route("/parse", get(parse::parse))
        .route("/blocklist", get(activity::blocklist))
        .route(
            "/blocklist/bulk",
            delete(crate::routes::activity::blocklist_bulk_delete),
        )
        .route(
            "/blocklist/{id}",
            delete(crate::routes::activity::blocklist_delete),
        )
        .route("/queue", get(queue::list))
        .route("/queue/status", get(queue::status))
        .route("/queue/details", get(queue::details))
        .route("/queue/bulk", delete(queue::remove_many))
        .route("/queue/grab/bulk", post(queue::grab_many))
        .route("/queue/grab/{id}", post(queue::grab))
        .route("/queue/{id}", delete(queue::remove))
        .route("/mediacover/artist/{id}/{filename}", get(catalog::artist_cover))
        .route("/mediacover/album/{id}/{filename}", get(catalog::album_cover));
    let router = router
        .route(
            "/indexer",
            get(shared_providers::indexers).post(indexer_writes::create),
        )
        .route("/indexer/schema", get(shared_providers::indexer_schema))
        .route("/indexer/test", post(indexer_writes::test))
        .route("/indexer/testall", post(indexer_writes::test_all))
        .route("/indexer/action/{name}", post(indexer_writes::action))
        .route(
            "/indexer/bulk",
            put(indexer_writes::bulk_update).delete(indexer_writes::bulk_delete),
        )
        .route(
            "/indexer/{id}",
            by_id(shared_providers::indexer, "IndexerDefinition")
                .put(indexer_writes::update)
                .delete(indexer_writes::delete),
        )
        .route(
            "/downloadclient",
            get(shared_providers::download_clients).post(downloadclient_writes::create),
        )
        .route(
            "/downloadclient/schema",
            get(shared_providers::download_client_schema),
        )
        .route("/downloadclient/test", post(downloadclient_writes::test))
        .route("/downloadclient/testall", post(downloadclient_writes::test_all))
        .route(
            "/downloadclient/action/{name}",
            post(downloadclient_writes::action),
        )
        .route(
            "/downloadclient/bulk",
            put(downloadclient_writes::bulk_update).delete(downloadclient_writes::bulk_delete),
        )
        .route(
            "/downloadclient/{id}",
            by_id(shared_providers::download_client, "DownloadClientDefinition")
                .put(downloadclient_writes::update)
                .delete(downloadclient_writes::delete),
        );
    let router = router
        .route(
            "/notification",
            get(shared_providers::notifications).post(crate::routes::notification_writes::create),
        )
        .route("/notification/schema", get(shared_providers::notification_schema))
        .route(
            "/notification/test",
            post(crate::routes::notification_writes::test),
        )
        .route(
            "/notification/testall",
            post(crate::routes::notification_writes::test_all),
        )
        .route(
            "/notification/action/{name}",
            post(crate::routes::notification_writes::action),
        )
        .route(
            "/notification/{id}",
            by_id(shared_providers::notification, "NotificationDefinition")
                .put(crate::routes::notification_writes::update)
                .delete(crate::routes::notification_writes::delete),
        )
        .route(
            "/manualimport",
            get(import::manual_import).post(import::manual_import_update),
        )
        .route("/rename", get(import::rename))
        .route("/retag", get(import::retag));
    router
        .route(
            "/importlist",
            get(shared_providers::import_lists).post(crate::routes::importlist_writes::create),
        )
        .route("/importlist/schema", get(shared_providers::import_list_schema))
        .route("/importlist/test", post(crate::routes::importlist_writes::test))
        .route(
            "/importlist/testall",
            post(crate::routes::importlist_writes::test_all),
        )
        .route(
            "/importlist/action/{name}",
            post(crate::routes::importlist_writes::action),
        )
        .route(
            "/importlist/bulk",
            put(crate::routes::importlist_writes::bulk_update)
                .delete(crate::routes::importlist_writes::bulk_delete),
        )
        .route(
            "/importlist/{id}",
            by_id(shared_providers::import_list, "ImportListDefinition")
                .put(crate::routes::importlist_writes::update)
                .delete(crate::routes::importlist_writes::delete),
        )
        .route(
            "/metadata",
            get(shared_providers::metadata_list).post(crate::routes::metadata_writes::create),
        )
        .route("/metadata/schema", get(shared_providers::metadata_schema))
        .route("/metadata/test", post(crate::routes::metadata_writes::test))
        .route("/metadata/testall", post(shared_providers::metadata_test_all))
        .route(
            "/metadata/{id}",
            by_id(shared_providers::metadata, "MetadataDefinition")
                .put(shared_providers::metadata_update)
                .delete(crate::routes::metadata_writes::delete),
        )
}
