//! Lidarr's notifications, after its `NotificationService`, `Discord`,
//! `Webhook` (`WebhookBase`) and `PlexServer`: what
//! `crate::movies::notifications` is to Radarr, for music. The stored
//! connections, their status and back-off and the transports are the
//! series side's (`crate::notifications`); the event flags, the embeds,
//! the payloads and the artist sections of Plex are Lidarr's.
//!
//! The events handled are the grab (`AlbumGrabbedEvent`), the import
//! (`AlbumImportedEvent`, upgrades included), the import that left tracks
//! behind (`AlbumImportIncompleteEvent`) and the rename
//! (`ArtistRenamedEvent`), the failed download (`DownloadFailedEvent`), the
//! artist added (`ArtistAddCompletedEvent`) and the artist or album deleted
//! (`ArtistsDeletedEvent`, `AlbumDeletedEvent`); a file re-tagged
//! (`TrackFileRetaggedEvent`) reaches the custom scripts and Emby alone. A
//! Plex update is queued per server and sent on `ProcessQueue`; one of
//! Emby or Jellyfin is sent at once.

use crate::sync::Recover;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::model::{Provider, QualityModel};
use crate::music::custom_script;
use crate::music::decision::RemoteAlbum;
use crate::music::import::events::MusicImportEvent;
use crate::music::import::retag::Retagged;
use crate::music::store::{self, Album, Artist, TrackFile};
use crate::notifications::discord::{self as base_discord, payload, send, send_error_message};
use crate::notifications::plex::{
    cached_version, sections_of, update_sections_for, validate_version_for, PlexError,
    Settings as PlexSettings,
};
use crate::notifications::{
    bytes_to_string, email, media_browser, script::Variables, telegram, timestamp, webhook as base_webhook,
    Context, Identity, Kind, NotificationDefinition, Notifier, TestOutcome,
};
use crate::validation::ValidationFailure;

const ICON_URL: &str = "https://raw.githubusercontent.com/lidarr/Lidarr/develop/Logo/256.png";
const COLOR_SUCCESS: i64 = 2605644;
const COLOR_WARNING: i64 = 16753920;
const COLOR_STANDARD: i64 = 16761392;
const COLOR_UPGRADE: i64 = 4089856;
const COLOR_DANGER: i64 = 15749200;

/// The `on*` attributes Lidarr's notification resource carries, in the
/// original's order.
pub const FLAGS: &[&str] = &[
    "onGrab",
    "onReleaseImport",
    "onUpgrade",
    "onRename",
    "onArtistAdd",
    "onArtistDelete",
    "onAlbumDelete",
    "onHealthIssue",
    "onHealthRestored",
    "onDownloadFailure",
    "onImportFailure",
    "onTrackRetag",
    "onApplicationUpdate",
    "includeHealthWarnings",
];

/// Lidarr's `NotificationDefinition`: a stored connection with its flags.
#[derive(Debug, Clone, PartialEq)]
pub struct MusicNotificationDefinition {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    pub settings: Value,
    pub tags: Vec<i64>,
    flags: HashMap<String, bool>,
    provider: Provider,
}

impl MusicNotificationDefinition {
    pub fn from_provider(p: &Provider) -> MusicNotificationDefinition {
        MusicNotificationDefinition {
            id: p.id,
            name: p.name.clone(),
            implementation: p.implementation.clone(),
            settings: p.settings.clone(),
            tags: p.tags.clone(),
            flags: FLAGS
                .iter()
                .map(|f| (f.to_string(), p.attributes[*f].as_bool().unwrap_or(false)))
                .collect(),
            provider: p.clone(),
        }
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.get(name).copied().unwrap_or(false)
    }

    pub fn kind(&self) -> Option<Kind> {
        Kind::from_implementation(&self.implementation)
    }

    /// A *Custom Script*, which the series side runs.
    fn is_script(&self) -> bool {
        self.implementation == "CustomScript"
    }

    /// `NotificationDefinition.Enable`.
    pub fn enabled(&self) -> bool {
        FLAGS
            .iter()
            .filter(|f| !matches!(**f, "onUpgrade" | "includeHealthWarnings"))
            .any(|f| self.flag(f))
    }

    /// `definition.Settings.Validate()`: the classes and their rules are
    /// the series side's.
    pub fn validate_settings(&self) -> Vec<ValidationFailure> {
        crate::notifications::validate_settings(
            crate::Personality::Lidarr,
            &self.implementation,
            &self.settings,
        )
    }

    /// `ProviderFactory.Active()` and `NotificationFactory`'s: on, with
    /// valid settings.
    fn active(&self) -> bool {
        self.enabled() && crate::notifications::is_active(&self.name, &self.validate_settings())
    }

    /// `ShouldHandleArtist`.
    pub fn handles(&self, artist: &Artist) -> bool {
        self.tags.is_empty() || self.tags.iter().any(|t| artist.tags.contains(t))
    }
}

/// `SupportsOn*` of the implementations Unarr drives, by the name the
/// resource gives the attribute.
pub fn supports(kind: Kind, name: &str) -> Option<bool> {
    let supported = match kind {
        Kind::Discord | Kind::Webhook => true,
        Kind::Email | Kind::Telegram => !matches!(name, "supportsOnRename" | "supportsOnTrackRetag"),
        Kind::MediaBrowser => !matches!(name, "supportsOnDownloadFailure" | "supportsOnImportFailure"),
        Kind::PlexServer => matches!(
            name,
            "supportsOnReleaseImport"
                | "supportsOnUpgrade"
                | "supportsOnRename"
                | "supportsOnTrackRetag"
                | "supportsOnArtistAdd"
                | "supportsOnArtistDelete"
                | "supportsOnAlbumDelete"
        ),
    };
    FLAGS
        .iter()
        .any(|f| format!("supports{}", f[..1].to_uppercase()) + &f[1..] == name)
        .then_some(supported)
}

/// What a message reads of the library: the artist and the albums with
/// their tags' labels.
pub(super) struct Library {
    pub artist: Artist,
    pub albums: Vec<Album>,
    pub tag_labels: Vec<String>,
}

/// The labels of an artist's tags, sorted.
fn tag_labels(conn: &rusqlite::Connection, artist: &Artist) -> anyhow::Result<Vec<String>> {
    let mut labels: Vec<String> = crate::store::catalog::list_tags(conn)?
        .into_iter()
        .filter(|t| artist.tags.contains(&t.id) && !t.label.trim().is_empty())
        .map(|t| t.label)
        .collect();
    labels.sort();
    Ok(labels)
}

/// A deleted artist's message: the artist as it was, its tags' labels as
/// they are.
async fn library_of(notifier: &Notifier, artist: &Artist) -> Library {
    let a = artist.clone();
    let labels = notifier
        .db()
        .call(move |conn| tag_labels(conn, &a))
        .await
        .unwrap_or_default();
    Library {
        artist: artist.clone(),
        albums: Vec::new(),
        tag_labels: labels,
    }
}

/// What `DownloadFailedMessage` carries, and the artist the failure's
/// tracked download maps to (none when it was marked failed from the
/// history: the original's handler then fails on it and sends nothing).
#[derive(Debug, Clone)]
pub struct DownloadFailedInfo {
    pub artist_id: Option<i64>,
    pub download_id: Option<String>,
    pub download_client: Option<String>,
    pub quality: QualityModel,
    pub source_title: String,
    pub message: String,
}

async fn load(notifier: &Notifier, artist_id: i64, album_ids: Vec<i64>) -> Option<Library> {
    notifier
        .db()
        .call(move |conn| {
            let Some(artist) = store::get_artist(conn, artist_id)? else {
                return Ok(None);
            };
            let albums = store::albums_by_ids(conn, &album_ids)?;
            let mut labels: Vec<String> = crate::store::catalog::list_tags(conn)?
                .into_iter()
                .filter(|t| artist.tags.contains(&t.id) && !t.label.trim().is_empty())
                .map(|t| t.label)
                .collect();
            labels.sort();
            Ok(Some(Library {
                artist,
                albums,
                tag_labels: labels,
            }))
        })
        .await
        .ok()
        .flatten()
}

const COVER_TYPES: &[&str] = &[
    "unknown",
    "poster",
    "banner",
    "fanart",
    "screenshot",
    "headshot",
    "cover",
    "disc",
    "logo",
    "clearlogo",
];

fn cover_type(v: &Value) -> String {
    match v {
        Value::Number(n) => COVER_TYPES
            .get(n.as_u64().unwrap_or(0) as usize)
            .copied()
            .unwrap_or("unknown")
            .to_string(),
        Value::String(s) => {
            let mut c = s.chars();
            c.next()
                .map(|f| f.to_ascii_lowercase().to_string() + c.as_str())
                .unwrap_or_default()
        }
        _ => "unknown".into(),
    }
}

/// The remote URL of the first image of a type.
fn remote_url(images: &Value, kind: &str) -> Option<String> {
    images
        .as_array()?
        .iter()
        .find(|i| cover_type(&i["coverType"]) == kind)
        .and_then(|i| i["remoteUrl"].as_str().or(i["url"].as_str()))
        .map(String::from)
}

/// `WebhookImage` after `ConvertToLocalUrls`: each cover's local address
/// under `MediaCover/{folder}`, with `?lastWrite=` when the file is there.
fn webhook_images(images: &Value, identity: &crate::notifications::Identity, folder: &str) -> Value {
    let list = images.as_array().cloned().unwrap_or_default();
    Value::Array(
        list.iter()
            .map(|i| {
                let kind = cover_type(&i["coverType"]);
                let remote = i["remoteUrl"].clone();
                let name = remote.as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
                let name = name.split(['?', '#']).next().unwrap_or("");
                let ext = name
                    .rfind('.')
                    .map(|at| name[at..].to_string())
                    .unwrap_or_default();
                let ext = if kind == "clearlogo" {
                    ".png".to_string()
                } else {
                    ext
                };
                let file = format!("{kind}{ext}");
                let mut url = format!("{}/MediaCover/{folder}/{file}", identity.url_base);
                if let Some(dir) = &identity.media_cover_dir {
                    if let Ok(m) = std::fs::metadata(dir.join(folder).join(&file)).and_then(|m| m.modified())
                    {
                        if let Ok(since) = m.duration_since(std::time::UNIX_EPOCH) {
                            url.push_str(&format!(
                                "?lastWrite={}",
                                621_355_968_000_000_000 + (since.as_nanos() / 100) as i64
                            ));
                        }
                    }
                }
                let mut o = base_webhook::Object::new();
                o.set("coverType", json!(kind));
                o.set("url", json!(url));
                o.set("remoteUrl", remote);
                o.done()
            })
            .collect(),
    )
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// `WebhookArtist`.
fn webhook_artist(lib: &Library, identity: &crate::notifications::Identity) -> Value {
    let a = &lib.artist;
    let mut o = base_webhook::Object::new();
    o.set("id", json!(a.id));
    o.set("name", json!(a.metadata.name));
    o.opt("disambiguation", a.metadata.disambiguation.clone());
    o.set("path", json!(a.path));
    o.set("mbId", json!(a.metadata.foreign_artist_id));
    o.opt("type", a.metadata.artist_type.clone());
    o.opt("overview", a.metadata.overview.clone());
    o.set("genres", json!(strings(&a.metadata.genres)));
    o.set(
        "images",
        webhook_images(&a.metadata.images, identity, &a.id.to_string()),
    );
    o.set("tags", json!(lib.tag_labels));
    o.done()
}

/// `WebhookAlbum`.
fn webhook_album(b: &Album, identity: &crate::notifications::Identity) -> Value {
    let mut o = base_webhook::Object::new();
    o.set("id", json!(b.id));
    o.set("mbId", json!(b.foreign_album_id));
    o.set("title", json!(b.title));
    o.opt("disambiguation", b.disambiguation.clone());
    o.opt("overview", b.overview.clone());
    o.set("albumType", json!(b.album_type));
    let secondary: Vec<String> = b
        .secondary_types
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x["name"].as_str().or(x.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    o.set("secondaryAlbumTypes", json!(secondary));
    o.opt(
        "releaseDate",
        b.release_date
            .as_deref()
            .and_then(crate::music::decision::parse_date)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
    );
    o.set("genres", json!(strings(&b.genres)));
    o.set(
        "images",
        webhook_images(&b.images, identity, &format!("Albums/{}", b.id)),
    );
    o.done()
}

/// A `DateTime` as System.Text.Json writes it: up to seven digits of the
/// second, trailing zeros dropped.
fn json_date(d: DateTime<Utc>) -> String {
    let ticks = d.timestamp_subsec_nanos() / 100;
    let fraction = format!("{ticks:07}");
    let fraction = fraction.trim_end_matches('0');
    let base = d.format("%Y-%m-%dT%H:%M:%S");
    if fraction.is_empty() {
        format!("{base}Z")
    } else {
        format!("{base}.{fraction}Z")
    }
}

/// `WebhookTrackFile`.
fn webhook_track_file(f: &TrackFile) -> Value {
    let q = crate::music::decision::quality_of(&f.quality);
    let mut o = base_webhook::Object::new();
    o.set("id", json!(f.id));
    o.set("path", json!(f.path));
    o.set("quality", json!(crate::music::quality::by_id(q.quality_id).name));
    o.set("qualityVersion", json!(q.version));
    o.opt("releaseGroup", f.release_group.clone());
    o.opt("sceneName", f.scene_name.clone());
    o.set("size", json!(f.size));
    o.set(
        "dateAdded",
        json!(crate::music::decision::parse_date(&f.date_added)
            .map(json_date)
            .unwrap_or_default()),
    );
    o.done()
}

fn webhook_base(event: &str, notifier: &Notifier, application_url: &str) -> base_webhook::Object {
    let mut o = base_webhook::Object::new();
    o.set("eventType", json!(event));
    o.set("instanceName", json!(notifier.identity().instance_name));
    o.set("applicationUrl", json!(application_url));
    o
}

/// The Discord embed's frame: author, artist link, title, colour, time.
fn embed(
    settings: &base_discord::Settings,
    notifier: &Notifier,
    artist: &Artist,
    title: String,
    description: &str,
    color: i64,
    now: DateTime<Utc>,
) -> Map<String, Value> {
    let name = if settings.author.trim().is_empty() {
        notifier.identity().instance_name
    } else {
        settings.author.clone()
    };
    let mut m = Map::new();
    m.insert("author".into(), json!({"name": name, "icon_url": ICON_URL}));
    m.insert(
        "url".into(),
        json!(format!(
            "https://musicbrainz.org/artist/{}",
            artist.metadata.foreign_artist_id
        )),
    );
    m.insert("description".into(), json!(description));
    m.insert("title".into(), json!(title));
    m.insert("color".into(), json!(color));
    m.insert("timestamp".into(), json!(timestamp(now)));
    m
}

/// `GetTitle`.
fn discord_title(artist: &Artist, albums: &[&Album]) -> String {
    let titles: Vec<&str> = albums.iter().map(|a| a.title.as_str()).collect();
    let title = format!("{} - {}", artist.metadata.name, titles.join(" + ")).replace('`', "\\`");
    if title.chars().count() > 256 {
        let cut: String = title.chars().take(253).collect();
        format!("{}...", cut.trim_end_matches('\\'))
    } else {
        title
    }
}

/// A field, kept when its value is not blank.
fn field(fields: &mut Vec<Value>, name: &str, value: Option<String>, inline: bool) {
    if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
        fields.push(json!({"name": name, "value": v, "inline": inline}));
    }
}

/// `Ratings.Value.ToString()`: a .NET decimal as written.
fn rating(album: &Album) -> String {
    match &album.ratings["value"] {
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 {
                format!("{}", f as i64)
            } else {
                format!("{f}")
            }
        }
        _ => "0".into(),
    }
}

fn overview(album: &Album) -> String {
    let o = album.overview.clone().unwrap_or_default();
    if o.chars().count() <= 300 {
        o
    } else {
        format!("{}...", o.chars().take(300).collect::<String>())
    }
}

fn genres(album: &Album) -> String {
    strings(&album.genres)
        .into_iter()
        .take(5)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Cover and fanart, as the fields list asks.
fn images(
    m: &mut Map<String, Value>,
    list: &[i64],
    album: &Album,
    artist: &Artist,
    poster: i64,
    fanart: i64,
) {
    if list.contains(&poster) {
        let mut o = Map::new();
        if let Some(u) = remote_url(&album.images, "cover") {
            o.insert("url".into(), json!(u));
        }
        m.insert("thumbnail".into(), Value::Object(o));
    }
    if list.contains(&fanart) {
        let mut o = Map::new();
        if let Some(u) = remote_url(&artist.metadata.images, "fanart") {
            o.insert("url".into(), json!(u));
        }
        m.insert("image".into(), Value::Object(o));
    }
}

/// What a grab tells.
pub struct GrabInfo<'a> {
    pub remote: &'a RemoteAlbum,
    pub client_name: &'a str,
    pub client_type: &'a str,
    pub download_id: Option<&'a str>,
}

/// Lidarr's notifier, over the series side's.
pub struct MusicNotifier {
    base: Arc<Notifier>,
    /// `MediaServerUpdateQueue`: the artists whose Plex section awaits a
    /// refresh, per host, in the order they came.
    plex_pending: Mutex<HashMap<String, Vec<Artist>>>,
    flushing: tokio::sync::Mutex<()>,
}

impl MusicNotifier {
    pub fn new(base: Arc<Notifier>) -> MusicNotifier {
        MusicNotifier {
            base,
            plex_pending: Mutex::new(HashMap::new()),
            flushing: tokio::sync::Mutex::new(()),
        }
    }

    pub fn base(&self) -> &Arc<Notifier> {
        &self.base
    }

    pub async fn definitions(&self) -> anyhow::Result<Vec<MusicNotificationDefinition>> {
        Ok(self
            .base
            .providers()
            .await?
            .iter()
            .map(MusicNotificationDefinition::from_provider)
            .collect())
    }

    async fn available(&self, now: DateTime<Utc>) -> Vec<MusicNotificationDefinition> {
        let defs = self.definitions().await.unwrap_or_default();
        let blocked = self.base.blocked(now).await;
        defs.into_iter()
            .filter(|d| d.active() && !blocked.contains(&d.id))
            .collect()
    }

    async fn application_url(&self) -> String {
        self.base.context_parts().await.0
    }

    /// `Notifier::run_script`, with the variables `build` gives.
    async fn run_script(
        &self,
        def: &MusicNotificationDefinition,
        what: &'static str,
        application_url: &str,
        build: impl FnOnce(&Context<'_>) -> Result<Variables, String>,
        now: DateTime<Utc>,
    ) {
        let identity: Identity = self.base.identity();
        let variables = build(&Context {
            identity: &identity,
            application_url,
            // The artist's labels come with it.
            tags: &[],
            now,
        });
        let def = NotificationDefinition::from_provider(&def.provider);
        self.base.run_script(&def, what, variables, now).await;
    }

    /// `Handle(AlbumGrabbedEvent)`.
    pub async fn on_grab(&self, grab: &GrabInfo<'_>, now: DateTime<Utc>) {
        let Some(artist) = grab.remote.artist.as_ref() else {
            return;
        };
        let album_ids = grab.remote.album_ids();
        let Some(lib) = load(&self.base, artist.id, album_ids).await else {
            return;
        };
        let application_url = self.application_url().await;
        let quality = grab.remote.quality();
        let quality_name = crate::music::quality::by_id(quality.quality_id).name;
        let titles: Vec<&str> = lib.albums.iter().map(|a| a.title.as_str()).collect();
        let text = format!(
            "{} - {} - [{quality_name}{}]",
            lib.artist.metadata.name,
            titles.join(" + "),
            if quality.version > 1 { " Proper" } else { "" }
        );
        for def in self.available(now).await {
            if !def.flag("onGrab") || !def.handles(&lib.artist) {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnGrab",
                    &application_url,
                    |ctx| custom_script::grab(&lib, grab, ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let albums: Vec<&Album> = lib.albums.iter().collect();
                    let first = lib.albums.first();
                    let mut m = embed(
                        &settings,
                        &self.base,
                        &lib.artist,
                        discord_title(&lib.artist, &albums),
                        "Album Grabbed",
                        COLOR_STANDARD,
                        now,
                    );
                    if let Some(first) = first {
                        images(&mut m, &settings.grab_fields, first, &lib.artist, 8, 9);
                    }
                    let mut fields = Vec::new();
                    for f in &settings.grab_fields {
                        match (*f, first) {
                            (0, Some(a)) => field(&mut fields, "Overview", Some(overview(a)), false),
                            (1, Some(a)) => field(&mut fields, "Rating", Some(rating(a)), false),
                            (2, Some(a)) => field(&mut fields, "Genres", Some(genres(a)), false),
                            (3, _) => field(&mut fields, "Quality", Some(quality_name.to_string()), true),
                            (4, _) => field(
                                &mut fields,
                                "Group",
                                grab.remote.parsed.as_ref().and_then(|p| p.release_group.clone()),
                                false,
                            ),
                            (5, _) => field(
                                &mut fields,
                                "Size",
                                Some(bytes_to_string(grab.remote.release.size)),
                                true,
                            ),
                            (6, _) => field(&mut fields, "Links", Some(links(&lib.artist)), false),
                            (7, _) => field(
                                &mut fields,
                                "Release",
                                Some(format!("```{}```", grab.remote.release.title)),
                                false,
                            ),
                            (10, _) => field(
                                &mut fields,
                                "Indexer",
                                Some(grab.remote.release.indexer.clone()),
                                false,
                            ),
                            (11, _) => field(&mut fields, "Custom Formats", Some(String::new()), false),
                            (12, _) => field(
                                &mut fields,
                                "Custom Format Score",
                                Some(grab.remote.custom_format_score.to_string()),
                                false,
                            ),
                            _ => {}
                        }
                    }
                    m.insert("fields".into(), Value::Array(fields));
                    let p = payload(&settings, None, Some(vec![Value::Object(m)]));
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let identity = self.base.identity();
                    let mut o = webhook_base("Grab", &self.base, &application_url);
                    o.set("artist", webhook_artist(&lib, &identity));
                    o.set(
                        "albums",
                        Value::Array(lib.albums.iter().map(|a| webhook_album(a, &identity)).collect()),
                    );
                    let mut r = base_webhook::Object::new();
                    r.set("quality", json!(quality_name));
                    r.set("qualityVersion", json!(quality.version));
                    r.opt(
                        "releaseGroup",
                        grab.remote.parsed.as_ref().and_then(|p| p.release_group.clone()),
                    );
                    r.set("releaseTitle", json!(grab.remote.release.title));
                    r.set("indexer", json!(grab.remote.release.indexer));
                    r.set("size", json!(grab.remote.release.size));
                    r.set("customFormatScore", json!(grab.remote.custom_format_score));
                    r.set("customFormats", json!(Vec::<String>::new()));
                    o.set("release", r.done());
                    o.set("downloadClient", json!(grab.client_name));
                    o.set("downloadClientType", json!(grab.client_type));
                    o.opt("downloadId", grab.download_id);
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::Email) => {
                    email::send(
                        &self.base,
                        &def.settings,
                        "Album Grabbed",
                        &format!("{text} sent to queue."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send(&self.base, &def.settings, "Album Grabbed", &text).await
                }
                Some(Kind::MediaBrowser) => {
                    let message = Some(("Album Grabbed", text.as_str()));
                    media_browser::on_music_event(&self.base, &def.settings, message, false).await
                }
                _ => Ok(()),
            };
            self.base
                .deliver_to(def.id, &def.name, "OnGrab", now, result)
                .await;
        }
    }

    /// The import's events, in order, through the original's handlers.
    pub async fn on_import_events(
        &self,
        events: &[MusicImportEvent],
        downloads: &crate::music::downloads::MusicDownloads,
        now: DateTime<Utc>,
    ) {
        for e in events {
            match e {
                MusicImportEvent::AlbumImported(ev) if ev.new_download => {
                    self.on_release_import(ev, now).await;
                }
                MusicImportEvent::AlbumImportIncomplete(ev) => {
                    self.on_import_failure(ev, now).await;
                }
                MusicImportEvent::ArtistRenamed { artist_id, renamed } => {
                    self.on_rename(*artist_id, renamed, now).await;
                }
                MusicImportEvent::TrackFileRetagged(ev) => self.on_track_retag(ev, now).await,
                _ => {}
            }
        }
        let _ = downloads;
        if events.iter().any(|e| {
            matches!(
                e,
                MusicImportEvent::AlbumImported(_) | MusicImportEvent::ArtistRenamed { .. }
            )
        }) {
            self.process_queue(now).await;
        }
    }

    /// `Handle(AlbumImportedEvent)`.
    async fn on_release_import(&self, ev: &crate::music::import::events::AlbumImported, now: DateTime<Utc>) {
        let Some(lib) = load(&self.base, ev.artist_id, vec![ev.album_id]).await else {
            return;
        };
        let Some(album) = lib.albums.first() else { return };
        let is_upgrade = !ev.old_files.is_empty();
        let application_url = self.application_url().await;
        let file_ids: Vec<i64> = ev.imported.iter().map(|f| f.id).collect();
        let release_id = ev.release_id;
        let (tracks, release): (Vec<(i64, String, String)>, Option<store::AlbumRelease>) = self
            .base
            .db()
            .call(move |conn| {
                let mut out = Vec::new();
                for id in file_ids {
                    out.extend(
                        store::tracks_where(conn, "WHERE t.track_file_id = ?1 ORDER BY t.id", [id])?
                            .into_iter()
                            .map(|t| {
                                (
                                    t.id,
                                    t.title.unwrap_or_default(),
                                    t.track_number.unwrap_or_default(),
                                )
                            }),
                    );
                }
                Ok((out, store::get_release(conn, release_id)?))
            })
            .await
            .unwrap_or_default();
        let text = format!(
            "{} - {} ({} Tracks Imported)",
            lib.artist.metadata.name,
            album.title,
            ev.imported.len()
        );
        for def in self.available(now).await {
            if !def.flag("onReleaseImport") || !def.handles(&lib.artist) {
                continue;
            }
            if is_upgrade && !def.flag("onUpgrade") {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnReleaseImport",
                    &application_url,
                    |ctx| custom_script::release_import(&lib, album, release.as_ref(), ev, ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let (description, color) = if is_upgrade {
                        ("Album Upgraded", COLOR_UPGRADE)
                    } else {
                        ("Album Imported", COLOR_SUCCESS)
                    };
                    let mut m = embed(
                        &settings,
                        &self.base,
                        &lib.artist,
                        discord_title(&lib.artist, &[album]),
                        description,
                        color,
                        now,
                    );
                    images(&mut m, &settings.import_fields, album, &lib.artist, 8, 9);
                    let first = ev.imported.first();
                    let mut fields = Vec::new();
                    for f in &settings.import_fields {
                        match *f {
                            0 => field(&mut fields, "Overview", Some(overview(album)), false),
                            1 => field(&mut fields, "Rating", Some(rating(album)), false),
                            2 => field(&mut fields, "Genres", Some(genres(album)), false),
                            3 => field(
                                &mut fields,
                                "Quality",
                                first.map(|f| {
                                    crate::music::quality::by_id(
                                        crate::music::decision::quality_of(&f.quality).quality_id,
                                    )
                                    .name
                                    .to_string()
                                }),
                                true,
                            ),
                            4 => field(
                                &mut fields,
                                "Group",
                                first.and_then(|f| f.release_group.clone()),
                                false,
                            ),
                            5 => field(
                                &mut fields,
                                "Size",
                                Some(bytes_to_string(ev.imported.iter().map(|f| f.size).sum())),
                                true,
                            ),
                            6 => field(&mut fields, "Links", Some(links(&lib.artist)), false),
                            7 => field(
                                &mut fields,
                                "Release",
                                first.and_then(|f| f.scene_name.clone()),
                                false,
                            ),
                            _ => {}
                        }
                    }
                    m.insert("fields".into(), Value::Array(fields));
                    let p = payload(&settings, None, Some(vec![Value::Object(m)]));
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let identity = self.base.identity();
                    let mut o = webhook_base("Download", &self.base, &application_url);
                    o.set("artist", webhook_artist(&lib, &identity));
                    o.set("album", webhook_album(album, &identity));
                    o.set(
                        "tracks",
                        Value::Array(
                            tracks
                                .iter()
                                .map(|(id, title, number)| json!({"id": id, "title": title, "trackNumber": number, "qualityVersion": 0}))
                                .collect(),
                        ),
                    );
                    o.set(
                        "trackFiles",
                        Value::Array(ev.imported.iter().map(webhook_track_file).collect()),
                    );
                    if is_upgrade {
                        o.set(
                            "deletedFiles",
                            Value::Array(ev.old_files.iter().map(webhook_track_file).collect()),
                        );
                    }
                    o.set("isUpgrade", json!(is_upgrade));
                    if let Some(item) = &ev.download {
                        o.set("downloadClient", json!(item.client.name));
                        o.set("downloadClientType", json!(item.client.kind.display_name()));
                        o.set("downloadId", json!(item.download_id));
                    }
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, &lib.artist).await;
                    Ok(())
                }
                Some(Kind::Email) => {
                    email::send(
                        &self.base,
                        &def.settings,
                        "Album Downloaded",
                        &format!("{text} Downloaded and sorted."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send(&self.base, &def.settings, "Album Downloaded", &text).await
                }
                Some(Kind::MediaBrowser) => {
                    let message = Some(("Album Downloaded", text.as_str()));
                    media_browser::on_music_event(&self.base, &def.settings, message, true).await
                }
                None => Ok(()),
            };
            self.base
                .deliver_to(def.id, &def.name, "OnReleaseImport", now, result)
                .await;
        }
    }

    /// `Handle(AlbumImportIncompleteEvent)`: the message names the
    /// download, nothing else is filled in.
    async fn on_import_failure(
        &self,
        ev: &crate::music::import::events::ImportIncomplete,
        now: DateTime<Utc>,
    ) {
        let Some(lib) = load(&self.base, ev.artist_id, Vec::new()).await else {
            return;
        };
        let message = format!("Lidarr failed to Import all tracks for {}", ev.item.title);
        let application_url = self.application_url().await;
        for def in self.available(now).await {
            if !def.flag("onImportFailure") || !def.handles(&lib.artist) {
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let name = if settings.author.trim().is_empty() {
                        self.base.identity().instance_name
                    } else {
                        settings.author.clone()
                    };
                    let e = json!({
                        "author": {"name": name, "icon_url": ICON_URL},
                        "description": message,
                        "title": message,
                        "text": message,
                        "color": COLOR_WARNING,
                    });
                    let content = format!("Import Failed: {message}");
                    let p = payload(&settings, Some(&content), Some(vec![e]));
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let mut o = webhook_base("ImportFailure", &self.base, &application_url);
                    o.set("tracks", json!([]));
                    o.set("trackFiles", json!([]));
                    o.set("isUpgrade", json!(false));
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::Email) => email::send(&self.base, &def.settings, "Import Failed", &message).await,
                Some(Kind::Telegram) => {
                    telegram::send(&self.base, &def.settings, "Import Failed", &message).await
                }
                _ => Ok(()),
            };
            self.base
                .deliver_to(def.id, &def.name, "OnImportFailure", now, result)
                .await;
        }
    }

    /// `Handle(ArtistRenamedEvent)`.
    async fn on_rename(&self, artist_id: i64, renamed: &[(TrackFile, String)], now: DateTime<Utc>) {
        let Some(lib) = load(&self.base, artist_id, Vec::new()).await else {
            return;
        };
        let application_url = self.application_url().await;
        for def in self.available(now).await {
            if !def.flag("onRename") || !def.handles(&lib.artist) {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnRename",
                    &application_url,
                    |ctx| Ok(custom_script::rename(&lib, renamed, ctx)),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let p = payload(
                        &settings,
                        Some("Renamed"),
                        // `Embed.Color` is an int: 0 when not set.
                        Some(vec![json!({"title": lib.artist.metadata.name, "color": 0})]),
                    );
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let identity = self.base.identity();
                    let mut o = webhook_base("Rename", &self.base, &application_url);
                    o.set("artist", webhook_artist(&lib, &identity));
                    o.set(
                        "renamedTrackFiles",
                        Value::Array(
                            renamed
                                .iter()
                                .map(|(f, previous)| {
                                    let mut v = webhook_track_file(f);
                                    v["previousPath"] = json!(previous);
                                    v
                                })
                                .collect(),
                        ),
                    );
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, &lib.artist).await;
                    Ok(())
                }
                Some(Kind::MediaBrowser) => {
                    media_browser::on_music_event(&self.base, &def.settings, None, true).await
                }
                // Telegram is not told of a rename.
                Some(Kind::Email | Kind::Telegram) | None => Ok(()),
            };
            self.base
                .deliver_to(def.id, &def.name, "OnRename", now, result)
                .await;
        }
    }

    /// `Handle(TrackFileRetaggedEvent)`, for the custom scripts and Emby
    /// alone: the other connections are not told yet
    /// (`upstream/lidarr-wontport.md`).
    pub async fn on_track_retag(&self, ev: &Retagged, now: DateTime<Utc>) {
        let defs: Vec<_> = self
            .available(now)
            .await
            .into_iter()
            .filter(|d| d.flag("onTrackRetag"))
            .filter(|d| d.is_script() || d.kind() == Some(Kind::MediaBrowser))
            .collect();
        if defs.is_empty() {
            return;
        }
        let file_id = ev.track_file_id;
        let loaded = self
            .base
            .db()
            .call(move |conn| {
                let Some(file) = store::track_files_where(conn, "WHERE f.id = ?1", [file_id])?.pop() else {
                    return Ok(None);
                };
                let tracks =
                    store::tracks_where(conn, "WHERE t.track_file_id = ?1 ORDER BY t.id", [file_id])?;
                let release = match tracks.first() {
                    Some(t) => store::get_release(conn, t.album_release_id)?,
                    None => None,
                };
                Ok(release.map(|release| (file, tracks, release)))
            })
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, file_id, "failed to load the re-tagged file");
                None
            });
        let Some((file, tracks, release)) = loaded else {
            return;
        };
        let Some(lib) = load(&self.base, ev.artist_id, vec![file.album_id]).await else {
            return;
        };
        let Some(album) = lib.albums.first() else { return };
        let application_url = self.application_url().await;
        for def in defs {
            if !def.handles(&lib.artist) {
                continue;
            }
            if !def.is_script() {
                let text = retag_message(&file.path, ev);
                let message = Some(("Track File Tags Updated", text.as_str()));
                let result = media_browser::on_music_event(&self.base, &def.settings, message, false).await;
                self.base
                    .deliver_to(def.id, &def.name, "OnTrackRetag", now, result)
                    .await;
                continue;
            }
            let build = |ctx: &Context<'_>| {
                Ok(custom_script::track_retag(
                    &lib, album, &release, &file, &tracks, ev, ctx,
                ))
            };
            self.run_script(&def, "OnTrackRetag", &application_url, build, now)
                .await;
        }
    }

    /// `Handle(DownloadFailedEvent)`.
    pub async fn on_download_failure(&self, info: &DownloadFailedInfo, now: DateTime<Utc>) {
        let Some(artist_id) = info.artist_id else {
            // `message.TrackedDownload.RemoteAlbum.Artist` with no tracked
            // download: each enabled connection records a failure.
            for def in self.available(now).await {
                if def.flag("onDownloadFailure") {
                    self.base
                        .deliver_to(
                            def.id,
                            &def.name,
                            "OnDownloadFailure",
                            now,
                            Err("Object reference not set to an instance of an object.".into()),
                        )
                        .await;
                }
            }
            return;
        };
        let Some(lib) = load(&self.base, artist_id, Vec::new()).await else {
            return;
        };
        let application_url = self.application_url().await;
        for def in self.available(now).await {
            if !def.flag("onDownloadFailure") || !def.handles(&lib.artist) {
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let name = if settings.author.trim().is_empty() {
                        self.base.identity().instance_name
                    } else {
                        settings.author.clone()
                    };
                    let e = json!({
                        "author": {"name": name, "icon_url": ICON_URL},
                        "description": info.message,
                        "title": info.source_title,
                        "text": info.message,
                        "color": COLOR_DANGER,
                    });
                    let content = format!("Download Failed: {}", info.message);
                    let p = payload(&settings, Some(&content), Some(vec![e]));
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let mut o = webhook_base("DownloadFailure", &self.base, &application_url);
                    o.set("quality", json!(quality_name(&info.quality)));
                    o.set("qualityVersion", json!(info.quality.version));
                    o.set("releaseTitle", json!(info.source_title));
                    o.opt("downloadClient", info.download_client.clone());
                    o.opt("downloadId", info.download_id.clone());
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::Email) => {
                    email::send(&self.base, &def.settings, "Download Failed", &info.message).await
                }
                Some(Kind::Telegram) => {
                    telegram::send(&self.base, &def.settings, "Download Failed", &info.message).await
                }
                _ => Ok(()),
            };
            self.base
                .deliver_to(def.id, &def.name, "OnDownloadFailure", now, result)
                .await;
        }
    }

    /// `Handle(ArtistAddCompletedEvent)`: the artist's name as the message.
    pub async fn on_artist_add(&self, artist_id: i64, now: DateTime<Utc>) {
        let Some(lib) = load(&self.base, artist_id, Vec::new()).await else {
            return;
        };
        let name = lib.artist.metadata.name.clone();
        self.on_artist_message(
            &lib,
            "onArtistAdd",
            "OnArtistAdd",
            "Artist Added",
            &name,
            None,
            now,
        )
        .await;
        self.process_queue(now).await;
    }

    /// `Handle(ArtistsDeletedEvent)`, for an artist read before its rows
    /// went.
    pub async fn on_artist_delete(&self, artist: &Artist, deleted_files: bool, now: DateTime<Utc>) {
        let lib = library_of(&self.base, artist).await;
        let message = if deleted_files {
            "Artist removed and all files were deleted"
        } else {
            "Artist removed, files were not deleted"
        };
        self.on_artist_message(
            &lib,
            "onArtistDelete",
            "OnArtistDelete",
            "Artist Deleted",
            message,
            Some((None, deleted_files)),
            now,
        )
        .await;
        self.process_queue(now).await;
    }

    /// `Handle(AlbumDeletedEvent)`, for an album and its artist read before
    /// the album's rows went.
    pub async fn on_album_delete(
        &self,
        album: &Album,
        artist: &Artist,
        deleted_files: bool,
        now: DateTime<Utc>,
    ) {
        let lib = library_of(&self.base, artist).await;
        let message = if deleted_files {
            "Album removed and all files were deleted"
        } else {
            "Album removed, files were not deleted"
        };
        self.on_artist_message(
            &lib,
            "onAlbumDelete",
            "OnAlbumDelete",
            "Album Deleted",
            message,
            Some((Some(album), deleted_files)),
            now,
        )
        .await;
        self.process_queue(now).await;
    }

    /// The three artist events: a Discord embed of the name (or the
    /// album's title) and the message, Telegram's and Emby's text of both,
    /// the webhook's artist (and album), the media servers updated (Plex,
    /// on a delete, only when the files went).
    #[allow(clippy::too_many_arguments)]
    async fn on_artist_message(
        &self,
        lib: &Library,
        flag: &str,
        event: &'static str,
        content: &str,
        message: &str,
        deleted: Option<(Option<&Album>, bool)>,
        now: DateTime<Utc>,
    ) {
        let application_url = self.application_url().await;
        // The name of what was added; that of what went, and what became of
        // its files.
        let name = match deleted {
            Some((Some(album), _)) => &album.title,
            _ => &lib.artist.metadata.name,
        };
        let text = match deleted {
            Some(_) => format!("{name} - {message}"),
            None => name.clone(),
        };
        for def in self.available(now).await {
            if !def.flag(flag) || !def.handles(&lib.artist) {
                continue;
            }
            let album = deleted.and_then(|(a, _)| a);
            if def.is_script() {
                let build = |ctx: &Context<'_>| {
                    Ok(match (deleted, album) {
                        (None, _) => custom_script::artist_add(lib, ctx),
                        (Some((_, files)), None) => custom_script::artist_delete(lib, files, ctx),
                        (Some((_, files)), Some(a)) => custom_script::album_delete(lib, a, files, ctx),
                    })
                };
                self.run_script(&def, event, &application_url, build, now).await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    let settings = base_discord::Settings::for_app(&def.settings, crate::Personality::Lidarr);
                    let title = album.map_or(lib.artist.metadata.name.as_str(), |a| a.title.as_str());
                    // `Embed.Color` is an int: 0 when not set.
                    let e = json!({"title": title, "description": message, "color": 0});
                    let p = payload(&settings, Some(content), Some(vec![e]));
                    send(self.base.http(), &settings, &p)
                        .await
                        .map_err(send_error_message)
                }
                Some(Kind::Webhook) => {
                    let settings = base_webhook::Settings::from_value(&def.settings);
                    let identity = self.base.identity();
                    let kind = match (deleted, album) {
                        (None, _) => "ArtistAdd",
                        (Some(_), None) => "ArtistDelete",
                        (Some(_), Some(_)) => "AlbumDelete",
                    };
                    let mut o = webhook_base(kind, &self.base, &application_url);
                    o.set("artist", webhook_artist(lib, &identity));
                    if let Some(a) = album {
                        o.set("album", webhook_album(a, &identity));
                    }
                    if let Some((_, files)) = deleted {
                        o.set("deletedFiles", json!(files));
                    }
                    base_webhook::send(self.base.http(), &settings, &o.done())
                        .await
                        .map_err(base_webhook::send_error_message)
                }
                Some(Kind::PlexServer) => {
                    if deleted.is_none_or(|(_, files)| files) {
                        self.plex_update_if_enabled(&def, &lib.artist).await;
                    }
                    Ok(())
                }
                Some(Kind::Email) => email::send(&self.base, &def.settings, content, &text).await,
                Some(Kind::Telegram) => telegram::send(&self.base, &def.settings, content, &text).await,
                Some(Kind::MediaBrowser) => {
                    let message = Some((content, text.as_str()));
                    media_browser::on_music_event(&self.base, &def.settings, message, true).await
                }
                None => Ok(()),
            };
            self.base.deliver_to(def.id, &def.name, event, now, result).await;
        }
    }

    /// `UpdateIfEnabled`: plex.tv pinged, the artist queued for its host.
    async fn plex_update_if_enabled(&self, def: &MusicNotificationDefinition, artist: &Artist) {
        let settings = PlexSettings::from_value(&def.settings);
        crate::notifications::plex::ping_plex_tv(&self.base, &settings.auth_token).await;
        if settings.update_library {
            tracing::debug!(
                "Scheduling library update for artist {} {}",
                artist.id,
                artist.metadata.name
            );
            let mut pending = self.plex_pending.lock().recover();
            let list = pending.entry(settings.host.clone()).or_default();
            if !list.iter().any(|a| a.id == artist.id) {
                list.push(artist.clone());
            }
        }
    }

    /// `ProcessQueue`: each Plex server's queued artists sent.
    pub async fn process_queue(&self, now: DateTime<Utc>) {
        let _one = self.flushing.lock().await;
        for def in self.definitions().await.unwrap_or_default() {
            if def.kind() != Some(Kind::PlexServer) || !def.active() {
                continue;
            }
            let settings = PlexSettings::from_value(&def.settings);
            let items = self
                .plex_pending
                .lock()
                .recover()
                .remove(&settings.host)
                .unwrap_or_default();
            if items.is_empty() || !settings.update_library {
                continue;
            }
            if let Err(e) = update_library(&self.base, &settings, &items, now).await {
                tracing::warn!(host = %settings.host, error = %e, "Failed to Update Plex host");
            }
        }
    }

    /// `NotificationFactory.Test(definition)`.
    pub async fn test(&self, def: &MusicNotificationDefinition, now: DateTime<Utc>) -> TestOutcome {
        if def.is_script() {
            let def = NotificationDefinition::from_provider(&def.provider);
            return self.base.test(&def, now).await;
        }
        let outcome = match def.kind() {
            Some(Kind::Discord) => {
                let base = crate::notifications::NotificationDefinition::from_provider(&def.provider);
                base_discord::test(self.base.http(), &base, &self.base.identity(), now).await
            }
            Some(Kind::Webhook) => {
                let settings = base_webhook::Settings::from_value(&def.settings);
                let application_url = self.application_url().await;
                let mut o = webhook_base("Test", &self.base, &application_url);
                o.set(
                    "artist",
                    json!({"id": 1, "name": "Test Name", "path": "C:\\testpath", "mbId": "aaaaa-aaa-aaaa-aaaaaa", "tags": ["test-tag"]}),
                );
                o.set("albums", json!([{"id": 123, "title": "Test title"}]));
                match base_webhook::send(self.base.http(), &settings, &o.done()).await {
                    Ok(()) => TestOutcome::Failures(Vec::new()),
                    // `WebhookException`'s message, "Unable to post to webhook: …".
                    Err(crate::notifications::SendError::Status(_, m)) => {
                        TestOutcome::Failures(vec![ValidationFailure::error("Url", &m)])
                    }
                    Err(crate::notifications::SendError::Transport(m)) => TestOutcome::Error(m),
                }
            }
            Some(Kind::PlexServer) => {
                crate::notifications::plex::test_for(
                    &self.base,
                    &PlexSettings::from_value(&def.settings),
                    "artist",
                    "At least one Music library is required",
                )
                .await
            }
            Some(Kind::Email) => email::test(&self.base, &def.settings).await,
            Some(Kind::Telegram) => telegram::test(&self.base, &def.settings).await,
            Some(Kind::MediaBrowser) => media_browser::test(&self.base, &def.settings).await,
            None => TestOutcome::Failures(vec![ValidationFailure::error(
                "",
                &format!(
                    "Test was aborted due to an error: Unarr does not drive {} notifications yet",
                    def.implementation
                ),
            )]),
        };
        self.base
            .record_test(def.id, def.kind().is_some(), &outcome, now)
            .await;
        outcome
    }
}

/// `GetTrackRetagMessage`: the file and each tag's value before and after.
fn retag_message(path: &str, ev: &Retagged) -> String {
    let value = |v: &Option<String>| match v.as_deref() {
        Some(v) if !v.trim().is_empty() => v.to_string(),
        _ => "<missing>".to_string(),
    };
    let changes: Vec<String> = ev
        .changes
        .iter()
        .map(|(tag, old, new)| format!("{tag}: {} ? {}", value(old), value(new)))
        .collect();
    format!("{path}:\n{}", changes.join("\n"))
}

/// `GetLinksString`.
fn links(artist: &Artist) -> String {
    format!(
        "[MusicBrainz](https://musicbrainz.org/artist/{})",
        artist.metadata.foreign_artist_id
    )
}

/// `PlexServerService.UpdateLibrary(artists)`: the version, the artist
/// sections, then each artist's folder.
async fn update_library(
    notifier: &Notifier,
    settings: &PlexSettings,
    artists: &[Artist],
    now: DateTime<Utc>,
) -> Result<(), PlexError> {
    tracing::debug!("Sending Update Request to Plex Server");
    let version = cached_version(notifier, settings, now).await?;
    validate_version_for(&version, "Lidarr")?;
    let sections = sections_of(notifier, settings, "artist").await?;
    let root_folders = notifier
        .db()
        .call(|conn| crate::store::catalog::list_root_folders(conn))
        .await
        .unwrap_or_default();
    for artist in artists {
        update_sections_for(
            notifier,
            settings,
            artist.path.trim_end_matches(['/', '\\']),
            &sections,
            &root_folders,
            "Music",
            false,
        )
        .await?;
    }
    Ok(())
}

/// The quality name a grab message carries.
pub fn quality_name(q: &QualityModel) -> &'static str {
    crate::music::quality::by_id(q.quality_id).name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::model::ProviderKind;
    use crate::notifications::Identity;

    /// A local server answering every request with `status`.
    async fn answering(status: u16) -> (String, u16) {
        let app = axum::Router::new()
            .fallback(move || async move { axum::http::StatusCode::from_u16(status).unwrap() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://127.0.0.1:{port}"), port)
    }

    fn definition(id: i64, implementation: &str, settings: Value) -> MusicNotificationDefinition {
        MusicNotificationDefinition::from_provider(&Provider {
            kind: ProviderKind::Notification,
            id,
            name: implementation.into(),
            implementation: implementation.into(),
            config_contract: format!("{implementation}Settings"),
            settings,
            tags: Vec::new(),
            attributes: json!({}),
        })
    }

    fn failures(outcome: TestOutcome) -> Vec<(String, String)> {
        match outcome {
            TestOutcome::Failures(f) => f
                .into_iter()
                .map(|f| (f.property_name, f.error_message))
                .collect(),
            TestOutcome::Error(e) => panic!("an error, not failures: {e}"),
        }
    }

    /// Lidarr 3.1.6.5079's `Test` of each connection, when the far end
    /// refuses: `Discord.TestMessage`, `Webhook.SendWebhookTest` and
    /// `PlexServerService.Test` word their failures as here.
    #[tokio::test]
    async fn failed_tests_read_as_lidarr_words_them() {
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 12, 21, 10, 0, 0).unwrap();
        let identity = Identity {
            instance_name: "Jukebox".into(),
            app_name: "Lidarr".into(),
            ..Identity::default()
        };
        let db = Db::open_in_memory_for(crate::Personality::Lidarr).unwrap();
        let base = Notifier::new(db, identity, now);
        base.set_upstreams(crate::metadata::Upstreams::mock("http://127.0.0.1:9"));
        let n = MusicNotifier::new(Arc::new(base));
        let (refusing, refusing_port) = answering(500).await;
        let (_, unauthorized_port) = answering(401).await;

        let discord = definition(1, "Discord", json!({"webHookUrl": format!("{refusing}/hook")}));
        assert_eq!(
            failures(n.test(&discord, now).await),
            [("Unable to post".to_string(), "Unable to post payload".to_string())]
        );
        let webhook = definition(
            2,
            "Webhook",
            json!({"url": format!("{refusing}/hook"), "method": 1}),
        );
        let got = failures(n.test(&webhook, now).await);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "Url");
        assert!(
            got[0].1.starts_with("Unable to post to webhook: "),
            "{}",
            got[0].1
        );

        let plex = |id, port: u16| {
            definition(
                id,
                "PlexServer",
                json!({"host": "127.0.0.1", "port": port, "authToken": ""}),
            )
        };
        assert_eq!(
            failures(n.test(&plex(3, unauthorized_port), now).await),
            [(
                "AuthToken".to_string(),
                "Invalid authentication token".to_string()
            )]
        );
        assert_eq!(
            failures(n.test(&plex(4, refusing_port), now).await),
            [(
                "Host".to_string(),
                "Unable to connect to Plex Media Server. Status Code: InternalServerError".to_string()
            )]
        );
    }
}
