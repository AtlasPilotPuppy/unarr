//! Lidarr's `/api/v1/release`: an interactive search for an album or an
//! artist, the RSS feed as a list, the grab of a listed release
//! (`ReleaseController`) and a release pushed by another application
//! (`ReleasePushController`).

use axum::extract::State;
use axum::http::Uri;
use axum::Json;
use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};
use unarr_core::indexers::rss::ReleaseInfo;
use unarr_core::model::{Protocol, ProviderKind};
use unarr_core::music::decision::{parse_protocol, protocol_name, MusicDecision};
use unarr_core::music::search::MusicSearchError;
use unarr_core::validation::ValidationFailure;

use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::routes::release::grab_error;
use crate::state::AppState;

/// A quality model as the resources show it.
pub fn quality_resource(q: &unarr_core::model::QualityModel) -> Value {
    json!({
        "quality": unarr_core::music::quality::resource(q.quality_id),
        "revision": {"version": q.version, "real": q.real, "isRepack": q.is_repack},
    })
}

/// `GET /release?albumId=` | `?artistId=` | nothing (RSS).
pub async fn list(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let params = Params::from_uri(&uri);
    let now = state.now();
    let search = state.music_search();
    let failed = |what: &str, e: MusicSearchError| {
        if let MusicSearchError::Other(e) = &e {
            tracing::error!(error = %e, "{what} search failed");
        }
        ApiError::ServerMessage(e.to_string())
    };
    let decisions = if let Some(album_id) = params.i64("albumId") {
        search
            .album_search(album_id, true, true, now)
            .await
            .map_err(|e| failed("Album", e))?
    } else if let Some(artist_id) = params.i64("artistId") {
        search
            .artist_search(artist_id, true, true, now)
            .await
            .map_err(|e| failed("Artist", e))?
    } else {
        let releases = search.fetch_recent(now).await?;
        search.decide_rss(releases, false, now).await?
    };
    let prioritized = search.prioritize(decisions, now).await?;
    Ok(Json(map_decisions(&state, prioritized, now)))
}

/// `MapDecisions`: resources in order, cached for a later grab.
pub fn map_decisions(state: &AppState, decisions: Vec<MusicDecision>, now: DateTime<Utc>) -> Vec<Value> {
    decisions
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let resource = release_resource(&d, i as i64, now);
            let key = format!("{}_{}", d.remote.release.indexer_id, d.remote.release.guid);
            state.cache_music_release(key, d.remote);
            resource
        })
        .collect()
}

/// `ReleaseResource` as `ToResource` and `MapDecision` fill it, nulls
/// left out.
pub fn release_resource(decision: &MusicDecision, release_weight: i64, now: DateTime<Utc>) -> Value {
    let remote = &decision.remote;
    let release = &remote.release;
    let mut m = Map::new();
    let mut set = |key: &str, value: Value| {
        if !value.is_null() {
            m.insert(key.to_string(), value);
        }
    };
    let age = now - release.publish_date;
    set("guid", json!(release.guid));
    let quality = remote.quality();
    set("quality", quality_resource(&quality));
    set(
        "qualityWeight",
        json!(
            unarr_core::music::quality::default_profile_index(quality.quality_id) * 100
                + quality.real * 10
                + quality.version
        ),
    );
    set("age", json!(age.num_days()));
    set("ageHours", json!(age.num_milliseconds() as f64 / 3_600_000.0));
    set("ageMinutes", json!(age.num_milliseconds() as f64 / 60_000.0));
    set("size", json!(release.size));
    set("indexerId", json!(release.indexer_id));
    set("indexer", json!(release.indexer));
    if let Some(parsed) = &remote.parsed {
        set("releaseGroup", json!(parsed.release_group));
        set("releaseHash", json!(parsed.release_hash));
    }
    set("title", json!(release.title));
    set(
        "discography",
        json!(remote.parsed.as_ref().is_some_and(|p| p.discography)),
    );
    set("sceneSource", json!(false));
    if let Some(parsed) = &remote.parsed {
        set("artistName", json!(parsed.artist_name));
        set("albumTitle", json!(parsed.album_title));
    }
    set("approved", json!(decision.approved()));
    set("temporarilyRejected", json!(decision.temporarily_rejected()));
    set("rejected", json!(decision.rejected()));
    set(
        "rejections",
        json!(decision
            .rejections
            .iter()
            .map(|r| r.message.as_str())
            .collect::<Vec<_>>()),
    );
    set(
        "publishDate",
        json!(unarr_core::time::format_utc(release.publish_date)),
    );
    set("commentUrl", json!(release.comment_url));
    set("downloadUrl", json!(release.download_url));
    set("infoUrl", json!(release.info_url));
    set("downloadAllowed", json!(remote.download_allowed));
    set("releaseWeight", json!(release_weight));
    set("customFormats", json!([]));
    set("customFormatScore", json!(remote.custom_format_score));
    // A pushed release is a plain `ReleaseInfo` (`ReleaseResource.ToModel`),
    // whatever its protocol: none of `TorrentInfo`'s fields.
    if release.protocol == Protocol::Torrent && !release.guid.starts_with("PUSH-") {
        set("magnetUrl", json!(release.magnet_url.clone().unwrap_or_default()));
        set("infoHash", json!(release.info_hash));
        set("seeders", json!(release.seeders));
        set(
            "leechers",
            json!(match (release.peers, release.seeders) {
                (Some(peers), Some(seeders)) => Some(peers - seeders),
                _ => None,
            }),
        );
    }
    set("protocol", json!(protocol_name(release.protocol)));
    set("indexerFlags", json!(release.indexer_flags));
    Value::Object(m)
}

/// The resource a grab echoes: what was posted, as a `ReleaseResource`
/// with its defaults.
fn echo(body: &Value) -> Value {
    let mut m = Map::new();
    let mut set = |key: &str, value: Value| {
        if !value.is_null() {
            m.insert(key.to_string(), value);
        }
    };
    for (key, default) in [
        ("guid", Value::Null),
        ("quality", Value::Null),
        ("qualityWeight", json!(0)),
        ("age", json!(0)),
        ("ageHours", json!(0)),
        ("ageMinutes", json!(0)),
        ("size", json!(0)),
        ("indexerId", json!(0)),
        ("indexer", Value::Null),
        ("releaseGroup", Value::Null),
        ("releaseHash", Value::Null),
        ("title", Value::Null),
        ("discography", json!(false)),
        ("sceneSource", json!(false)),
        ("artistName", Value::Null),
        ("albumTitle", Value::Null),
        ("approved", json!(false)),
        ("temporarilyRejected", json!(false)),
        ("rejected", json!(false)),
        ("publishDate", json!("0001-01-01T00:00:00Z")),
        ("downloadUrl", Value::Null),
        ("downloadAllowed", json!(false)),
        ("releaseWeight", json!(0)),
        ("customFormatScore", json!(0)),
        ("indexerFlags", json!(0)),
        ("artistId", Value::Null),
        ("albumId", Value::Null),
        ("downloadClientId", Value::Null),
    ] {
        let value = body.get(key).cloned().filter(|v| !v.is_null()).unwrap_or(default);
        set(key, value);
    }
    Value::Object(m)
}

/// `POST /release`: a release a search listed, sent to a download client.
pub async fn grab(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let mut failures = Vec::new();
    let indexer_id = body["indexerId"].as_i64().unwrap_or(0);
    if indexer_id <= 0 {
        failures.push(ValidationFailure::greater_than("IndexerId", json!(indexer_id), 0));
    }
    let guid = body["guid"].as_str().unwrap_or("");
    if guid.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("Guid", body["guid"].clone()));
    }
    if !failures.is_empty() {
        return Err(ApiError::Validation(failures));
    }
    let Some(mut remote) = state.cached_music_release(&format!("{indexer_id}_{guid}")) else {
        return Err(ApiError::NotFoundMessage(
            "Couldn't find requested release in cache, try searching again".into(),
        ));
    };
    if remote.artist.is_none() || remote.albums.is_empty() {
        let album_id = body["albumId"].as_i64();
        let artist_id = body["artistId"].as_i64();
        let parsed = remote.parsed.clone();
        let had_artist = remote.artist.clone();
        let found = state
            .db()
            .call(move |conn| {
                use unarr_core::music::store;
                let lookup = unarr_core::music::decision::StoreMusicLookup::new(conn);
                if had_artist.is_none() {
                    if let Some(album_id) = album_id {
                        let Some(album) = store::get_album(conn, album_id)? else {
                            return Ok(None);
                        };
                        let artist = store::get_artist(conn, album.artist_id)?;
                        let albums = unarr_core::music::decision::library_albums(conn, vec![album])?;
                        return Ok(Some((artist, albums)));
                    }
                    if let Some(artist_id) = artist_id {
                        let artist = store::get_artist(conn, artist_id)?;
                        let albums = match (&artist, &parsed) {
                            (Some(a), Some(p)) => {
                                unarr_core::music::decision::mapping::get_albums(&lookup, p, a, None)?
                            }
                            _ => Vec::new(),
                        };
                        return Ok(Some((artist, albums)));
                    }
                    return Ok(None);
                }
                let artist = had_artist.as_deref().cloned();
                let mut albums = match (&artist, &parsed) {
                    (Some(a), Some(p)) => {
                        unarr_core::music::decision::mapping::get_albums(&lookup, p, a, None)?
                    }
                    _ => Vec::new(),
                };
                if albums.is_empty() {
                    if let Some(album_id) = album_id {
                        if let Some(album) = store::get_album(conn, album_id)? {
                            albums = unarr_core::music::decision::library_albums(conn, vec![album])?;
                        }
                    }
                }
                Ok(Some((artist, albums)))
            })
            .await?;
        let Some((artist, albums)) = found else {
            return Err(ApiError::NotFoundMessage(
                "Unable to find matching artist and albums".into(),
            ));
        };
        remote.artist = artist.map(std::sync::Arc::new);
        remote.albums = albums.into();
        if remote.albums.is_empty() {
            return Err(ApiError::NotFoundMessage(
                "Unable to parse albums in the release".into(),
            ));
        }
    }
    let client_id = body["downloadClientId"].as_i64();
    state
        .music_downloads()
        .download_report(&remote, client_id, state.now())
        .await
        .map_err(grab_error)?;
    Ok(Json(echo(&body)))
}

/// `POST /release/push`.
pub async fn push(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let text = |key: &str| {
        body[key]
            .as_str()
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
    };
    let mut failures = Vec::new();
    if text("title").is_none() {
        failures.push(ValidationFailure::not_empty("Title", body["title"].clone()));
    }
    if text("downloadUrl").is_none() && text("magnetUrl").is_none() {
        failures.push(ValidationFailure::not_empty(
            "DownloadUrl",
            body["downloadUrl"].clone(),
        ));
        failures.push(ValidationFailure::not_empty(
            "MagnetUrl",
            body["magnetUrl"].clone(),
        ));
    }
    if text("protocol").is_none() {
        failures.push(ValidationFailure::not_empty("Protocol", body["protocol"].clone()));
    }
    let publish = body["publishDate"]
        .as_str()
        .and_then(unarr_core::time::parse_utc)
        .filter(|d| d.timestamp() > 0);
    if publish.is_none() {
        failures.push(ValidationFailure::not_empty(
            "PublishDate",
            json!("0001-01-01T00:00:00Z"),
        ));
    }
    if !failures.is_empty() {
        return Err(ApiError::Validation(failures));
    }
    let download_url = text("downloadUrl");
    let mut release = ReleaseInfo {
        guid: format!("PUSH-{}", download_url.clone().unwrap_or_default()),
        title: text("title").unwrap_or_default(),
        size: body["size"].as_i64().unwrap_or(0),
        download_url,
        info_url: text("infoUrl"),
        comment_url: text("commentUrl"),
        indexer_id: body["indexerId"].as_i64().unwrap_or(0),
        indexer: text("indexer").unwrap_or_default(),
        protocol: parse_protocol(&{
            let p = text("protocol").unwrap_or_default();
            match p.to_lowercase().as_str() {
                "usenet" => "UsenetDownloadProtocol".to_string(),
                "torrent" => "TorrentDownloadProtocol".to_string(),
                _ => p,
            }
        }),
        publish_date: publish.unwrap_or_default(),
        magnet_url: text("magnetUrl"),
        info_hash: text("infoHash"),
        seeders: body["seeders"].as_i64(),
        peers: match (body["seeders"].as_i64(), body["leechers"].as_i64()) {
            (Some(s), Some(l)) => Some(s + l),
            _ => None,
        },
        // `ReleaseResource.ToModel` makes a `TorrentInfo`, which has the
        // flags, only of the protocol under its own name: "torrent" loses
        // them (`golden-script`). The magnet link, the hash and the peers,
        // lost with them there, are kept here: a magnet alone would fail.
        indexer_flags: if body["protocol"] == "TorrentDownloadProtocol" {
            body["indexerFlags"].as_i64().unwrap_or(0)
        } else {
            0
        },
        ..ReleaseInfo::default()
    };
    // `ResolveIndexer`.
    let providers = state
        .db()
        .call(|conn| unarr_core::store::providers::list_providers(conn, ProviderKind::Indexer))
        .await?;
    if release.indexer_id == 0 && !release.indexer.trim().is_empty() {
        if let Some(p) = providers
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&release.indexer))
        {
            release.indexer_id = p.id;
        }
    } else if release.indexer_id != 0 && release.indexer.trim().is_empty() {
        match providers.iter().find(|p| p.id == release.indexer_id) {
            Some(p) => release.indexer = p.name.clone(),
            None => release.indexer_id = 0,
        }
    }
    // `ResolveDownloadClientId`.
    let mut client_id = body["downloadClientId"].as_i64().filter(|id| *id != 0);
    if client_id.is_none() {
        if let Some(name) = text("downloadClient") {
            client_id = state
                .db()
                .call(|conn| unarr_core::store::providers::list_providers(conn, ProviderKind::DownloadClient))
                .await?
                .into_iter()
                .find(|p| p.name.eq_ignore_ascii_case(&name))
                .map(|p| p.id);
        }
    }
    let now = state.now();
    let _one_at_a_time = state.push_lock().lock().await;
    let search = state.music_search();
    let decisions = search.decide_rss(vec![release.clone()], true, now).await?;
    let Some(decision) = decisions.into_iter().next() else {
        return Err(ApiError::Validation(vec![ValidationFailure::error(
            "Title",
            "Unable to parse",
        )]));
    };
    unarr_core::music::downloads::process::process_decision(
        state.music_downloads(),
        &decision,
        client_id,
        now,
    )
    .await?;
    if decision.remote.parsed.is_none() {
        return Err(ApiError::Validation(vec![ValidationFailure::error(
            "Title",
            "Unable to parse",
        )]));
    }
    Ok(Json(map_decisions(&state, vec![decision], now).remove(0)))
}
