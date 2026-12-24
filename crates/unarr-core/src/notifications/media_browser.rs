//! Emby and Jellyfin, after the originals' `MediaBrowser`,
//! `MediaBrowserService` and `MediaBrowserProxy`: the server's
//! administrators are told of an event (*Send Notifications*, Emby only),
//! and the folder that changed is reported to the server, which looks at
//! it again (*Update Library*).
//!
//! Sonarr and Radarr queue the updates per host and send them on
//! `ProcessQueue`, each for the path the server has for the series or the
//! movie and for the path the settings map it to. Lidarr sends its own at
//! once ([`update_music`]).

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::{json, Value};

use super::{send_json, valid_host, Identity, Notifier, SendError, TestOutcome};
use crate::downloadclients::{remote_path, settings::valid_url_base, App};
use crate::model::Series;
use crate::movies::model::Movie;
use crate::sync::Recover;
use crate::validation::ValidationFailure;
use crate::Personality;

/// `MediaBrowserSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub host: String,
    pub port: i64,
    pub use_ssl: bool,
    pub url_base: String,
    pub api_key: String,
    pub notify: bool,
    pub update_library: bool,
    /// Sonarr's and Radarr's, as `map_to`.
    pub map_from: String,
    pub map_to: String,
}

impl Settings {
    pub fn from_value(v: &Value) -> Settings {
        let text = |key: &str| v[key].as_str().unwrap_or("").to_string();
        Settings {
            host: text("host"),
            port: v["port"].as_i64().unwrap_or(8096),
            use_ssl: v["useSsl"].as_bool().unwrap_or(false),
            url_base: text("urlBase"),
            api_key: text("apiKey"),
            notify: v["notify"].as_bool().unwrap_or(false),
            update_library: v["updateLibrary"].as_bool().unwrap_or(true),
            map_from: text("mapFrom"),
            map_to: text("mapTo"),
        }
    }

    /// `MediaBrowserSettingsValidator`.
    pub fn validate(&self, personality: Personality) -> Vec<ValidationFailure> {
        let mut f = valid_host(&self.host);
        let blank = |s: &str| s.trim().is_empty();
        if blank(&self.api_key) {
            f.push(ValidationFailure::setting_not_empty(
                "ApiKey",
                json!(self.api_key),
            ));
        }
        if blank(&self.map_from) && !blank(&self.map_to) {
            f.push(ValidationFailure::setting_not_empty(
                "MapFrom",
                json!(self.map_from),
            ));
        }
        if blank(&self.map_to) && !blank(&self.map_from) {
            f.push(ValidationFailure::setting_not_empty("MapTo", json!(self.map_to)));
        }
        f.extend(valid_url_base(App::of(personality), &self.url_base));
        f
    }

    /// `{scheme}://{Address}`, with `prefix` and the resource under it.
    fn url(&self, prefix: &str, resource: &str) -> String {
        let scheme = if self.use_ssl { "https" } else { "http" };
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let base = format!("{}{prefix}", self.url_base);
        format!(
            "{scheme}://{host}:{}{}/{resource}",
            self.port,
            base.trim_end_matches('/')
        )
    }

    /// `OsPath(MapTo) + (path - OsPath(MapFrom))`, `path` itself without a
    /// *Map To*. A path outside *Map From* gives what `OsPath` does: *Map
    /// From* itself when the two share nothing, steps up from *Map To*
    /// otherwise.
    fn mapped(&self, path: &str) -> String {
        if self.map_to.trim().is_empty() {
            return path.to_string();
        }
        let fragments = |p: &str| -> Vec<String> {
            p.split(['/', '\\'])
                .filter(|f| !f.is_empty())
                .map(str::to_string)
                .collect()
        };
        let (from, of) = (fragments(&self.map_from), fragments(path));
        let shared = from.iter().zip(&of).take_while(|(a, b)| a == b).count();
        if shared == 0 {
            return self.map_from.clone();
        }
        let mut below = vec!["..".to_string(); from.len() - shared];
        below.extend_from_slice(&of[shared..]);
        remote_path::join(&self.map_to, &below.join("/"))
    }
}

/// `EmbyMediaUpdateInfo.UpdateType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateType {
    Created,
    Modified,
    Deleted,
}

impl UpdateType {
    fn as_str(self) -> &'static str {
        match self {
            UpdateType::Created => "Created",
            UpdateType::Modified => "Modified",
            UpdateType::Deleted => "Deleted",
        }
    }
}

/// What the server is asked about: a series or a movie as it was when its
/// first event was queued.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    id: i64,
    /// `Series` or `Movie`, as the server names the type.
    kind: &'static str,
    title: String,
    year: i64,
    path: String,
    imdb_id: Option<String>,
    /// The other ids, by the provider's name.
    ids: Vec<(&'static str, i64)>,
}

impl From<&Series> for Item {
    fn from(s: &Series) -> Item {
        Item {
            id: s.id,
            kind: "Series",
            title: s.title.clone(),
            year: s.year,
            path: s.path.clone(),
            imdb_id: s.imdb_id.clone(),
            ids: vec![
                ("Tvdb", s.tvdb_id),
                ("TvMaze", s.tv_maze_id),
                ("Tmdb", s.tmdb_id),
                ("TvRage", s.tv_rage_id),
            ],
        }
    }
}

impl From<&Movie> for Item {
    fn from(m: &Movie) -> Item {
        Item {
            id: m.id,
            kind: "Movie",
            title: m.metadata.title.clone(),
            year: m.metadata.year,
            path: m.path.clone(),
            imdb_id: m.metadata.imdb_id.clone(),
            ids: vec![("Tmdb", m.metadata.tmdb_id)],
        }
    }
}

/// `UpdateQueueItem`: an item and the kinds of update it awaits.
#[derive(Debug)]
struct Pending {
    item: Item,
    updates: Vec<UpdateType>,
}

/// `MediaServerUpdateQueue<MediaBrowser, string>`: what awaits an update,
/// per host, in the order it came.
#[derive(Debug, Default)]
pub(crate) struct Queue(Mutex<HashMap<String, Vec<Pending>>>);

impl Queue {
    /// `Add`: an item already waiting keeps its place and the object first
    /// queued for it.
    fn add(&self, host: &str, item: Item, update: UpdateType) {
        let mut hosts = self.0.lock().recover();
        let queue = hosts.entry(host.to_string()).or_default();
        match queue.iter_mut().find(|p| p.item.id == item.id) {
            Some(waiting) if waiting.updates.contains(&update) => {}
            Some(waiting) => waiting.updates.push(update),
            None => queue.push(Pending {
                item,
                updates: vec![update],
            }),
        }
    }

    fn take(&self, host: &str) -> Vec<Pending> {
        self.0.lock().recover().remove(host).unwrap_or_default()
    }
}

/// An event that has a message and may change the library: the message is
/// sent when the connection sends them, then the update queued when it
/// makes them. A message that fails leaves the update out, as the
/// exception does in the originals.
pub(crate) async fn on_event(
    notifier: &Notifier,
    settings: &Value,
    title: &str,
    message: &str,
    update: Option<(Item, UpdateType)>,
) -> Result<(), String> {
    let parsed = Settings::from_value(settings);
    if parsed.notify {
        notify(notifier, &parsed, title, message)
            .await
            .map_err(error_message)?;
    }
    if let Some((item, update)) = update {
        update_if_enabled(notifier, settings, item, update);
    }
    Ok(())
}

/// `UpdateIfEnabled`: a rename, which has no message, is this alone.
pub(crate) fn update_if_enabled(notifier: &Notifier, settings: &Value, item: Item, update: UpdateType) {
    let settings = Settings::from_value(settings);
    if settings.update_library {
        tracing::debug!(id = item.id, title = %item.title, "scheduling library update");
        notifier.media_browser_queue().add(&settings.host, item, update);
    }
}

/// `ProcessQueue`: what waits for the connection's host is sent. A failure
/// is logged, not recorded against the connection, and what was taken off
/// the queue is not put back.
pub(crate) async fn process_queue(notifier: &Notifier, name: &str, settings: &Value) {
    let settings = Settings::from_value(settings);
    loop {
        let items = notifier.media_browser_queue().take(&settings.host);
        if items.is_empty() {
            return;
        }
        if !settings.update_library {
            continue;
        }
        tracing::debug!(count = items.len(), "performing library update");
        for Pending { item, updates } in &items {
            // The one kind of update there is; with several, none is named
            // and the server decides.
            let update = match updates[..] {
                [one] => Some(one),
                _ => None,
            };
            if let Err(e) = self::update(notifier, &settings, item, update).await {
                tracing::warn!(notification = %name, error = %e, "unable to process notification queue");
                return;
            }
        }
    }
}

/// `HttpException`'s message or the transport's.
fn error_message(e: SendError) -> String {
    match e {
        SendError::Status(_, m) | SendError::Transport(m) => m,
    }
}

/// `BuildRequest`: the key in the server's own header and in the standard
/// one. Lidarr's has the first alone, under `/mediabrowser`.
fn request(
    notifier: &Notifier,
    settings: &Settings,
    method: reqwest::Method,
    resource: &str,
) -> reqwest::RequestBuilder {
    let lidarr = super::discord::lidarr(&notifier.identity());
    let url = settings.url(if lidarr { "/mediabrowser" } else { "" }, resource);
    let request = notifier
        .http()
        .request(method, url)
        .header("X-MediaBrowser-Token", &settings.api_key);
    if lidarr {
        return request;
    }
    request.header(
        reqwest::header::AUTHORIZATION,
        format!("MediaBrowser Token=\"{}\"", settings.api_key),
    )
}

/// A `POST` of a body as the originals' `ToJson` writes it.
async fn post(
    notifier: &Notifier,
    settings: &Settings,
    resource: &str,
    body: &impl Serialize,
) -> Result<(), SendError> {
    let request = request(notifier, settings, reqwest::Method::POST, resource)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_string_pretty(body).unwrap_or_default());
    send_json(notifier.http(), request).await.map(|_| ())
}

/// A `GET` of a list: the `Items` of the answer.
async fn items(notifier: &Notifier, request: reqwest::RequestBuilder) -> Result<Vec<Value>, String> {
    let response = send_json(notifier.http(), request).await.map_err(error_message)?;
    let text = crate::http::read_text(response, 32 << 20)
        .await
        .map_err(|e| e.to_string())?;
    let answer: Value =
        serde_json::from_str(&text).map_err(|e| format!("The server's answer could not be read: {e}"))?;
    match property(&answer, "Items") {
        Value::Array(items) => Ok(items.clone()),
        _ => Err("The server's answer has no list of items".into()),
    }
}

/// A property by its name, whatever its case, as Newtonsoft finds it.
fn property<'a>(v: &'a Value, name: &str) -> &'a Value {
    v.as_object()
        .and_then(|o| o.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)))
        .map_or(&Value::Null, |(_, value)| value)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminNotification<'a> {
    name: &'a str,
    description: &'a str,
    image_url: String,
}

#[derive(Serialize)]
struct MediaUpdated<'a> {
    updates: Vec<MediaUpdate<'a>>,
}

/// Nulls are left out, as `ToJson` leaves them.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MediaUpdate<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    update_type: Option<&'a str>,
}

/// `MediaBrowserProxy.Notify`, the title always with the application's
/// name.
async fn notify(
    notifier: &Notifier,
    settings: &Settings,
    title: &str,
    message: &str,
) -> Result<(), SendError> {
    let Identity { app_name, .. } = notifier.identity();
    post_notification(
        notifier,
        settings,
        &format!("{app_name} - {title}"),
        message,
        &app_name,
    )
    .await
}

async fn post_notification(
    notifier: &Notifier,
    settings: &Settings,
    title: &str,
    message: &str,
    app: &str,
) -> Result<(), SendError> {
    // `lidarr/Lidarr`, where the others are `Sonarr/Sonarr`.
    let owner = if app == "Lidarr" { "lidarr" } else { app };
    let body = AdminNotification {
        name: title,
        description: message,
        image_url: format!("https://raw.github.com/{owner}/{app}/develop/Logo/64.png"),
    };
    post(notifier, settings, "Notifications/Admin", &body).await
}

/// `MediaBrowserService.Update`: the paths the server has for the item,
/// and the item's own as the settings map it.
async fn update(
    notifier: &Notifier,
    settings: &Settings,
    item: &Item,
    update: Option<UpdateType>,
) -> Result<(), String> {
    let mut paths = server_paths(notifier, settings, item).await?;
    let own = Some(settings.mapped(&item.path));
    if !paths.contains(&own) {
        paths.push(own);
    }
    for path in &paths {
        let body = MediaUpdated {
            updates: vec![MediaUpdate {
                path: path.as_deref(),
                update_type: update.map(UpdateType::as_str),
            }],
        };
        post(notifier, settings, "Library/Media/Updated", &body)
            .await
            .map_err(error_message)?;
    }
    Ok(())
}

/// `GetPaths`: where the server has the item, among those of its year: the
/// ones that share an id with it or, failing that, its title.
async fn server_paths(
    notifier: &Notifier,
    settings: &Settings,
    item: &Item,
) -> Result<Vec<Option<String>>, String> {
    let request = request(notifier, settings, reqwest::Method::GET, "Items").query(&[
        ("recursive", "true"),
        ("includeItemTypes", item.kind),
        ("fields", "Path,ProviderIds"),
        ("years", &item.year.to_string()),
    ]);
    let found = items(notifier, request).await?;
    let mut paths = matching_paths(&found, |i| same_id(i, item));
    if paths.is_empty() {
        paths = matching_paths(&found, |i| {
            property(i, "Name").as_str() == Some(item.title.as_str())
        });
    }
    tracing::trace!(title = %item.title, ?paths, "the server's paths");
    Ok(paths)
}

/// The paths of the items `matches` takes, each once.
fn matching_paths(items: &[Value], matches: impl Fn(&Value) -> bool) -> Vec<Option<String>> {
    let mut paths = Vec::new();
    for item in items.iter().filter(|i| matches(i)) {
        let path = property(item, "Path").as_str().map(str::to_string);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Whether the server's item has one of the ids of `item`. It gives them
/// as text. *Differs*: an id that is not a number is passed over; the
/// originals fail to read the whole answer.
fn same_id(found: &Value, item: &Item) -> bool {
    let ids = property(found, "ProviderIds");
    let number = |name: &str| {
        let id = property(ids, name);
        id.as_i64()
            .or_else(|| id.as_str().and_then(|s| s.trim().parse().ok()))
    };
    let imdb = property(ids, "Imdb").as_str();
    (imdb.is_some() && imdb == item.imdb_id.as_deref())
        || item
            .ids
            .iter()
            .any(|(name, id)| *id != 0 && number(name) == Some(*id))
}

/// Lidarr's `MediaBrowserService.Update`, sent at once and not queued: an
/// update for each of the server's media folders, or a refresh of the
/// whole library when it has none. The path of each is the word `music`:
/// the original means to pick the music folders
/// (`folders.Select(e => e.CollectionType = "music")`) and assigns where it
/// should compare, so this is what a server gets from it.
async fn update_music(notifier: &Notifier, settings: &Settings) -> Result<(), String> {
    let folders = request(notifier, settings, reqwest::Method::GET, "Library/MediaFolders");
    let folders = items(notifier, folders).await?;
    if folders.is_empty() {
        let refresh = request(notifier, settings, reqwest::Method::POST, "Library/Refresh");
        return send_json(notifier.http(), refresh)
            .await
            .map(|_| ())
            .map_err(error_message);
    }
    let body = MediaUpdated {
        updates: folders
            .iter()
            .map(|_| MediaUpdate {
                path: Some("music"),
                update_type: Some("Created"),
            })
            .collect(),
    };
    post(notifier, settings, "Library/Media/Updated", &body)
        .await
        .map_err(error_message)
}

/// Lidarr's events: the message, when there is one and the connection
/// sends them, then the update, when `changed` and it makes them.
pub(crate) async fn on_music_event(
    notifier: &Notifier,
    settings: &Value,
    message: Option<(&str, &str)>,
    changed: bool,
) -> Result<(), String> {
    // Off unless it was turned on, where the others' is on.
    let changed = changed && settings["updateLibrary"].as_bool() == Some(true);
    let settings = Settings::from_value(settings);
    if let Some((title, message)) = message.filter(|_| settings.notify) {
        notify(notifier, &settings, title, message)
            .await
            .map_err(error_message)?;
    }
    if changed {
        update_music(notifier, &settings).await?;
    }
    Ok(())
}

/// `MediaBrowserService.Test`.
pub(crate) async fn test(notifier: &Notifier, settings: &Value) -> TestOutcome {
    const SUCCESS: &str = "Success! MediaBrowser has been successfully configured!";
    let settings = Settings::from_value(settings);
    let app = notifier.identity().app_name;
    let failed =
        |property: &str, text: &str| TestOutcome::Failures(vec![ValidationFailure::error(property, text)]);
    let unable = |m: &str| failed("Host", &format!("Unable to send test message: {m}"));
    let title = format!("Test from {app}");
    if app == "Lidarr" {
        // Lidarr's test is the message, whatever *Send Notifications* says,
        // and an error status other than 401 passes it.
        return match post_notification(notifier, &settings, &title, SUCCESS, &app).await {
            Err(SendError::Status(401, _)) => failed("ApiKey", "API Key is incorrect"),
            Err(SendError::Transport(m)) => unable(&m),
            Ok(()) | Err(SendError::Status(..)) => TestOutcome::Failures(Vec::new()),
        };
    }
    let configuration = request(notifier, &settings, reqwest::Method::GET, "System/Configuration");
    match send_json(notifier.http(), configuration).await {
        Ok(_) => {}
        Err(SendError::Status(401, _)) => return failed("ApiKey", "API Key is invalid"),
        Err(e) => return unable(&error_message(e)),
    }
    if settings.notify {
        match post_notification(notifier, &settings, &title, SUCCESS, &app).await {
            Ok(()) => {}
            Err(SendError::Status(404, _)) => return failed(
                "Notify",
                "Unable to send notification to Emby. If you're using Jellyfin disable 'Send Notifications'",
            ),
            Err(e) => return TestOutcome::Error(error_message(e)),
        }
    }
    TestOutcome::Failures(Vec::new())
}
