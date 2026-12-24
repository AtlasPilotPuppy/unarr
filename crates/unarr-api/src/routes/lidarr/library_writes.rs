//! Lidarr's library written: the lookups on the metadata server
//! (`artist/lookup`, `album/lookup`, `search`), artists and albums added,
//! edited, monitored, moved and deleted, the editors and the album studio,
//! as the original's controllers do them, with their validation.

use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use unarr_core::commands::{CommandBody, CommandPriority, CommandTrigger};
use unarr_core::music::import::events::MusicImportEvent;
use unarr_core::music::manage::{self, Deleted, NewArtist};
use unarr_core::music::remote::{RemoteAlbum, RemoteMetadata};
use unarr_core::music::store::{self, Album, AlbumRelease, Artist, ArtistMetadata};
use unarr_core::validation::ValidationFailure;

use super::resources::{self as res, AlbumContext};
use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::routes::settings_writes::{accepted, rule};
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

fn music_event(state: &AppState, e: MusicImportEvent) {
    if let Ok(runtime) = state.commands() {
        runtime.emit_music(e);
    }
}

async fn push(state: &AppState, body: CommandBody, trigger: CommandTrigger) -> ApiResult<()> {
    state
        .commands()?
        .queue()
        .push(body, CommandPriority::Normal, trigger, state.now())
        .await?;
    Ok(())
}

fn metadata_unavailable(e: unarr_core::music::metadata::MetadataError) -> ApiError {
    ApiError::Unavailable {
        message: e.to_string(),
        exception: "NzbDrone.Core.MetadataSource.SkyHook.SkyHookException".into(),
    }
}

// --- the resources of what the server answered

/// `IsMbidQuery` and the id it names: `Some(None)` for a query of that
/// form whose id is no id.
fn mbid_query(term: &str) -> Option<Option<String>> {
    let lower = term.to_lowercase();
    if !(lower.starts_with("lidarr:") || lower.starts_with("lidarrid:") || lower.starts_with("mbid:")) {
        return None;
    }
    let slug = lower.split(':').nth(1).unwrap_or("").trim().to_string();
    if slug.is_empty() || slug.chars().any(char::is_whitespace) {
        return Some(None);
    }
    Some(uuid_text(&slug))
}

/// `Guid.TryParse` then `ToString()`.
fn uuid_text(s: &str) -> Option<String> {
    let t = s.trim_matches(['{', '}', '(', ')']);
    let hex: String = t.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    if t.contains('-')
        && ![8, 13, 18, 23]
            .iter()
            .all(|&i| t.as_bytes().get(i) == Some(&b'-'))
    {
        return None;
    }
    let h = hex.to_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

fn metadata_row(m: &RemoteMetadata) -> ArtistMetadata {
    ArtistMetadata {
        id: 0,
        foreign_artist_id: m.foreign_artist_id.clone(),
        name: m.name.clone(),
        overview: m.overview.clone(),
        disambiguation: m.disambiguation.clone(),
        artist_type: m.artist_type.clone(),
        status: m.status,
        images: m.images.clone(),
        links: m.links.clone(),
        genres: m.genres.clone(),
        ratings: m.ratings.clone(),
        members: json!([]),
    }
}

/// An artist the library does not have, as a lookup shows it: `names`
/// when it came from `GetArtistInfo` (which sets its clean and sort
/// names).
fn virtual_artist(m: &RemoteMetadata, names: bool) -> Artist {
    Artist {
        id: 0,
        clean_name: if names {
            unarr_core::music::parser::clean_artist_name(&m.name)
        } else {
            String::new()
        },
        sort_name: names.then(|| unarr_core::music::parser::normalize_title(&m.name)),
        path: String::new(),
        monitored: false,
        monitor_new_items: 0,
        quality_profile_id: 0,
        metadata_profile_id: 0,
        tags: Vec::new(),
        added: Some("0001-01-01T00:00:00Z".into()),
        add_options: Value::Null,
        last_info_sync: None,
        metadata: metadata_row(m),
    }
}

/// `MediaCoverService.ConvertToLocalUrls` for an entity not in the library:
/// each image through the cover proxy.
fn proxied_images(images: &Value, url_base: &str) -> Value {
    let raw = res::raw_images(images);
    Value::Array(
        raw.as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                let mut i = i.clone();
                let remote = images_remote(&i);
                if let (Some(o), Some(remote)) = (i.as_object_mut(), remote) {
                    o.insert(
                        "url".into(),
                        json!(unarr_core::tv::covers::proxy_url(url_base, &remote)),
                    );
                }
                i
            })
            .collect(),
    )
}

fn images_remote(i: &Value) -> Option<String> {
    i["remoteUrl"].as_str().map(str::to_string)
}

fn first_remote(images: &Value, kind: &str) -> Option<String> {
    images
        .as_array()?
        .iter()
        .find(|i| {
            i["coverType"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(kind))
        })
        .and_then(images_remote)
}

/// An artist as the lookups and the search show it: `ToResource`, its
/// images local or proxied, the poster's remote URL, its folder.
fn lookup_artist(state: &AppState, a: &Artist, naming: &store::NamingConfig) -> Value {
    let mut out = res::artist_plain(a);
    let images = if a.id > 0 {
        res::local_images(
            &a.metadata.images,
            state.url_base(),
            &state.runtime().media_cover_dir,
            &a.id.to_string(),
        )
    } else {
        proxied_images(&a.metadata.images, state.url_base())
    };
    out.insert("images".into(), images);
    if a.id == 0 {
        out.remove("id");
        out.remove("path");
        if a.clean_name.is_empty() {
            out.remove("cleanName");
        }
    }
    if let Some(poster) = first_remote(&a.metadata.images, "poster") {
        out.insert("remotePoster".into(), json!(poster));
    }
    out.insert(
        "folder".into(),
        json!(unarr_core::music::naming::artist_folder(
            &a.metadata.name,
            a.metadata.genres.get(0).and_then(Value::as_str),
            &a.metadata.foreign_artist_id,
            a.metadata.disambiguation.as_deref(),
            naming,
        )),
    );
    Value::Object(out)
}

fn release_rows(album: &RemoteAlbum) -> Vec<AlbumRelease> {
    album
        .releases
        .iter()
        .map(|r| AlbumRelease {
            id: 0,
            album_id: 0,
            foreign_release_id: r.foreign_release_id.clone(),
            title: r.title.clone(),
            status: r.status.clone(),
            duration: r.duration,
            track_count: r.track_count,
            media: r.media.clone(),
            disambiguation: Some(r.disambiguation.clone()),
            country: r.country.clone(),
            label: r.label.clone(),
            release_date: r.release_date.clone(),
            monitored: r.monitored,
        })
        .collect()
}

fn album_row(a: &RemoteAlbum) -> Album {
    Album {
        id: 0,
        foreign_album_id: a.foreign_album_id.clone(),
        artist_metadata_id: 0,
        artist_id: 0,
        title: a.title.clone(),
        overview: a.overview.clone(),
        disambiguation: a.disambiguation.clone(),
        images: a.images.clone(),
        links: a.links.clone(),
        genres: a.genres.clone(),
        ratings: a.ratings.clone(),
        monitored: false,
        any_release_ok: true,
        profile_id: 0,
        album_type: a.album_type.clone(),
        secondary_types: a.secondary_types.clone(),
        release_date: a.release_date.clone(),
        added: None,
        add_options: Value::Null,
        last_search_time: None,
    }
}

/// An album as the lookups and the search show it.
fn lookup_album(
    state: &AppState,
    b: &Album,
    releases: &[AlbumRelease],
    artist: &Artist,
    naming: &store::NamingConfig,
    with_folder: bool,
) -> Value {
    let mut out = res::album_resource(
        b,
        &AlbumContext {
            releases,
            artist: Some(artist),
            statistics: None,
            covers: None,
        },
    );
    let artist_value = lookup_artist(state, artist, naming);
    if let Some(o) = out.as_object_mut() {
        let images = if b.id > 0 {
            res::local_images(
                &b.images,
                state.url_base(),
                &state.runtime().media_cover_dir,
                &format!("Albums/{}", b.id),
            )
        } else {
            proxied_images(&b.images, state.url_base())
        };
        o.insert("images".into(), images);
        if b.id == 0 {
            o.remove("id");
        }
        if let Some(cover) = first_remote(&b.images, "cover") {
            o.insert("remoteCover".into(), json!(cover));
        }
        let mut artist_value = artist_value;
        if !with_folder {
            if let Some(a) = artist_value.as_object_mut() {
                a.remove("folder");
                a.remove("remotePoster");
                a.insert("images".into(), res::raw_images(&artist.metadata.images));
            }
        }
        o.insert("artist".into(), artist_value);
    }
    out
}

async fn naming(state: &AppState) -> ApiResult<store::NamingConfig> {
    Ok(state.db().call(|c| store::naming(c)).await?)
}

async fn library_artist(state: &AppState, foreign_id: &str) -> ApiResult<Option<Artist>> {
    let id = foreign_id.to_string();
    Ok(state.db().call(move |c| store::find_artist(c, &id)).await?)
}

async fn library_album(state: &AppState, foreign_id: &str) -> ApiResult<Option<(Album, Vec<AlbumRelease>)>> {
    let id = foreign_id.to_string();
    Ok(state
        .db()
        .call(move |c| {
            let found = store::albums_where(c, "WHERE b.foreign_album_id = ?1", rusqlite::params![id])?
                .into_iter()
                .next();
            Ok(match found {
                Some(b) => {
                    let releases = store::releases_of_albums(c, &[b.id])?;
                    Some((b, releases))
                }
                None => None,
            })
        })
        .await?)
}

/// `SearchForNewArtist`.
async fn search_artists(state: &AppState, term: &str) -> ApiResult<Vec<Artist>> {
    let metadata = state.commands()?.lidarr_metadata().await;
    if let Some(id) = mbid_query(term) {
        let Some(id) = id else { return Ok(Vec::new()) };
        if let Some(a) = library_artist(state, &id).await? {
            return Ok(vec![a]);
        }
        let first_profile = state
            .db()
            .call(|c| store::list_metadata_profiles(c))
            .await?
            .first()
            .map_or(0, |p| p.id);
        return Ok(
            match unarr_core::music::refresh::artist_info(state.db(), &metadata, &id, first_profile)
                .await
                .map_err(metadata_unavailable)?
            {
                Some((m, _)) => vec![virtual_artist(&m, true)],
                None => Vec::new(),
            },
        );
    }
    let found = metadata
        .search("artist", term, None)
        .await
        .map_err(metadata_unavailable)?;
    let mut out = Vec::new();
    for r in found {
        let m = unarr_core::music::remote::map_metadata(&r);
        match library_artist(state, &m.foreign_artist_id).await? {
            Some(a) => out.push(a),
            None => out.push(virtual_artist(&m, false)),
        }
    }
    Ok(out)
}

/// An album of the server, with the artist the library has or the
/// server's.
struct FoundAlbum {
    album: Album,
    releases: Vec<AlbumRelease>,
    artist: Artist,
}

async fn found_album(
    state: &AppState,
    album: RemoteAlbum,
    artists: &[RemoteMetadata],
) -> ApiResult<Option<FoundAlbum>> {
    let artist = match library_artist(state, &album.artist_foreign_id).await? {
        Some(a) => a,
        None => match artists
            .iter()
            .find(|m| m.foreign_artist_id == album.artist_foreign_id)
        {
            Some(m) => virtual_artist(m, false),
            None => return Ok(None),
        },
    };
    if let Some((b, releases)) = library_album(state, &album.foreign_album_id).await? {
        return Ok(Some(FoundAlbum {
            album: b,
            releases,
            artist,
        }));
    }
    if album.releases.is_empty() {
        return Ok(None);
    }
    let mut b = album_row(&album);
    b.artist_id = artist.id;
    Ok(Some(FoundAlbum {
        releases: release_rows(&album),
        album: b,
        artist,
    }))
}

/// `SearchForNewAlbum(term, null)`.
async fn search_albums(state: &AppState, term: &str) -> ApiResult<Vec<FoundAlbum>> {
    let metadata = state.commands()?.lidarr_metadata().await;
    if let Some(id) = mbid_query(term) {
        let Some(id) = id else { return Ok(Vec::new()) };
        if let Some((b, releases)) = library_album(state, &id).await? {
            let artist_id = b.artist_id;
            let artist = state.db().call(move |c| store::get_artist(c, artist_id)).await?;
            return Ok(artist
                .map(|artist| {
                    vec![FoundAlbum {
                        album: b,
                        releases,
                        artist,
                    }]
                })
                .unwrap_or_default());
        }
        let info = unarr_core::music::refresh::album_info(&metadata, &id)
            .await
            .map_err(metadata_unavailable)?;
        let Some(info) = info else { return Ok(Vec::new()) };
        // The album as `GetAlbumInfo` maps it, its releases empty or not.
        let artist = match library_artist(state, &info.album.artist_foreign_id).await? {
            Some(a) => a,
            None => match info
                .artists
                .iter()
                .find(|m| m.foreign_artist_id == info.album.artist_foreign_id)
            {
                Some(m) => virtual_artist(m, false),
                None => return Ok(Vec::new()),
            },
        };
        return Ok(vec![FoundAlbum {
            releases: release_rows(&info.album),
            album: album_row(&info.album),
            artist,
        }]);
    }
    let found = metadata
        .search("album", term, Some(""))
        .await
        .map_err(metadata_unavailable)?;
    let mut out = Vec::new();
    for r in found {
        let (album, artists) = unarr_core::music::remote::map_album_info(&r);
        if let Some(f) = found_album(state, album, &artists).await? {
            out.push(f);
        }
    }
    Ok(out)
}

fn term_of(uri: &Uri) -> String {
    Params::from_uri(uri).get("term").unwrap_or("").to_string()
}

/// `GET /artist/lookup?term=`.
pub async fn artist_lookup(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let term = term_of(&uri);
    let artists = search_artists(&state, &term).await?;
    let naming = naming(&state).await?;
    Ok(Json(
        artists
            .iter()
            .map(|a| lookup_artist(&state, a, &naming))
            .collect(),
    ))
}

/// `GET /album/lookup?term=`.
pub async fn album_lookup(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let term = term_of(&uri);
    let albums = search_albums(&state, &term).await?;
    let naming = naming(&state).await?;
    Ok(Json(
        albums
            .iter()
            .map(|f| lookup_album(&state, &f.album, &f.releases, &f.artist, &naming, false))
            .collect(),
    ))
}

/// `GET /search?term=`: artists and albums together, numbered.
pub async fn search(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let term = term_of(&uri);
    let naming = naming(&state).await?;
    let mut results: Vec<Value> = Vec::new();
    if mbid_query(&term).is_some() {
        // `SearchForNewEntity`: the artist, else an album with releases.
        let artists = search_artists(&state, &term).await.unwrap_or_default();
        if let Some(a) = artists.first() {
            results.push(json!({"foreignId": a.metadata.foreign_artist_id, "artist": lookup_artist(&state, a, &naming)}));
        } else if let Some(f) = search_albums(&state, &term)
            .await?
            .into_iter()
            .find(|f| !f.releases.is_empty())
        {
            results.push(json!({
                "foreignId": f.album.foreign_album_id,
                "album": lookup_album(&state, &f.album, &f.releases, &f.artist, &naming, true),
            }));
        }
    } else {
        let metadata = state.commands()?.lidarr_metadata().await;
        let found = metadata
            .search("all", &term, None)
            .await
            .map_err(metadata_unavailable)?;
        for r in found {
            if r["artist"].is_object() {
                let m = unarr_core::music::remote::map_metadata(&r["artist"]);
                let a = match library_artist(&state, &m.foreign_artist_id).await? {
                    Some(a) => a,
                    None => virtual_artist(&m, false),
                };
                results.push(json!({"foreignId": a.metadata.foreign_artist_id, "artist": lookup_artist(&state, &a, &naming)}));
            } else if r["album"].is_object() {
                let (album, artists) = unarr_core::music::remote::map_album_info(&r["album"]);
                if let Some(f) = found_album(&state, album, &artists).await? {
                    results.push(json!({
                        "foreignId": f.album.foreign_album_id,
                        "album": lookup_album(&state, &f.album, &f.releases, &f.artist, &naming, true),
                    }));
                }
            }
        }
    }
    for (i, r) in results.iter_mut().enumerate() {
        if let Some(o) = r.as_object_mut() {
            o.insert("id".into(), json!(i + 1));
        }
    }
    Ok(Json(results))
}

// --- validation

fn path_rule(property: &str, code: &str, message: String, path: &str) -> ValidationFailure {
    let mut f = rule(property, code, &message, json!(path));
    f.placeholders = vec![("path".into(), json!(path))];
    f
}

/// `ArtistController`'s path rules (`Path`, when set), the first that
/// fails: a valid path, not a root folder, no other artist's, not above
/// another artist's, not the recycling bin, not a system folder.
fn artist_path_failure(
    conn: &rusqlite::Connection,
    path: &str,
    own_id: i64,
) -> anyhow::Result<Option<ValidationFailure>> {
    let roots = unarr_core::store::catalog::list_root_folders(conn)?;
    if !path.starts_with('/') {
        return Ok(Some(path_rule(
            "Path",
            "PathValidator",
            format!("Invalid Path: '{path}'"),
            path,
        )));
    }
    if roots
        .iter()
        .any(|r| unarr_core::mediafiles::path_equals(&r.path, path))
    {
        return Ok(Some(path_rule(
            "Path",
            "RootFolderValidator",
            format!("Path '{path}' is already configured as a root folder"),
            path,
        )));
    }
    let paths = store::all_artist_paths(conn)?;
    if paths
        .iter()
        .any(|(id, p)| *id != own_id && unarr_core::mediafiles::path_equals(p, path))
    {
        return Ok(Some(path_rule(
            "Path",
            "ArtistPathValidator",
            format!("Path '{path}' is already configured for an existing artist"),
            path,
        )));
    }
    if paths
        .iter()
        .any(|(id, p)| *id != own_id && unarr_core::mediafiles::is_parent_path(path, p))
    {
        return Ok(Some(path_rule(
            "Path",
            "ArtistAncestorValidator",
            format!("Path '{path}' is an ancestor of an existing artist"),
            path,
        )));
    }
    let bin = unarr_core::store::config::config(conn, "recyclebin")?.unwrap_or_default();
    if !bin.trim().is_empty() {
        if let Some(relationship) = unarr_core::mediafiles::relationship_to(&bin, path) {
            let mut f = path_rule(
                "Path",
                "RecycleBinValidator",
                format!("Path '{path}' is {relationship} configured recycle bin folder"),
                path,
            );
            f.placeholders.push(("relationship".into(), json!(relationship)));
            return Ok(Some(f));
        }
    }
    if let Some((relationship, system)) =
        unarr_core::mediafiles::system_folder_of(unarr_core::Personality::Lidarr, path)
    {
        let mut f = path_rule(
            "Path",
            "SystemFolderValidator",
            format!("Path '{path}' is {relationship} system folder {system}"),
            path,
        );
        f.placeholders.push(("systemFolder".into(), json!(system)));
        f.placeholders.push(("relationship".into(), json!(relationship)));
        return Ok(Some(f));
    }
    Ok(None)
}

/// The two profiles' rules: `ValidId`, then that the profile exists.
fn profile_failures(conn: &rusqlite::Connection, body: &Value) -> anyhow::Result<Vec<ValidationFailure>> {
    let mut failures = Vec::new();
    let quality = body["qualityProfileId"].as_i64().unwrap_or(0);
    let metadata = body["metadataProfileId"].as_i64().unwrap_or(0);
    if quality <= 0 {
        failures.push(ValidationFailure::greater_than(
            "QualityProfileId",
            json!(quality),
            0,
        ));
    }
    if metadata <= 0 {
        failures.push(ValidationFailure::greater_than(
            "MetadataProfileId",
            json!(metadata),
            0,
        ));
    }
    if quality > 0
        && !unarr_core::store::catalog::list_quality_profiles(conn)?
            .iter()
            .any(|p| p.id == quality)
    {
        failures.push(rule(
            "QualityProfileId",
            "QualityProfileExistsValidator",
            "Quality Profile does not exist",
            json!(quality),
        ));
    }
    if metadata > 0
        && !store::list_metadata_profiles(conn)?
            .iter()
            .any(|p| p.id == metadata)
    {
        failures.push(rule(
            "MetadataProfileId",
            "MetadataProfileExistsValidator",
            "Metadata profile does not exist",
            json!(metadata),
        ));
    }
    Ok(failures)
}

/// `ArtistController`'s rules for a new artist (shared and post).
fn post_failures(conn: &rusqlite::Connection, body: &Value) -> anyhow::Result<Vec<ValidationFailure>> {
    let mut failures = profile_failures(conn, body)?;
    let path = body["path"].as_str().unwrap_or("");
    if !path.trim().is_empty() {
        failures.extend(artist_path_failure(conn, path, 0)?);
    }
    let root = body["rootFolderPath"].as_str().unwrap_or("");
    let null_path = |property: &str| {
        let mut f = ValidationFailure::rule(property, "PathValidator", "Invalid Path: '{path}'", Value::Null);
        f.attempted_value = None;
        f
    };
    if path.trim().is_empty() && root.trim().is_empty() {
        failures.push(null_path("Path"));
    }
    if path.trim().is_empty() {
        if root.trim().is_empty() {
            failures.push(null_path("RootFolderPath"));
        } else if !root.starts_with('/') {
            failures.push(path_rule(
                "RootFolderPath",
                "PathValidator",
                format!("Invalid Path: '{root}'"),
                root,
            ));
        } else {
            let roots = unarr_core::store::catalog::list_root_folders(conn)?;
            if !roots
                .iter()
                .any(|r| unarr_core::mediafiles::path_equals(&r.path, root))
            {
                failures.push(path_rule(
                    "RootFolderPath",
                    "RootFolderExistsValidator",
                    format!("Root folder '{root}' does not exist"),
                    root,
                ));
            }
        }
    }
    let name = body["artistName"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("ArtistName", json!(name)));
    }
    let foreign = body["foreignArtistId"].as_str().unwrap_or("");
    if foreign.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("ForeignArtistId", json!(foreign)));
    } else if store::find_artist(conn, foreign)?.is_some() {
        failures.push(rule(
            "ForeignArtistId",
            "ArtistExistsValidator",
            "This artist has already been added.",
            json!(foreign),
        ));
    }
    Ok(failures)
}

/// The add options as `AddArtistOptions` stores them.
fn add_options(v: &Value) -> Value {
    json!({
        "monitor": manage::monitor_type(v["monitor"].as_str().unwrap_or("all")),
        "albumsToMonitor": v["albumsToMonitor"].as_array().cloned().unwrap_or_default(),
        "monitored": v["monitored"].as_bool().unwrap_or(false),
        "searchForMissingAlbums": v["searchForMissingAlbums"].as_bool().unwrap_or(false),
    })
}

fn ints(v: &Value) -> Vec<i64> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_i64)
        .collect()
}

/// `AddArtistService.AddArtist`: the server's data, then the path and the
/// row; `ArtistAddedEvent` refreshes it (`do_refresh`). Returns its id.
async fn add_artist(state: &AppState, body: &Value, do_refresh: bool) -> ApiResult<i64> {
    let foreign = body["foreignArtistId"].as_str().unwrap_or("").to_string();
    let metadata_profile = body["metadataProfileId"].as_i64().unwrap_or(0);
    let metadata = state.commands()?.lidarr_metadata().await;
    let info = unarr_core::music::refresh::artist_info(state.db(), &metadata, &foreign, metadata_profile)
        .await
        .map_err(metadata_unavailable)?;
    let Some((remote, _)) = info else {
        let mut f = ValidationFailure::error("MusicbrainzId", "An artist with this ID was not found");
        f.attempted_value = Some(json!(foreign));
        return Err(ApiError::ValidationPlain(vec![f]));
    };
    let options = body.get("addOptions").filter(|o| o.is_object()).map(add_options);
    let monitored = body["monitored"].as_bool().unwrap_or(false)
        && options
            .as_ref()
            .is_none_or(|o| o["monitor"].as_str() != Some("none"));
    let new = NewArtist {
        path: body["path"].as_str().unwrap_or("").to_string(),
        monitored,
        monitor_new_items: manage::new_item_monitor(body["monitorNewItems"].as_str().unwrap_or("all")),
        quality_profile_id: body["qualityProfileId"].as_i64().unwrap_or(0),
        metadata_profile_id: metadata_profile,
        tags: ints(&body["tags"]),
        add_options: options,
    };
    let root = body["rootFolderPath"].as_str().unwrap_or("").to_string();
    let now = state.now();
    let id = state
        .db()
        .call(move |conn| {
            let mut new = new;
            if new.path.trim().is_empty() {
                new.path = manage::new_artist_path(conn, &root, &remote)?;
            }
            manage::insert_artist(conn, &remote, &new, now)
        })
        .await?;
    if do_refresh {
        push(
            state,
            CommandBody::RefreshArtist {
                artist_ids: vec![id],
                is_new_artist: true,
            },
            CommandTrigger::Unspecified,
        )
        .await?;
    }
    music_event(state, MusicImportEvent::ArtistUpdated { artist_id: id });
    Ok(id)
}

/// `POST /artist`.
pub async fn artist_create(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let b = body.clone();
    let failures = state.db().call(move |conn| post_failures(conn, &b)).await?;
    if !failures.is_empty() {
        return Err(ApiError::Validation(failures));
    }
    let id = add_artist(&state, &body, true).await?;
    let Json(out) = super::library::artist(State(state.clone()), Path(id)).await?;
    Ok(created(&state, "artist", id, out))
}

/// `PUT /artist/{id}[?moveFiles=]`: the edit, and `MoveArtistCommand` for
/// the path.
pub async fn artist_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    uri: Uri,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let move_files = Params::from_uri(&uri).bool("moveFiles", false);
    let id = body["id"].as_i64().filter(|i| *i > 0).unwrap_or(id);
    let b = body.clone();
    let failures = state
        .db()
        .call(move |conn| {
            let mut failures = Vec::new();
            let path = b["path"].as_str().unwrap_or("");
            if !path.trim().is_empty() {
                failures.extend(artist_path_failure(conn, path, id)?);
            }
            // `QualityProfileExistsValidator` and its twin, after `ValidId`.
            let quality = b["qualityProfileId"].as_i64().unwrap_or(0);
            let metadata = b["metadataProfileId"].as_i64().unwrap_or(0);
            let mut profiles = profile_failures(conn, &b)?;
            profiles.retain(|f| {
                (f.property_name == "QualityProfileId" && quality > 0)
                    || (f.property_name == "MetadataProfileId" && metadata > 0)
                    || f.error_code.as_deref() == Some("GreaterThanValidator")
            });
            failures.extend(profiles);
            if path.trim().is_empty() || !path.starts_with('/') {
                failures.push(path_rule(
                    "Path",
                    "PathValidator",
                    format!("Invalid Path: '{path}'"),
                    path,
                ));
            }
            Ok(failures)
        })
        .await?;
    if !failures.is_empty() {
        return Err(ApiError::Validation(failures));
    }
    let existing = state.db().call(move |c| store::get_artist(c, id)).await?;
    let Some(existing) = existing else {
        return Err(ApiError::ModelNotFound(format!(
            "Artist with ID {id} does not exist"
        )));
    };
    let destination = body["path"].as_str().unwrap_or("").to_string();
    push(
        &state,
        CommandBody::MoveArtist {
            artist_id: id,
            source_path: existing.path.clone(),
            destination_path: destination.clone(),
            move_files,
        },
        CommandTrigger::Manual,
    )
    .await?;
    let b = body.clone();
    state
        .db()
        .call(move |conn| {
            conn.execute(
                "UPDATE artists SET path = ?2, monitored = ?3, monitor_new_items = ?4, quality_profile_id = ?5,
                     metadata_profile_id = ?6, tags = ?7 WHERE id = ?1",
                rusqlite::params![
                    id,
                    destination,
                    b["monitored"].as_bool().unwrap_or(false),
                    manage::new_item_monitor(b["monitorNewItems"].as_str().unwrap_or("all")),
                    b["qualityProfileId"].as_i64().unwrap_or(0),
                    b["metadataProfileId"].as_i64().unwrap_or(0),
                    json!(ints(&b["tags"])).to_string(),
                ],
            )?;
            Ok(())
        })
        .await?;
    music_event(&state, MusicImportEvent::ArtistUpdated { artist_id: id });
    // `ArtistEditedService`: a new metadata profile changes which albums
    // the artist has, so it is refreshed (the editor's bulk update
    // publishes no such event).
    if body["metadataProfileId"].as_i64().unwrap_or(0) != existing.metadata_profile_id {
        push(
            &state,
            CommandBody::RefreshArtist {
                artist_ids: vec![id],
                is_new_artist: false,
            },
            CommandTrigger::Unspecified,
        )
        .await?;
    }
    let Json(out) = super::library::artist(State(state.clone()), Path(id)).await?;
    state
        .hub()
        .broadcast("artist", json!({"action": "updated", "resource": out}));
    Ok(accepted(out))
}

/// The handlers of a deletion outside the database: the files when asked,
/// the hub.
async fn after_deletion(state: &AppState, deleted: Deleted) {
    let config = state
        .db()
        .call(|c| unarr_core::store::config::MediaManagementConfig::load(c))
        .await;
    if let Ok(config) = config {
        let has_files = !deleted.folders.is_empty() || !deleted.files.is_empty();
        if has_files {
            let _ = tokio::task::spawn_blocking(move || {
                manage::remove_deleted_files(&config, &deleted);
                deleted
            })
            .await
            .map(|deleted| emit_deleted(state, &deleted));
            return;
        }
    }
    emit_deleted(state, &deleted);
}

fn emit_deleted(state: &AppState, deleted: &Deleted) {
    for id in &deleted.album_ids {
        music_event(state, MusicImportEvent::AlbumDeleted { album_id: *id });
    }
    for id in &deleted.artist_ids {
        music_event(state, MusicImportEvent::ArtistDeleted { artist_id: *id });
    }
    state.check_health_after(unarr_core::health::CheckSet::RootFolders);
}

/// The artists and their albums as they were before a deletion, for its
/// notifications.
async fn artists_before(state: &AppState, ids: Vec<i64>) -> Vec<(Artist, Vec<Album>)> {
    state
        .db()
        .call(move |conn| {
            let mut out = Vec::new();
            for id in ids {
                if let Some(artist) = store::get_artist(conn, id)? {
                    let albums = store::albums_of_metadata(conn, artist.metadata.id)?;
                    out.push((artist, albums));
                }
            }
            Ok(out)
        })
        .await
        .unwrap_or_default()
}

/// `NotificationService.Handle(ArtistsDeletedEvent)`, then what
/// `AlbumService.HandleAsync(ArtistsDeletedEvent)` raises: *On Album
/// Delete* for each album, its files not deleted whatever the request said.
/// The request does not wait for the albums, as the original's does not.
async fn notify_artists_deleted(state: &AppState, artists: Vec<(Artist, Vec<Album>)>, delete_files: bool) {
    let Ok(runtime) = state.commands() else { return };
    let Some(notifier) = runtime.music_notifier().cloned() else {
        return;
    };
    let now = state.now();
    for (artist, _) in &artists {
        notifier.on_artist_delete(artist, delete_files, now).await;
    }
    tokio::spawn(async move {
        for (artist, albums) in &artists {
            for album in albums {
                notifier.on_album_delete(album, artist, false, now).await;
            }
        }
    });
}

/// `DELETE /artist/{id}?deleteFiles=&addImportListExclusion=`.
pub async fn artist_delete(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    uri: Uri,
) -> ApiResult<Response> {
    let p = Params::from_uri(&uri);
    let (delete_files, exclusion) = (
        p.bool("deleteFiles", false),
        p.bool("addImportListExclusion", false),
    );
    let before = artists_before(&state, vec![id]).await;
    let deleted = state
        .db()
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut deleted = Deleted::default();
            let found = manage::delete_artist(&tx, id, delete_files, exclusion, &mut deleted)?;
            deleted.note_remaining(&tx)?;
            tx.commit()?;
            Ok(found.then_some(deleted))
        })
        .await?;
    let Some(deleted) = deleted else {
        return Err(ApiError::ModelNotFound(format!(
            "Artist with ID {id} does not exist"
        )));
    };
    after_deletion(&state, deleted).await;
    notify_artists_deleted(&state, before, delete_files).await;
    Ok(StatusCode::OK.into_response())
}

/// `PUT /artist/editor`: the fields sent, for each artist; a new root
/// folder moves them (`BulkMoveArtistCommand`).
pub async fn artist_editor(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let b = body.clone();
    let failures = state
        .db()
        .call(move |conn| {
            let mut failures = Vec::new();
            if let Some(q) = b["qualityProfileId"].as_i64() {
                if !unarr_core::store::catalog::list_quality_profiles(conn)?
                    .iter()
                    .any(|p| p.id == q)
                {
                    failures.push(rule(
                        "QualityProfileId",
                        "QualityProfileExistsValidator",
                        "Quality Profile does not exist",
                        json!(q),
                    ));
                }
            }
            if let Some(m) = b["metadataProfileId"].as_i64() {
                if !store::list_metadata_profiles(conn)?.iter().any(|p| p.id == m) {
                    failures.push(rule(
                        "MetadataProfileId",
                        "MetadataProfileExistsValidator",
                        "Metadata profile does not exist",
                        json!(m),
                    ));
                }
            }
            Ok(failures)
        })
        .await?;
    if !failures.is_empty() {
        return Err(ApiError::Validation(failures));
    }
    let ids = ints(&body["artistIds"]);
    let b = body.clone();
    let moves = state
        .db()
        .call(move |conn| {
            let mut moves = Vec::new();
            let root = b["rootFolderPath"].as_str().filter(|r| !r.trim().is_empty());
            for id in &ids {
                let Some(a) = store::get_artist(conn, *id)? else {
                    continue;
                };
                if let Some(v) = b["monitored"].as_bool() {
                    conn.execute(
                        "UPDATE artists SET monitored = ?2 WHERE id = ?1",
                        rusqlite::params![id, v],
                    )?;
                }
                if let Some(v) = b["monitorNewItems"].as_str() {
                    conn.execute(
                        "UPDATE artists SET monitor_new_items = ?2 WHERE id = ?1",
                        rusqlite::params![id, manage::new_item_monitor(v)],
                    )?;
                }
                if let Some(v) = b["qualityProfileId"].as_i64() {
                    conn.execute(
                        "UPDATE artists SET quality_profile_id = ?2 WHERE id = ?1",
                        rusqlite::params![id, v],
                    )?;
                }
                if let Some(v) = b["metadataProfileId"].as_i64() {
                    conn.execute(
                        "UPDATE artists SET metadata_profile_id = ?2 WHERE id = ?1",
                        rusqlite::params![id, v],
                    )?;
                }
                if let Some(root) = root {
                    let naming = store::naming(conn)?;
                    let folder = unarr_core::music::naming::artist_folder(
                        &a.metadata.name,
                        a.metadata.genres.get(0).and_then(Value::as_str),
                        &a.metadata.foreign_artist_id,
                        a.metadata.disambiguation.as_deref(),
                        &naming,
                    );
                    let path = format!("{}/{folder}", root.trim_end_matches('/'));
                    conn.execute(
                        "UPDATE artists SET path = ?2 WHERE id = ?1",
                        rusqlite::params![id, path],
                    )?;
                    moves.push((*id, a.path.clone()));
                }
                if b["tags"].is_array() {
                    let sent = ints(&b["tags"]);
                    let mut tags = a.tags.clone();
                    match b["applyTags"]
                        .as_str()
                        .unwrap_or("add")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "remove" => tags.retain(|t| !sent.contains(t)),
                        "replace" => tags = sent,
                        _ => {
                            for t in sent {
                                if !tags.contains(&t) {
                                    tags.push(t);
                                }
                            }
                        }
                    }
                    conn.execute(
                        "UPDATE artists SET tags = ?2 WHERE id = ?1",
                        rusqlite::params![id, json!(tags).to_string()],
                    )?;
                }
            }
            Ok(moves)
        })
        .await?;
    if !moves.is_empty() {
        push(
            &state,
            CommandBody::BulkMoveArtist {
                destination_root_folder: body["rootFolderPath"].as_str().unwrap_or("").to_string(),
                artists: moves,
                move_files: body["moveFiles"].as_bool().unwrap_or(false),
            },
            CommandTrigger::Manual,
        )
        .await?;
    }
    let mut out = Vec::new();
    for id in ints(&body["artistIds"]) {
        // `UpdateArtists` raises no event the UI hears; the resources have
        // no statistics nor root folder.
        if let Ok(Json(mut a)) = super::library::artist(State(state.clone()), Path(id)).await {
            if let Some(o) = a.as_object_mut() {
                o.remove("statistics");
                o.remove("rootFolderPath");
            }
            out.push(a);
        }
    }
    Ok(accepted(Value::Array(out)))
}

/// `DELETE /artist/editor`.
pub async fn artist_editor_delete(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let ids = ints(&body["artistIds"]);
    let delete_files = body["deleteFiles"].as_bool().unwrap_or(false);
    let exclusion = body["addImportListExclusion"].as_bool().unwrap_or(false);
    let before = artists_before(&state, ids.clone()).await;
    let deleted = state
        .db()
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut deleted = Deleted::default();
            for id in ids {
                manage::delete_artist(&tx, id, delete_files, exclusion, &mut deleted)?;
            }
            deleted.note_remaining(&tx)?;
            tx.commit()?;
            Ok(deleted)
        })
        .await?;
    after_deletion(&state, deleted).await;
    notify_artists_deleted(&state, before, delete_files).await;
    Ok(Json(json!({})).into_response())
}

// --- albums

/// `POST /album`: `AddAlbumService.AddAlbum`, the artist added unrefreshed
/// when the library does not have it, then `AlbumAddedEvent`.
pub async fn album_create(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let foreign = body["foreignAlbumId"].as_str().unwrap_or("").to_string();
    let metadata = state.commands()?.lidarr_metadata().await;
    let info = unarr_core::music::refresh::album_info(&metadata, &foreign)
        .await
        .map_err(metadata_unavailable)?;
    let Some(info) = info else {
        let mut f = ValidationFailure::error("MusicbrainzId", "An album with this ID was not found");
        f.attempted_value = Some(json!(foreign));
        return Err(ApiError::ValidationPlain(vec![f]));
    };
    let artist_foreign = info.album.artist_foreign_id.clone();
    let artist = match library_artist(&state, &artist_foreign).await? {
        Some(a) => a,
        None => {
            let mut artist_body = body["artist"].clone();
            if let Some(o) = artist_body.as_object_mut() {
                o.insert("foreignArtistId".into(), json!(artist_foreign));
            }
            let id = add_artist(&state, &artist_body, false).await?;
            state
                .db()
                .call(move |c| store::get_artist(c, id))
                .await?
                .ok_or_else(|| ApiError::ModelNotFound(format!("Artist with ID {id} does not exist")))?
        }
    };
    let search = body["addOptions"]["searchForNewAlbum"].as_bool().unwrap_or(false)
        && !body["artist"]["addOptions"]["searchForMissingAlbums"]
            .as_bool()
            .unwrap_or(false);
    let (album, metadata_id) = (info.album, artist.metadata.id);
    let monitored = body["monitored"].as_bool().unwrap_or(false);
    let any_release_ok = body["anyReleaseOk"].as_bool().unwrap_or(true);
    // `AlbumResource.ToModel`: the profile the resource carries.
    let profile = body["profileId"].as_i64().unwrap_or(0);
    let now = state.now();
    let id = state
        .db()
        .call(move |conn| {
            manage::insert_album(
                conn,
                &album,
                metadata_id,
                profile,
                monitored,
                any_release_ok,
                search,
                now,
            )
        })
        .await?;
    // `AlbumAddedHandler`: the artist refreshed when due, else the album.
    let artist_id = artist.id;
    let now = state.now();
    let due = state
        .db()
        .call(move |c| unarr_core::music::refresh::artist_should_refresh(c, artist_id, now))
        .await?;
    let command = if due {
        CommandBody::RefreshArtist {
            artist_ids: vec![artist_id],
            is_new_artist: false,
        }
    } else {
        CommandBody::RefreshAlbum {
            album_id: Some(id),
            is_new_album: true,
        }
    };
    push(&state, command, CommandTrigger::Unspecified).await?;
    let Json(out) = super::library::album(State(state.clone()), Path(id)).await?;
    Ok(created(&state, "album", id, out))
}

/// `PUT /album/{id}`: what the edit form sends (monitored, any release,
/// the monitored release).
pub async fn album_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let id = body["id"].as_i64().filter(|i| *i > 0).unwrap_or(id);
    let b = body.clone();
    let found = state.db().call(move |conn| save_album_edit(conn, id, &b)).await?;
    let Some((artist_id, rescan)) = found else {
        return Err(ApiError::ModelNotFound(format!(
            "Album with ID {id} does not exist"
        )));
    };
    if let Some(path) = rescan {
        push(
            &state,
            CommandBody::RescanFolders {
                folders: Some(vec![path]),
                filter: "matched".into(),
                add_new_artists: false,
                artist_ids: None,
            },
            CommandTrigger::Unspecified,
        )
        .await?;
    }
    music_event(&state, MusicImportEvent::AlbumUpdated { album_id: id });
    if artist_id > 0 {
        music_event(&state, MusicImportEvent::ArtistUpdated { artist_id });
    }
    let Json(out) = super::library::album(State(state.clone()), Path(id)).await?;
    Ok(accepted(out))
}

/// What `PUT /album/{id}` saves, and the rematch `AlbumEditedService`
/// makes of it: the album's artist, and the artist's folder to rescan when
/// the tracks were unlinked. `None` when the album does not exist.
fn save_album_edit(
    conn: &rusqlite::Connection,
    id: i64,
    b: &Value,
) -> anyhow::Result<Option<(i64, Option<String>)>> {
    let Some(album) = store::get_album(conn, id)? else {
        return Ok(None);
    };
    let old_monitored: std::collections::BTreeSet<i64> = conn
        .prepare("SELECT id FROM album_releases WHERE album_id = ?1 AND monitored = 1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let old_any_release_ok: bool =
        conn.query_row("SELECT any_release_ok FROM albums WHERE id = ?1", [id], |r| {
            r.get(0)
        })?;
    conn.execute(
        "UPDATE albums SET monitored = ?2, any_release_ok = ?3, profile_id = coalesce(?4, profile_id)
          WHERE id = ?1",
        rusqlite::params![
            id,
            b["monitored"].as_bool().unwrap_or(false),
            b["anyReleaseOk"].as_bool().unwrap_or(false),
            b["profileId"].as_i64(),
        ],
    )?;
    // `AlbumService.UpdateAlbum`: the release the resource marks
    // monitored becomes the album's.
    let monitored: Vec<i64> = b["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["monitored"].as_bool() == Some(true))
        .filter_map(|r| r["id"].as_i64())
        .collect();
    if monitored.len() == 1 {
        conn.execute(
            "UPDATE album_releases SET monitored = (id = ?2) WHERE album_id = ?1",
            rusqlite::params![id, monitored[0]],
        )?;
    }
    // `AlbumEditedService`: another monitored release, or any
    // release allowed where it was not, unlinks the album's track
    // files and rescans the artist's folder to match them again.
    // Only when the resource lists its releases, as the original
    // needs them loaded on both sides. Its `GetTracksByAlbum` reads
    // the tracks of the monitored release before the controller
    // saves the new choice: those of the release monitored until
    // now. The other releases' links stay.
    let new_monitored: std::collections::BTreeSet<i64> = monitored.iter().copied().collect();
    let any_release_ok = b["anyReleaseOk"].as_bool().unwrap_or(false);
    let rematch = b["releases"].is_array()
        && (new_monitored != old_monitored || (!old_any_release_ok && any_release_ok));
    if rematch {
        let mut unlink = conn.prepare("UPDATE tracks SET track_file_id = 0 WHERE album_release_id = ?1")?;
        for release in &old_monitored {
            unlink.execute([release])?;
        }
    }
    let path = rematch
        .then(|| store::get_artist(conn, album.artist_id))
        .transpose()?
        .flatten()
        .map(|a| a.path);
    Ok(Some((album.artist_id, path)))
}

/// `PUT /album/monitor`: the albums named (un)monitored; the albums as
/// they now read.
pub async fn album_monitor(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let ids = ints(&body["albumIds"]);
    let monitored = body["monitored"].as_bool().unwrap_or(false);
    let ids2 = ids.clone();
    let artists = state
        .db()
        .call(move |conn| {
            manage::set_albums_monitored(conn, &ids2, monitored)?;
            let mut artists = Vec::new();
            for id in &ids2 {
                if let Some(a) = store::get_album(conn, *id)? {
                    if a.artist_id > 0 && !artists.contains(&a.artist_id) {
                        artists.push(a.artist_id);
                    }
                }
            }
            Ok(artists)
        })
        .await?;
    for id in &ids {
        music_event(&state, MusicImportEvent::AlbumUpdated { album_id: *id });
    }
    for artist_id in artists {
        music_event(&state, MusicImportEvent::ArtistUpdated { artist_id });
    }
    let mut out = Vec::new();
    for id in ids {
        if let Ok(Json(a)) = super::library::album(State(state.clone()), Path(id)).await {
            out.push(a);
        }
    }
    Ok(accepted(Value::Array(out)))
}

/// `DELETE /album/{id}?deleteFiles=&addImportListExclusion=`.
pub async fn album_delete(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    uri: Uri,
) -> ApiResult<Response> {
    let p = Params::from_uri(&uri);
    let (delete_files, exclusion) = (
        p.bool("deleteFiles", false),
        p.bool("addImportListExclusion", false),
    );
    let album_before = state
        .db()
        .call(move |conn| {
            let Some(album) = store::get_album(conn, id)? else {
                return Ok(None);
            };
            Ok(store::get_artist(conn, album.artist_id)?.map(|a| (album, a)))
        })
        .await?;
    let outcome = state
        .db()
        .call(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let mut deleted = Deleted::default();
            let artist = manage::delete_album(&tx, id, delete_files, exclusion, &mut deleted)?;
            tx.commit()?;
            Ok(artist.map(|a| (a, deleted)))
        })
        .await?;
    let Some((artist_id, deleted)) = outcome else {
        return Err(ApiError::ModelNotFound(format!(
            "Album with ID {id} does not exist"
        )));
    };
    after_deletion(&state, deleted).await;
    // `NotificationService.Handle(AlbumDeletedEvent)`.
    if let (Some((album, artist)), Ok(runtime)) = (album_before, state.commands()) {
        if let Some(notifier) = runtime.music_notifier() {
            notifier
                .on_album_delete(&album, &artist, delete_files, state.now())
                .await;
        }
    }
    if artist_id > 0 {
        music_event(&state, MusicImportEvent::ArtistUpdated { artist_id });
    }
    Ok(StatusCode::OK.into_response())
}

/// `POST /albumstudio`: each artist's monitoring, then its albums'
/// (`AlbumMonitoredService`).
pub async fn album_studio(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    let b = body.clone();
    let now = state.now();
    let artists = state
        .db()
        .call(move |conn| {
            let mut touched = Vec::new();
            let options = &b["monitoringOptions"];
            for a in b["artist"].as_array().into_iter().flatten() {
                let Some(id) = a["id"].as_i64() else { continue };
                if store::get_artist(conn, id)?.is_none() {
                    continue;
                }
                if let Some(m) = a["monitored"].as_bool() {
                    conn.execute(
                        "UPDATE artists SET monitored = ?2 WHERE id = ?1",
                        rusqlite::params![id, m],
                    )?;
                }
                if let Some(n) = b["monitorNewItems"].as_str() {
                    conn.execute(
                        "UPDATE artists SET monitor_new_items = ?2 WHERE id = ?1",
                        rusqlite::params![id, manage::new_item_monitor(n)],
                    )?;
                }
                // `AlbumMonitoredService.SetAlbumMonitoredStatus` with the
                // options, when there are any.
                if options.is_object() {
                    let to_monitor: Vec<String> = options["albumsToMonitor"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect();
                    let monitor = manage::monitor_type(options["monitor"].as_str().unwrap_or("unknown"));
                    if monitor != "unknown" || !to_monitor.is_empty() {
                        manage::set_album_monitored_status(conn, id, monitor, &to_monitor, now)?;
                    }
                }
                touched.push(id);
            }
            Ok(touched)
        })
        .await?;
    for artist_id in artists {
        music_event(&state, MusicImportEvent::ArtistUpdated { artist_id });
    }
    Ok(accepted(json!({})))
}

// --- track files

/// One track file deleted by hand, off the runtime's threads; its event
/// told to the hub.
async fn delete_track_file(state: &AppState, id: i64) -> ApiResult<bool> {
    let config = state
        .db()
        .call(|c| unarr_core::store::config::MediaManagementConfig::load(c))
        .await?;
    let (db, now) = (state.db().clone(), state.now());
    let outcome =
        tokio::task::spawn_blocking(move || manage::delete_track_file_by_hand(&db, &config, id, now))
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))??;
    match outcome {
        None => Ok(false),
        Some(Err(refused)) => Err(match refused.status {
            500 => ApiError::ServerMessage(refused.message),
            s => ApiError::ClientMessage(
                StatusCode::from_u16(s).unwrap_or(StatusCode::CONFLICT),
                refused.message,
            ),
        }),
        Some(Ok(event)) => {
            music_event(state, event);
            Ok(true)
        }
    }
}

/// `DELETE /trackfile/{id}`.
pub async fn track_file_delete(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Response> {
    if !delete_track_file(&state, id).await? {
        return Err(ApiError::ModelNotFound(format!(
            "TrackFile with ID {id} does not exist"
        )));
    }
    Ok(StatusCode::OK.into_response())
}

/// `DELETE /trackfile/bulk`: the files named, all of them there or none
/// deleted (`BasicRepository.Get(ids)`), in the database's order.
pub async fn track_file_bulk_delete(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let ids = ints(&body["trackFileIds"]);
    let wanted = ids.len();
    let found: Vec<i64> = state
        .db()
        .call(move |conn| {
            let mut found = Vec::new();
            let mut stmt = conn.prepare("SELECT id FROM track_files WHERE id = ?1")?;
            for id in &ids {
                if let Some(id) =
                    rusqlite::OptionalExtension::optional(stmt.query_row([id], |r| r.get::<_, i64>(0)))?
                {
                    if !found.contains(&id) {
                        found.push(id);
                    }
                }
            }
            found.sort_unstable();
            Ok(found)
        })
        .await?;
    if found.len() != wanted {
        return Err(ApiError::ServerException {
            message: format!(
                "Expected query to return {wanted} rows but returned {}",
                found.len()
            ),
            exception: "System.ApplicationException".into(),
        });
    }
    for id in found {
        delete_track_file(&state, id).await?;
    }
    Ok(Json(json!({})).into_response())
}

/// The quality a track file editor sends, as `track_files.quality`
/// stores it: the quality's id and the revision.
fn stored_quality(q: &Value) -> Option<Value> {
    let id = q.get("quality")?.get("id")?.as_i64()?;
    let r = q.get("revision").cloned().unwrap_or(Value::Null);
    Some(json!({
        "quality": id,
        "revision": {
            "version": r.get("version").and_then(Value::as_i64).unwrap_or(1),
            "real": r.get("real").and_then(Value::as_i64).unwrap_or(0),
            "isRepack": r.get("isRepack").and_then(Value::as_bool).unwrap_or(false),
        },
    }))
}

/// One file's edit: the quality, the release group when sent. The scene
/// name is never taken: Lidarr's `SceneChecker.IsSceneTitle` needs a
/// release group `ParseMusicTitle` never sets, so it is always false.
fn edit_track_file(
    conn: &rusqlite::Connection,
    id: i64,
    quality: Option<&Value>,
    release_group: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(q) = quality {
        conn.execute(
            "UPDATE track_files SET quality = ?2 WHERE id = ?1",
            rusqlite::params![id, q.to_string()],
        )?;
    }
    if let Some(g) = release_group {
        conn.execute(
            "UPDATE track_files SET release_group = ?2 WHERE id = ?1",
            rusqlite::params![id, g],
        )?;
    }
    Ok(())
}

/// `PUT /trackfile/{id}` (and `PUT /trackfile` with the id in the body):
/// `SetQuality(resource)`, the quality always replaced, answered 202
/// with the file as `GET /trackfile/{id}` shows it.
pub async fn track_file_update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let quality = body.get("quality").and_then(stored_quality);
    let group = body
        .get("releaseGroup")
        .and_then(Value::as_str)
        .map(str::to_string);
    let found = state
        .db()
        .call(move |conn| {
            if store::get_track_file(conn, id)?.is_none() {
                return Ok(false);
            }
            // `trackFile.Quality = resource.Quality`: a missing one is null.
            let quality = quality.unwrap_or(Value::Null);
            edit_track_file(conn, id, Some(&quality), group.as_deref())?;
            Ok(true)
        })
        .await?;
    if !found {
        return Err(ApiError::ModelNotFound(format!(
            "TrackFile with ID {id} does not exist"
        )));
    }
    let Json(resource) = super::library::track_file(State(state), Path(id)).await?;
    Ok(accepted(resource))
}

/// `PUT /trackfile/editor`: `{trackFileIds, quality, sceneName,
/// releaseGroup}` applied to each file found, answered 202 with the files
/// as resources, in the first file's artist's context.
pub async fn track_file_editor(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Response> {
    let ids: Vec<i64> = body
        .get("trackFileIds")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let quality = body.get("quality").and_then(stored_quality);
    let group = body
        .get("releaseGroup")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (files, artists, profiles) = state
        .db()
        .call(move |conn| {
            // `MediaFileService.Get(ids)` fails the whole request when one
            // is missing, before anything is written.
            let mut found = 0;
            for id in &ids {
                found += usize::from(store::get_track_file(conn, *id)?.is_some());
            }
            if found != ids.len() {
                anyhow::bail!("Expected query to return {} rows but returned {found}", ids.len());
            }
            let tx = conn.transaction()?;
            let mut files = Vec::new();
            for id in &ids {
                edit_track_file(&tx, *id, quality.as_ref(), group.as_deref())?;
                files.extend(store::get_track_file(&tx, *id)?);
            }
            tx.commit()?;
            let album_ids: Vec<i64> = files.iter().map(|f| f.album_id).collect();
            let artists = super::library::album_artists(conn, &album_ids)?;
            let profiles = unarr_core::store::catalog::list_quality_profiles(conn)?;
            Ok((files, artists, profiles))
        })
        .await?;
    let artist = files.first().and_then(|f| artists.get(&f.album_id)).copied();
    let out: Vec<Value> = files
        .iter()
        .map(|f| {
            let context = artist
                .map(|(aid, profile)| (aid, super::library::below_cutoff(&profiles, profile, &f.quality)));
            res::track_file_resource(f, context)
        })
        .collect();
    Ok(accepted(Value::Array(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_mbid_query_names_a_guid_or_nothing() {
        assert_eq!(
            mbid_query("lidarr:FF3E88B3-7354-4f30-967c-1a61ebc8c642"),
            Some(Some("ff3e88b3-7354-4f30-967c-1a61ebc8c642".into()))
        );
        assert_eq!(mbid_query("lidarr:not-an-id"), Some(None));
        assert_eq!(mbid_query("the la's"), None);
    }
    /// The fixture's library, in memory.
    fn fixture_db() -> unarr_core::Db {
        let db = unarr_core::Db::open_in_memory_for(unarr_core::Personality::Lidarr).unwrap();
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/lidarr/lidarr.db");
        unarr_import::lidarr::import(&fixture, &db).unwrap();
        db
    }

    /// `AlbumEditedService`: monitoring another release unlinks the tracks
    /// of the release monitored until then, and only those, and asks for
    /// the artist's folder to be rescanned.
    #[test]
    fn an_album_edit_unlinks_only_the_release_monitored_until_then() {
        let db = fixture_db();
        db.call_blocking(|conn| {
            // An album with three releases or more, its tracks on every
            // release linked to a file.
            let album: i64 = conn.query_row(
                "SELECT album_id FROM album_releases GROUP BY album_id HAVING COUNT(*) >= 3 ORDER BY album_id LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            let releases: Vec<i64> = conn
                .prepare("SELECT id FROM album_releases WHERE album_id = ?1 ORDER BY id")?
                .query_map([album], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let (old, new, other) = (releases[0], releases[1], releases[2]);
            conn.execute("UPDATE album_releases SET monitored = (id = ?1) WHERE album_id = ?2", [old, album])?;
            conn.execute(
                "INSERT INTO track_files (album_id, path, size, date_added, modified, quality)
                 VALUES (?1, '/music/linked.flac', 1, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', '{}')",
                [album],
            )?;
            let file = conn.last_insert_rowid();
            conn.execute(
                "UPDATE tracks SET track_file_id = ?1
                  WHERE album_release_id IN (SELECT id FROM album_releases WHERE album_id = ?2)",
                [file, album],
            )?;
            let linked = |release: i64| -> rusqlite::Result<i64> {
                conn.query_row(
                    "SELECT COUNT(*) FROM tracks WHERE album_release_id = ?1 AND track_file_id != 0",
                    [release],
                    |r| r.get(0),
                )
            };
            let (old_linked, new_linked, other_linked) = (linked(old)?, linked(new)?, linked(other)?);
            assert!(old_linked > 0 && new_linked > 0 && other_linked > 0);

            let body = serde_json::json!({
                "id": album,
                "monitored": true,
                "anyReleaseOk": false,
                "releases": releases.iter().map(|r| serde_json::json!({"id": r, "monitored": *r == new})).collect::<Vec<_>>(),
            });
            let (_, rescan) = save_album_edit(conn, album, &body)?.unwrap();
            assert!(rescan.is_some(), "the artist's folder is rescanned");
            assert_eq!(linked(old)?, 0, "the release monitored until then is unlinked");
            assert_eq!(linked(new)?, new_linked, "the release monitored now keeps its links");
            assert_eq!(linked(other)?, other_linked, "a release never monitored keeps its links");

            // The same release again: nothing changes, nothing is rescanned.
            let (_, rescan) = save_album_edit(conn, album, &body)?.unwrap();
            assert!(rescan.is_none());
            assert_eq!(linked(new)?, new_linked);
            Ok(())
        })
        .unwrap();
    }
}
