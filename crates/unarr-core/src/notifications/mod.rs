//! Notifications, after the originals' `NotificationService`,
//! `NotificationFactory` and `NotificationStatusService`: the stored
//! connections of kind Notification, which of them a given event reaches
//! (its `on*` flag, its tags against the series', the back-off of one that
//! keeps failing) and the implementations Unarr drives: Discord, a generic
//! webhook, email, Telegram, a Plex Media Server, Emby or Jellyfin, and a custom
//! script. Other implementations are stored and listed as the originals
//! would, but send nothing.
//!
//! The runtime hands the events over as they happen: a grab, the import
//! pipeline's events (`EpisodeImportedEvent`, `DownloadCompletedEvent`,
//! `EpisodeFileDeletedEvent`, `SeriesRenamedEvent`,
//! `ManualInteractionRequiredEvent`) and the health verdicts. The updates
//! of Plex, Emby and Jellyfin are queued per server and flushed on `ProcessQueue`, as the originals
//! do on `DownloadsProcessedEvent`, `DeleteCompletedEvent`,
//! `RenameCompletedEvent` and `HealthCheckCompleteEvent`.

pub mod custom_script;
pub mod discord;
pub mod email;
pub mod media_browser;
pub mod plex;
pub mod script;
pub mod telegram;
pub mod webhook;

use crate::sync::Recover;
use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::db::Db;
use crate::decision::RemoteEpisode;
use crate::downloadclients::{DownloadClientDefinition, ItemClientInfo};
use crate::downloads::TrackedDownload;
use crate::health::{HealthCheck, HealthType};
use crate::indexers::status;
use crate::mediafiles::events::EpisodeFileRenamed;
use crate::mediafiles::local::{DeleteReason, DeletedEpisodeFile, GrabbedRelease};
use crate::mediafiles::ImportEvent;
use crate::model::{Episode, EpisodeFile, Provider, ProviderKind, QualityModel, Series, SeriesType, Tag};
use crate::store;
use crate::store::provider_status::ProviderStatus;
use crate::validation::ValidationFailure;
use media_browser::UpdateType;

/// `NotificationBase`'s titles of the events every application has.
pub(crate) const HEALTH_ISSUE_TITLE: &str = "Health Check Failure";
pub(crate) const HEALTH_RESTORED_TITLE: &str = "Health Check Restored";
pub(crate) const APPLICATION_UPDATE_TITLE: &str = "Application Updated";

const KIND: ProviderKind = ProviderKind::Notification;

/// The implementations every personality sends through. Custom scripts
/// are apart ([`NotificationDefinition::is_script`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Discord,
    Webhook,
    PlexServer,
    Email,
    Telegram,
    /// Emby and Jellyfin.
    MediaBrowser,
}

impl Kind {
    pub fn from_implementation(name: &str) -> Option<Kind> {
        match name {
            "Discord" => Some(Kind::Discord),
            "Webhook" => Some(Kind::Webhook),
            "PlexServer" => Some(Kind::PlexServer),
            "Email" => Some(Kind::Email),
            "Telegram" => Some(Kind::Telegram),
            "MediaBrowser" => Some(Kind::MediaBrowser),
            _ => None,
        }
    }
}

/// `NotificationDefinition`: a stored connection with its event flags.
#[derive(Debug, Clone, PartialEq)]
pub struct NotificationDefinition {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    pub settings: Value,
    pub tags: Vec<i64>,
    pub on_grab: bool,
    pub on_download: bool,
    pub on_upgrade: bool,
    pub on_import_complete: bool,
    pub on_rename: bool,
    pub on_series_add: bool,
    pub on_series_delete: bool,
    pub on_episode_file_delete: bool,
    pub on_episode_file_delete_for_upgrade: bool,
    pub on_health_issue: bool,
    pub on_health_restored: bool,
    pub on_application_update: bool,
    pub on_manual_interaction_required: bool,
    pub include_health_warnings: bool,
    /// Prowlarr's: a grab made from its own search counts too.
    pub include_manual_grabs: bool,
}

/// The `on*` attributes a notification resource carries, in the originals'
/// order, with the default a missing one takes.
pub const FLAGS: &[&str] = &[
    "onGrab",
    "onDownload",
    "onUpgrade",
    "onImportComplete",
    "onRename",
    "onSeriesAdd",
    "onSeriesDelete",
    "onEpisodeFileDelete",
    "onEpisodeFileDeleteForUpgrade",
    "onHealthIssue",
    "onHealthRestored",
    "onApplicationUpdate",
    "onManualInteractionRequired",
    "includeHealthWarnings",
];

impl NotificationDefinition {
    pub fn from_provider(p: &Provider) -> NotificationDefinition {
        let flag = |name: &str| p.attributes[name].as_bool().unwrap_or(false);
        NotificationDefinition {
            id: p.id,
            name: p.name.clone(),
            implementation: p.implementation.clone(),
            settings: p.settings.clone(),
            tags: p.tags.clone(),
            on_grab: flag("onGrab"),
            on_download: flag("onDownload"),
            on_upgrade: flag("onUpgrade"),
            on_import_complete: flag("onImportComplete"),
            on_rename: flag("onRename"),
            on_series_add: flag("onSeriesAdd"),
            on_series_delete: flag("onSeriesDelete"),
            on_episode_file_delete: flag("onEpisodeFileDelete"),
            on_episode_file_delete_for_upgrade: flag("onEpisodeFileDeleteForUpgrade"),
            on_health_issue: flag("onHealthIssue"),
            on_health_restored: flag("onHealthRestored"),
            on_application_update: flag("onApplicationUpdate"),
            on_manual_interaction_required: flag("onManualInteractionRequired"),
            include_health_warnings: flag("includeHealthWarnings"),
            include_manual_grabs: flag("includeManualGrabs"),
        }
    }

    pub fn kind(&self) -> Option<Kind> {
        Kind::from_implementation(&self.implementation)
    }

    /// `NotificationDefinition.Enable`: any event flag set. `OnUpgrade`
    /// and `OnEpisodeFileDeleteForUpgrade` count only beside the flag they
    /// refine, which already counts.
    pub fn enabled(&self) -> bool {
        self.on_grab
            || self.on_download
            || self.on_import_complete
            || self.on_rename
            || self.on_series_add
            || self.on_series_delete
            || self.on_episode_file_delete
            || self.on_health_issue
            || self.on_health_restored
            || self.on_application_update
            || self.on_manual_interaction_required
    }

    /// Whether the connection runs a script.
    pub(crate) fn is_script(&self) -> bool {
        self.implementation == "CustomScript"
    }

    /// [`validate_settings`], by the rules Sonarr, Prowlarr and Lidarr
    /// share.
    pub fn validate_settings(&self) -> Vec<ValidationFailure> {
        validate_settings(crate::Personality::Sonarr, &self.implementation, &self.settings)
    }

    /// `ShouldHandleSeries`: no tags, or one in common with the series.
    fn handles(&self, series: &Series) -> bool {
        self.tags.is_empty() || self.tags.iter().any(|t| series.tags.contains(t))
    }

    /// `ShouldHandleHealthFailure`.
    fn handles_health(&self, check: &HealthCheck) -> bool {
        check.kind == HealthType::Error || (check.kind == HealthType::Warning && self.include_health_warnings)
    }
}

/// `definition.Settings.Validate()` for the implementations driven here;
/// the others' settings are stored as given.
pub(crate) fn validate_settings(
    personality: crate::Personality,
    implementation: &str,
    settings: &Value,
) -> Vec<ValidationFailure> {
    match Kind::from_implementation(implementation) {
        Some(Kind::Discord) => discord::Settings::from_value(settings).validate(),
        Some(Kind::Webhook) => webhook::Settings::from_value(settings).validate(),
        Some(Kind::PlexServer) => plex::Settings::from_value(settings).validate(),
        Some(Kind::Email) => email::Settings::from_value(settings).validate(),
        Some(Kind::Telegram) => telegram::Settings::from_value(settings).validate(personality),
        Some(Kind::MediaBrowser) => media_browser::Settings::from_value(settings).validate(personality),
        None if implementation == "CustomScript" => {
            custom_script::Settings::from_value(settings).validate(personality)
        }
        None => Vec::new(),
    }
}

/// `ProviderFactory.Active()`: a connection whose settings have errors
/// (`failures`, from `validate_settings`) is not used, for any event. The
/// originals say nothing of it. *Differs*: with a script's path empty or
/// not absolute, their validator throws, and no connection at all is used.
pub(crate) fn is_active(name: &str, failures: &[ValidationFailure]) -> bool {
    let Some(error) = failures.iter().find(|f| !f.is_warning) else {
        return true;
    };
    // The property alone: a message can hold a webhook's secret URL.
    tracing::debug!(notification = %name, setting = %error.property_name, "ignoring a notification with invalid settings");
    false
}

/// The originals' `ApplicationUpdateMessage`, built by their
/// `Handle(UpdateInstalledEvent)`: the application's name and the two
/// versions, Unarr's own (see `store::update_history`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationUpdateMessage {
    pub message: String,
    pub previous_version: String,
    pub new_version: String,
}

impl ApplicationUpdateMessage {
    pub fn new(app_name: &str, previous_version: &str, new_version: &str) -> ApplicationUpdateMessage {
        ApplicationUpdateMessage {
            message: format!("{app_name} updated from {previous_version} to {new_version}"),
            previous_version: previous_version.to_string(),
            new_version: new_version.to_string(),
        }
    }
}

/// What a test can end in: failures the API lists, or an error the
/// originals let escape (a connection that was refused, a name that does
/// not resolve), answered with a 500.
#[derive(Debug)]
pub enum TestOutcome {
    Failures(Vec<ValidationFailure>),
    Error(String),
}

/// Who this instance says it is: `InstanceName` for the payloads,
/// `UrlBase` for the cover URLs, the machine name Discord signs embeds
/// with when no author is configured.
#[derive(Debug, Clone)]
pub struct Identity {
    pub instance_name: String,
    pub url_base: String,
    pub machine_name: String,
    /// `BuildInfo.AppName` and `BuildInfo.Version`, which Plex is told.
    pub app_name: String,
    pub app_version: String,
    /// Where the series covers are, for the `lastWrite` of their URLs.
    pub media_cover_dir: Option<std::path::PathBuf>,
}

impl Default for Identity {
    fn default() -> Identity {
        Identity {
            instance_name: "Sonarr".into(),
            url_base: String::new(),
            machine_name: machine_name(),
            app_name: "Sonarr".into(),
            app_version: crate::pin::SONARR.version.into(),
            media_cover_dir: None,
        }
    }
}

static PINNED_MACHINE_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Pin the machine name Discord embeds carry; for the contract replay,
/// which compares against a recording made on another machine.
pub fn pin_machine_name(name: &str) {
    let _ = PINNED_MACHINE_NAME.set(name.to_string());
}

/// `Environment.MachineName`.
pub fn machine_name() -> String {
    if let Some(name) = PINNED_MACHINE_NAME.get() {
        return name.clone();
    }
    if let Ok(name) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")) {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

/// `GrabMessage`.
pub struct GrabMessage<'a> {
    pub series: &'a Series,
    pub episodes: &'a [Episode],
    pub remote: &'a RemoteEpisode,
    pub quality: QualityModel,
    pub download_client_name: &'a str,
    pub download_client_type: &'a str,
    pub download_id: Option<&'a str>,
}

/// `DownloadMessage`.
pub struct DownloadMessage<'a> {
    pub series: &'a Series,
    pub episodes: &'a [Episode],
    pub file: &'a EpisodeFile,
    pub old_files: &'a [DeletedEpisodeFile],
    pub source_path: &'a str,
    pub client: Option<&'a ItemClientInfo>,
    pub download_id: Option<&'a str>,
    pub release: Option<&'a GrabbedRelease>,
    pub custom_formats: &'a [crate::model::CustomFormat],
    pub custom_format_score: i64,
}

/// `ImportCompleteMessage`.
pub struct ImportCompleteMessage<'a> {
    pub series: &'a Series,
    pub episodes: &'a [Episode],
    pub files: &'a [EpisodeFile],
    pub client: Option<&'a ItemClientInfo>,
    pub download_id: Option<&'a str>,
    pub release: Option<&'a GrabbedRelease>,
    pub source_path: &'a str,
    pub source_title: Option<&'a str>,
    pub destination_path: String,
    pub release_group: Option<&'a str>,
    pub release_quality: QualityModel,
    /// `ParsedEpisodeInfo.FullSeason`, for the message's wording.
    pub full_season: bool,
}

/// `EpisodeDeleteMessage`.
pub struct DeleteMessage<'a> {
    pub series: &'a Series,
    pub episodes: &'a [Episode],
    pub file: &'a EpisodeFile,
    pub reason: DeleteReason,
}

/// `ManualInteractionRequiredMessage`.
pub struct ManualInteractionMessage<'a> {
    pub series: Option<&'a Series>,
    pub episodes: &'a [Episode],
    pub remote: Option<&'a RemoteEpisode>,
    pub quality: Option<QualityModel>,
    pub tracked: &'a TrackedDownload,
    pub release: Option<&'a GrabbedRelease>,
}

/// What the payload builders read besides the message: the series' tag
/// labels, the application URL and the instance's identity.
pub struct Context<'a> {
    pub identity: &'a Identity,
    pub application_url: &'a str,
    pub tags: &'a [Tag],
    pub now: DateTime<Utc>,
}

impl Context<'_> {
    /// `GetTagLabels`: the series' tag labels, sorted.
    pub fn tag_labels(&self, series: &Series) -> Vec<String> {
        let mut labels: Vec<String> = self
            .tags
            .iter()
            .filter(|t| series.tags.contains(&t.id) && !t.label.trim().is_empty())
            .map(|t| t.label.clone())
            .collect();
        labels.sort();
        labels
    }
}

/// `NotificationService` plus the status service: dispatches events to the
/// stored connections and remembers which keep failing.
pub struct Notifier {
    db: Db,
    http: reqwest::Client,
    /// Who sends: read at each send, as the originals read their
    /// configuration (a saved instance name shows at once).
    identity: std::sync::RwLock<Identity>,
    /// `PlexServerService._versionCache`: the version seen per host, for
    /// two hours.
    plex_versions: Mutex<HashMap<String, (String, DateTime<Utc>)>>,
    /// `MediaServerUpdateQueue`: the series whose Plex section awaits a
    /// refresh, per host, in the order they came.
    plex_pending: Mutex<HashMap<String, Vec<Series>>>,
    /// The same for Emby and Jellyfin, Radarr's movies included.
    media_browser: media_browser::Queue,
    /// `PlexTvService._cache`: when plex.tv was last pinged with each
    /// token; a day passes before the next ping.
    plex_tv_pings: Mutex<HashMap<String, std::time::Instant>>,
    /// Where plex.tv and Telegram are asked: the real hosts, or the mock of
    /// the tests and the replay (`set_upstreams`).
    upstreams: std::sync::RwLock<crate::metadata::Upstreams>,
    statuses: Statuses,
    scripts: script::Scripts,
}

/// `NotificationStatusService`: how the connections' sends went. A handle
/// of its own, for the scripts that end after their event was handled.
#[derive(Clone)]
pub(crate) struct Statuses {
    db: Db,
    /// The process start its grace period counts from.
    started_at: DateTime<Utc>,
    /// Prowlarr logs a grab that failed at Error, and the rest at Warn.
    grab_failure_is_error: bool,
}

impl Statuses {
    async fn status(&self, id: i64) -> Option<ProviderStatus> {
        self.db
            .call(move |conn| store::provider_status::provider_status(conn, KIND, id))
            .await
            .ok()
    }

    async fn store_status(&self, id: i64, status: ProviderStatus) {
        if let Err(e) = self
            .db
            .call(move |conn| store::provider_status::upsert_provider_status(conn, KIND, id, &status))
            .await
        {
            tracing::error!(notification = id, error = %e, "failed to store the notification status");
        }
    }

    async fn record_success(&self, id: i64) {
        if id <= 0 {
            return;
        }
        let Some(mut s) = self.status(id).await else {
            return;
        };
        if status::record_success(&mut s) {
            self.store_status(id, s).await;
        }
    }

    async fn record_failure(&self, id: i64, now: DateTime<Utc>) {
        if id <= 0 {
            return;
        }
        let Some(mut s) = self.status(id).await else {
            return;
        };
        status::record_failure_with(&mut s, now, Duration::zero(), true, &policy(self.started_at));
        self.store_status(id, s).await;
    }

    async fn deliver_to(
        &self,
        id: i64,
        name: &str,
        what: &str,
        now: DateTime<Utc>,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => self.record_success(id).await,
            Err(e) => {
                self.record_failure(id, now).await;
                if self.grab_failure_is_error && what == "OnGrab" {
                    tracing::error!(notification = %name, error = %e, "unable to send {what} notification");
                } else {
                    tracing::warn!(notification = %name, error = %e, "unable to send {what} notification");
                }
            }
        }
    }
}

/// `NotificationStatusService`: five levels at most, no block within five
/// minutes of the first failure.
fn policy(started_at: DateTime<Utc>) -> status::Policy {
    status::Policy {
        max_level: 5,
        minimum_time_since_initial_failure: Duration::minutes(5),
        started_at: Some(started_at),
    }
}

impl Notifier {
    /// Over the process-wide client that follows no redirect: the
    /// originals' notifications go out through `HttpRequestBuilder`, whose
    /// `AllowAutoRedirect` is off, so a 3xx answer is the answer.
    pub fn new(db: Db, identity: Identity, started_at: DateTime<Utc>) -> Notifier {
        Self::with_client(db, crate::http::no_redirect().clone(), identity, started_at)
    }

    pub fn with_client(
        db: Db,
        http: reqwest::Client,
        identity: Identity,
        started_at: DateTime<Utc>,
    ) -> Notifier {
        Notifier {
            statuses: Statuses {
                db: db.clone(),
                started_at,
                grab_failure_is_error: identity.app_name == "Prowlarr",
            },
            scripts: script::Scripts::default(),
            db,
            http,
            identity: std::sync::RwLock::new(identity),
            plex_versions: Mutex::new(HashMap::new()),
            plex_pending: Mutex::new(HashMap::new()),
            media_browser: media_browser::Queue::default(),
            plex_tv_pings: Mutex::new(HashMap::new()),
            upstreams: std::sync::RwLock::new(crate::metadata::Upstreams::real()),
        }
    }

    /// Ask plex.tv and Telegram through `upstreams`, as the metadata hosts
    /// are.
    pub fn set_upstreams(&self, upstreams: crate::metadata::Upstreams) {
        *self.upstreams.write().recover() = upstreams;
    }

    /// The URL to ask for `url`, an absolute one of plex.tv or Telegram.
    pub(crate) fn upstream_url(&self, url: &str) -> String {
        self.upstreams.read().recover().url(url)
    }

    /// Whether plex.tv is due a ping with `token`, which then counts as
    /// pinged for a day, whatever plex.tv answers: the original caches the
    /// result of the ping, a failure included.
    pub(crate) fn plex_tv_ping_due(&self, token: &str) -> bool {
        let mut pings = self.plex_tv_pings.lock().recover();
        let now = std::time::Instant::now();
        match pings.get(token) {
            Some(at) if now.duration_since(*at) < std::time::Duration::from_secs(24 * 3600) => false,
            _ => {
                pings.insert(token.to_string(), now);
                true
            }
        }
    }

    /// `ShouldByPassValidationError` for `host`, by the certificate setting
    /// saved in this personality's database.
    pub(crate) async fn certificate_let_through(&self, host: &str) -> bool {
        let outbound = self.db.call(|conn| crate::outbound::Outbound::load(conn)).await;
        let handle = crate::outbound::Handle::default();
        handle.set(outbound.unwrap_or_default());
        handle.lets_through(host)
    }

    pub fn identity(&self) -> Identity {
        self.identity.read().recover().clone()
    }

    /// `InstanceName` saved in Settings > General.
    pub fn set_instance_name(&self, name: &str) {
        self.identity.write().recover().instance_name = name.to_string();
    }

    /// The stored connections of kind Notification, by id.
    pub(crate) async fn providers(&self) -> anyhow::Result<Vec<Provider>> {
        self.db
            .call(|conn| store::providers::list_providers(conn, KIND))
            .await
    }

    /// `NotificationStatusService.GetBlockedProviders`: the ids in back-off
    /// at `now`.
    pub(crate) async fn blocked(&self, now: DateTime<Utc>) -> Vec<i64> {
        self.db
            .call(|conn| store::provider_status::provider_statuses(conn, KIND))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, s)| s.is_disabled(now))
            .map(|(id, _)| id)
            .collect()
    }

    /// Every stored notification, by id.
    pub async fn definitions(&self) -> anyhow::Result<Vec<NotificationDefinition>> {
        Ok(self
            .providers()
            .await?
            .iter()
            .map(NotificationDefinition::from_provider)
            .collect())
    }

    /// `GetAvailableProviders` through `FilterBlockedNotifications`: the
    /// enabled ones with valid settings, not in back-off when
    /// `filter_blocked`.
    pub(crate) async fn available(
        &self,
        now: DateTime<Utc>,
        filter_blocked: bool,
    ) -> Vec<NotificationDefinition> {
        let defs = match self.definitions().await {
            Ok(defs) => defs,
            Err(e) => {
                tracing::error!(error = %e, "failed to load the notifications");
                return Vec::new();
            }
        };
        let blocked: Vec<i64> = if filter_blocked {
            self.blocked(now).await
        } else {
            Vec::new()
        };
        defs.into_iter()
            .filter(|d| d.enabled() && is_active(&d.name, &d.validate_settings()))
            .filter(|d| {
                if blocked.contains(&d.id) {
                    tracing::debug!(notification = %d.name, "temporarily ignoring notification due to recent failures");
                    false
                } else {
                    true
                }
            })
            .collect()
    }

    pub(crate) async fn context_parts(&self) -> (String, Vec<Tag>) {
        self.db
            .call(|conn| {
                Ok((
                    store::config::config(conn, "ApplicationUrl")?.unwrap_or_default(),
                    store::catalog::list_tags(conn)?,
                ))
            })
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "failed to load the notification context");
                (String::new(), Vec::new())
            })
    }

    pub async fn record_success(&self, id: i64) {
        self.statuses.record_success(id).await;
    }

    pub async fn record_failure(&self, id: i64, now: DateTime<Utc>) {
        self.statuses.record_failure(id, now).await;
    }

    /// Send through one connection and record the outcome, as each of the
    /// originals' handlers does per notification.
    pub(crate) async fn deliver(
        &self,
        def: &NotificationDefinition,
        what: &str,
        now: DateTime<Utc>,
        result: Result<(), String>,
    ) {
        self.deliver_to(def.id, &def.name, what, now, result).await;
    }

    /// The same for a connection known by its id and name.
    pub(crate) async fn deliver_to(
        &self,
        id: i64,
        name: &str,
        what: &str,
        now: DateTime<Utc>,
        result: Result<(), String>,
    ) {
        self.statuses.deliver_to(id, name, what, now, result).await;
    }

    /// Run a connection's script for an event, or record why there is
    /// nothing to run it with. How the run went is recorded when it ends
    /// (`script::Scripts::send`).
    pub(crate) async fn run_script(
        &self,
        def: &NotificationDefinition,
        what: &'static str,
        variables: Result<script::Variables, String>,
        now: DateTime<Utc>,
    ) {
        self.run_script_of(def.id, &def.name, &def.settings, what, variables, now)
            .await;
    }

    /// The same for a connection known by its id, name and settings.
    /// Gives `false` when it is known to have failed.
    pub(crate) async fn run_script_of(
        &self,
        id: i64,
        name: &str,
        settings: &Value,
        what: &'static str,
        variables: Result<script::Variables, String>,
        now: DateTime<Utc>,
    ) -> bool {
        match variables {
            Ok(variables) => {
                let job = Self::script_job(id, name, settings, what, variables, now);
                self.scripts.send(&self.statuses, job).await
            }
            Err(e) => {
                self.deliver_to(id, name, what, now, Err(e)).await;
                false
            }
        }
    }

    /// The same for an event that a request waits for
    /// (`script::Scripts::send_in_request`).
    pub(crate) async fn run_script_in_request(
        &self,
        def: &NotificationDefinition,
        what: &'static str,
        variables: script::Variables,
        now: DateTime<Utc>,
    ) {
        let job = Self::script_job(def.id, &def.name, &def.settings, what, variables, now);
        self.scripts.send_in_request(&self.statuses, job).await;
    }

    fn script_job(
        id: i64,
        name: &str,
        settings: &Value,
        what: &'static str,
        variables: script::Variables,
        now: DateTime<Utc>,
    ) -> script::Job {
        script::Job {
            id,
            name: name.to_string(),
            path: custom_script::Settings::from_value(settings).path,
            what,
            variables,
            now,
        }
    }

    /// `Handle(EpisodeGrabbedEvent)`.
    pub async fn on_grab(
        &self,
        remote: &RemoteEpisode,
        client: &DownloadClientDefinition,
        download_id: Option<&str>,
        now: DateTime<Utc>,
    ) {
        let Some(series) = remote.series.as_ref() else {
            return;
        };
        let quality = remote
            .parsed
            .as_ref()
            .map(|p| p.quality.quality)
            .unwrap_or_default();
        let message = GrabMessage {
            series,
            episodes: &remote.episodes,
            remote,
            quality,
            download_client_name: &client.name,
            download_client_type: client.kind.display_name(),
            download_id,
        };
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        let text = episode_message(series, &remote.episodes, &quality);
        for def in self.available(now, true).await {
            if !def.on_grab || !def.handles(series) {
                continue;
            }
            if def.is_script() {
                self.run_script(&def, "OnGrab", custom_script::grab(&message, &ctx), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_grab(&self.http, &def, &message, &ctx).await,
                Some(Kind::Webhook) => webhook::on_grab(&self.http, &def, &message, &ctx).await,
                Some(Kind::Email) => {
                    email::send(
                        self,
                        &def.settings,
                        "Episode Grabbed",
                        &format!("{text} sent to queue."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send_series(self, &def.settings, "Episode Grabbed", &text, Some(series)).await
                }
                Some(Kind::MediaBrowser) => {
                    media_browser::on_event(self, &def.settings, "Episode Grabbed", &text, None).await
                }
                _ => Ok(()),
            };
            self.deliver(&def, "OnGrab", now, result).await;
        }
    }

    /// The import pipeline's events, in order, through the originals'
    /// synchronous handlers.
    pub async fn on_import_events(&self, events: &[ImportEvent], now: DateTime<Utc>) {
        for e in events {
            match e {
                ImportEvent::EpisodeImported(ev) => {
                    if !ev.new_download {
                        continue;
                    }
                    let Some(series) = ev.local.series.as_ref() else {
                        continue;
                    };
                    let message = DownloadMessage {
                        series,
                        episodes: &ev.local.episodes,
                        file: &ev.file,
                        old_files: &ev.old_files,
                        source_path: &ev.local.path,
                        client: ev.client.as_ref(),
                        download_id: ev.download_id.as_deref(),
                        release: ev.local.release.as_ref(),
                        custom_formats: &ev.local.custom_formats,
                        custom_format_score: ev.local.custom_format_score,
                    };
                    self.on_download(&message, now).await;
                }
                ImportEvent::DownloadCompleted(ev) => {
                    let Some(remote) = ev.tracked.remote.as_ref() else {
                        continue;
                    };
                    let Some(series) = remote.series.as_ref() else {
                        continue;
                    };
                    let parsed = remote.parsed.clone().unwrap_or_default();
                    let paths: Vec<String> = ev
                        .files
                        .iter()
                        .map(|f| crate::mediafiles::join(&series.path, &f.relative_path))
                        .collect();
                    let source_path = ev
                        .tracked
                        .import_item
                        .as_ref()
                        .or(Some(&ev.tracked.item))
                        .and_then(|i| i.output_path.clone())
                        .unwrap_or_default();
                    let message = ImportCompleteMessage {
                        series,
                        episodes: &remote.episodes,
                        files: &ev.files,
                        client: Some(&ev.tracked.item.client),
                        download_id: Some(ev.tracked.download_id()),
                        release: ev.release.as_ref(),
                        source_path: &source_path,
                        source_title: None,
                        destination_path: crate::mediafiles::longest_common_path(&paths),
                        release_group: parsed.release_group.as_deref(),
                        release_quality: parsed.quality.quality,
                        full_season: parsed.full_season,
                    };
                    self.on_import_complete(&message, now).await;
                }
                ImportEvent::UntrackedDownloadCompleted(ev) => {
                    // The original's handler reads the release's quality,
                    // which a path that did not parse leaves null: it
                    // throws and nothing is sent (the long list's manual
                    // import of a hash-named file, recorded).
                    let Some(parsed) = ev.parsed.clone() else {
                        tracing::debug!(
                            "no Import Complete notification: the imported files name no release"
                        );
                        continue;
                    };
                    let paths: Vec<String> = ev
                        .files
                        .iter()
                        .map(|f| crate::mediafiles::join(&ev.series.path, &f.relative_path))
                        .collect();
                    let message = ImportCompleteMessage {
                        series: &ev.series,
                        episodes: &ev.episodes,
                        files: &ev.files,
                        client: None,
                        download_id: None,
                        release: None,
                        source_path: &ev.source_path,
                        source_title: Some(&parsed.release_title),
                        destination_path: crate::mediafiles::longest_common_path(&paths),
                        release_group: parsed.release_group.as_deref(),
                        release_quality: parsed.quality.quality,
                        full_season: parsed.full_season,
                    };
                    self.on_import_complete(&message, now).await;
                }
                ImportEvent::EpisodeFileDeleted(ev) => {
                    if ev.episodes.is_empty() {
                        tracing::trace!("skipping notification for deleted file without an episode");
                        continue;
                    }
                    let message = DeleteMessage {
                        series: &ev.series,
                        episodes: &ev.episodes,
                        file: &ev.file,
                        reason: ev.reason,
                    };
                    self.on_episode_file_delete(&message, now).await;
                }
                ImportEvent::SeriesRenamed { renamed, .. } => {
                    if let Some(first) = renamed.first() {
                        self.on_rename(&first.series, renamed, now).await;
                    }
                }
                ImportEvent::ManualInteractionRequired(ev) => {
                    let remote = ev.tracked.remote.as_ref();
                    let series = remote.and_then(|r| r.series.as_deref());
                    let episodes: &[Episode] = remote.map(|r| &*r.episodes).unwrap_or(&[]);
                    let quality = remote.and_then(|r| r.parsed.as_ref()).map(|p| p.quality.quality);
                    let message = ManualInteractionMessage {
                        series,
                        episodes,
                        remote,
                        quality,
                        tracked: &ev.tracked,
                        release: ev.release.as_ref(),
                    };
                    self.on_manual_interaction_required(&message, now).await;
                }
                ImportEvent::DeleteCompleted => self.process_queue(now).await,
                ImportEvent::EpisodeImportFailed(_)
                | ImportEvent::EpisodeFileRenamed(_)
                | ImportEvent::SeriesScanned { .. }
                | ImportEvent::SeriesScanSkipped { .. }
                | ImportEvent::FolderImported { .. }
                | ImportEvent::RescanRequested { .. } => {}
            }
        }
    }

    /// `Handle(SeriesAddCompletedEvent)`: the series once it was added,
    /// refreshed and scanned.
    pub async fn on_series_add(&self, series: &Series, now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        for def in self.available(now, true).await {
            if !def.on_series_add || !def.handles(series) {
                continue;
            }
            if def.is_script() {
                self.run_script(&def, "OnSeriesAdd", custom_script::series_add(series, &ctx), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_series_add(&self.http, &def, series, &ctx).await,
                Some(Kind::Webhook) => webhook::on_series_add(&self.http, &def, series, &ctx).await,
                Some(Kind::Email) => email::send(self, &def.settings, "Series Added", &series.title).await,
                Some(Kind::Telegram) => {
                    telegram::send_series(self, &def.settings, "Series Added", &series.title, Some(series))
                        .await
                }
                Some(Kind::MediaBrowser) => {
                    let update = Some((series.into(), UpdateType::Created));
                    media_browser::on_event(self, &def.settings, "Series Added", &series.title, update).await
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, series).await;
                    Ok(())
                }
                None => Ok(()),
            };
            self.deliver(&def, "OnSeriesAdd", now, result).await;
        }
    }

    /// `Handle(SeriesDeletedEvent)`: one message per series; Plex updates
    /// its library when the files went.
    pub async fn on_series_delete(&self, series: &[Series], deleted_files: bool, now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        for one in series {
            let text = format!(
                "{} - {}",
                one.title,
                if deleted_files {
                    "Series removed and all files were deleted"
                } else {
                    "Series removed, files were not deleted"
                }
            );
            for def in self.available(now, true).await {
                if !def.on_series_delete || !def.handles(one) {
                    continue;
                }
                if def.is_script() {
                    self.run_script(
                        &def,
                        "OnSeriesDelete",
                        custom_script::series_delete(one, deleted_files, &ctx),
                        now,
                    )
                    .await;
                    continue;
                }
                let result = match def.kind() {
                    Some(Kind::Discord) => {
                        discord::on_series_delete(&self.http, &def, one, deleted_files, &ctx).await
                    }
                    Some(Kind::Webhook) => {
                        webhook::on_series_delete(&self.http, &def, one, deleted_files, &ctx).await
                    }
                    Some(Kind::Email) => email::send(self, &def.settings, "Series Deleted", &text).await,
                    Some(Kind::Telegram) => {
                        telegram::send_series(self, &def.settings, "Series Deleted", &text, Some(one)).await
                    }
                    Some(Kind::MediaBrowser) => {
                        let update = Some((one.into(), UpdateType::Deleted));
                        media_browser::on_event(self, &def.settings, "Series Deleted", &text, update).await
                    }
                    Some(Kind::PlexServer) => {
                        if deleted_files {
                            self.plex_update_if_enabled(&def, one).await;
                        }
                        Ok(())
                    }
                    None => Ok(()),
                };
                self.deliver(&def, "OnSeriesDelete", now, result).await;
            }
        }
    }

    /// `Handle(EpisodeImportedEvent)`.
    async fn on_download(&self, message: &DownloadMessage<'_>, now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        let text = episode_message(message.series, message.episodes, &message.file.quality);
        for def in self.available(now, true).await {
            if !def.on_download || !def.handles(message.series) {
                continue;
            }
            if !message.old_files.is_empty() && !def.on_upgrade {
                continue;
            }
            if def.is_script() {
                self.run_script(&def, "OnDownload", custom_script::download(message, &ctx), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_download(&self.http, &def, message, &ctx).await,
                Some(Kind::Webhook) => webhook::on_download(&self.http, &def, message, &ctx).await,
                Some(Kind::Email) => {
                    email::send(
                        self,
                        &def.settings,
                        "Episode Downloaded",
                        &format!("{text} Downloaded and sorted."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send_series(
                        self,
                        &def.settings,
                        "Episode Downloaded",
                        &text,
                        Some(message.series),
                    )
                    .await
                }
                Some(Kind::MediaBrowser) => {
                    let update = Some((message.series.into(), UpdateType::Created));
                    media_browser::on_event(self, &def.settings, "Episode Downloaded", &text, update).await
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, message.series).await;
                    Ok(())
                }
                None => Ok(()),
            };
            self.deliver(&def, "OnDownload", now, result).await;
        }
    }

    /// `Handle(DownloadCompletedEvent)` and
    /// `Handle(UntrackedDownloadCompletedEvent)`.
    pub async fn on_import_complete(&self, message: &ImportCompleteMessage<'_>, now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        let text = if message.full_season {
            season_message(message.series, message.episodes, &message.release_quality)
        } else {
            episode_message(message.series, message.episodes, &message.release_quality)
        };
        for def in self.available(now, true).await {
            if !def.on_import_complete || !def.handles(message.series) {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnImportComplete",
                    custom_script::import_complete(message, &ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_import_complete(&self.http, &def, message, &ctx).await,
                Some(Kind::Webhook) => webhook::on_import_complete(&self.http, &def, message, &ctx).await,
                // Telegram calls it a download, as the original does.
                Some(Kind::Email) => {
                    email::send(
                        self,
                        &def.settings,
                        "Import Complete",
                        &format!("All expected episode files in {text} downloaded and sorted."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send_series(
                        self,
                        &def.settings,
                        "Episode Downloaded",
                        &text,
                        Some(message.series),
                    )
                    .await
                }
                Some(Kind::MediaBrowser) => {
                    let update = Some((message.series.into(), UpdateType::Created));
                    media_browser::on_event(self, &def.settings, "Import Complete", &text, update).await
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, message.series).await;
                    Ok(())
                }
                None => Ok(()),
            };
            self.deliver(&def, "OnImportComplete", now, result).await;
        }
    }

    /// `Handle(EpisodeFileDeletedEvent)`.
    async fn on_episode_file_delete(&self, message: &DeleteMessage<'_>, now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        let text = episode_message(message.series, message.episodes, &message.file.quality);
        for def in self.available(now, true).await {
            if !def.on_episode_file_delete {
                continue;
            }
            if message.reason == DeleteReason::Upgrade && !def.on_episode_file_delete_for_upgrade {
                continue;
            }
            if !def.handles(message.series) {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnEpisodeFileDelete",
                    custom_script::episode_file_delete(message, &ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_episode_file_delete(&self.http, &def, message, &ctx).await,
                Some(Kind::Webhook) => webhook::on_episode_file_delete(&self.http, &def, message, &ctx).await,
                Some(Kind::Email) => {
                    email::send(
                        self,
                        &def.settings,
                        "Episode Deleted",
                        &format!("{text} deleted."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send_series(
                        self,
                        &def.settings,
                        "Episode Deleted",
                        &text,
                        Some(message.series),
                    )
                    .await
                }
                Some(Kind::MediaBrowser) => {
                    let update = Some((message.series.into(), UpdateType::Deleted));
                    media_browser::on_event(self, &def.settings, "Episode Deleted", &text, update).await
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, message.series).await;
                    Ok(())
                }
                None => Ok(()),
            };
            self.deliver(&def, "OnEpisodeFileDelete", now, result).await;
        }
    }

    /// `Handle(SeriesRenamedEvent)`.
    async fn on_rename(&self, series: &Series, renamed: &[EpisodeFileRenamed], now: DateTime<Utc>) {
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        for def in self.available(now, true).await {
            if !def.on_rename || !def.handles(series) {
                continue;
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnRename",
                    custom_script::rename(series, renamed, &ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => discord::on_rename(&self.http, &def, series).await,
                Some(Kind::Webhook) => webhook::on_rename(&self.http, &def, series, renamed, &ctx).await,
                Some(Kind::MediaBrowser) => {
                    media_browser::update_if_enabled(
                        self,
                        &def.settings,
                        series.into(),
                        UpdateType::Modified,
                    );
                    Ok(())
                }
                Some(Kind::PlexServer) => {
                    self.plex_update_if_enabled(&def, series).await;
                    Ok(())
                }
                // Telegram is not told of a rename.
                Some(Kind::Email | Kind::Telegram) | None => Ok(()),
            };
            self.deliver(&def, "OnRename", now, result).await;
        }
    }

    /// `Handle(ManualInteractionRequiredEvent)`.
    async fn on_manual_interaction_required(
        &self,
        message: &ManualInteractionMessage<'_>,
        now: DateTime<Utc>,
    ) {
        // The originals build the message from the series or, failing
        // that, the download's title, and send nothing when both are blank.
        if message.series.is_none() && message.tracked.item.title.trim().is_empty() {
            return;
        }
        let (application_url, tags) = self.context_parts().await;
        let ctx = Context {
            identity: &self.identity(),
            application_url: &application_url,
            tags: &tags,
            now,
        };
        // The original has no message for a series without an episode, and
        // tells nobody; the connections here are told, Telegram by the
        // download's title.
        let text = match (message.series, message.quality) {
            (Some(series), Some(quality)) if !message.episodes.is_empty() => {
                episode_message(series, message.episodes, &quality)
            }
            _ => message.tracked.item.title.clone(),
        };
        for def in self.available(now, true).await {
            if !def.on_manual_interaction_required {
                continue;
            }
            // `ShouldHandleSeries(definition, message.Episode.Series)`: a
            // definition without tags takes any series, none included; the
            // originals dereference the remote episode, and the series when
            // the definition has tags, and throw without them, which the
            // handler's catch turns into a failure.
            let handles = match (message.remote, message.series) {
                (_, Some(series)) => Some(def.handles(series)),
                (Some(_), None) if def.tags.is_empty() => Some(true),
                _ => None,
            };
            match handles {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    self.deliver(
                        &def,
                        "OnManualInteractionRequired",
                        now,
                        Err("Object reference not set to an instance of an object.".into()),
                    )
                    .await;
                    continue;
                }
            }
            if def.is_script() {
                self.run_script(
                    &def,
                    "OnManualInteractionRequired",
                    custom_script::manual_interaction_required(message, &ctx),
                    now,
                )
                .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    discord::on_manual_interaction_required(&self.http, &def, message, &ctx).await
                }
                Some(Kind::Webhook) => {
                    webhook::on_manual_interaction_required(&self.http, &def, message, &ctx).await
                }
                Some(Kind::Email) => {
                    email::send(
                        self,
                        &def.settings,
                        "Manual Interaction",
                        &format!("{text} requires manual interaction."),
                    )
                    .await
                }
                Some(Kind::Telegram) => {
                    telegram::send_series(self, &def.settings, "Manual Interaction", &text, message.series)
                        .await
                }
                _ => Ok(()),
            };
            self.deliver(&def, "OnManualInteractionRequired", now, result)
                .await;
        }
    }

    /// `Handle(HealthCheckFailedEvent)`, outside the startup grace period.
    pub async fn on_health_issue(&self, check: &HealthCheck, now: DateTime<Utc>) {
        for def in self.available(now, true).await {
            if !def.on_health_issue || !def.handles_health(check) {
                continue;
            }
            if def.is_script() {
                let (application_url, tags) = self.context_parts().await;
                let ctx = Context {
                    identity: &self.identity(),
                    application_url: &application_url,
                    tags: &tags,
                    now,
                };
                let variables = custom_script::health(check, false, &ctx);
                self.run_script(&def, "OnHealthIssue", Ok(variables), now).await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    discord::on_health_issue(&self.http, &def, check, &self.identity(), now).await
                }
                Some(Kind::Webhook) => {
                    let (application_url, _) = self.context_parts().await;
                    webhook::on_health(&self.http, &def, check, &self.identity(), false, &application_url)
                        .await
                }
                Some(Kind::Email) => {
                    email::send(self, &def.settings, HEALTH_ISSUE_TITLE, &check.message).await
                }
                Some(Kind::Telegram) => {
                    telegram::send(self, &def.settings, HEALTH_ISSUE_TITLE, &check.message).await
                }
                Some(Kind::MediaBrowser) => {
                    media_browser::on_event(self, &def.settings, HEALTH_ISSUE_TITLE, &check.message, None)
                        .await
                }
                _ => Ok(()),
            };
            self.deliver(&def, "OnHealthIssue", now, result).await;
        }
    }

    /// `Handle(HealthCheckRestoredEvent)`, outside the startup grace period.
    pub async fn on_health_restored(&self, previous: &HealthCheck, now: DateTime<Utc>) {
        let text = restored_message(previous);
        for def in self.available(now, true).await {
            if !def.on_health_restored || !def.handles_health(previous) {
                continue;
            }
            if def.is_script() {
                let (application_url, tags) = self.context_parts().await;
                let ctx = Context {
                    identity: &self.identity(),
                    application_url: &application_url,
                    tags: &tags,
                    now,
                };
                let variables = custom_script::health(previous, true, &ctx);
                self.run_script(&def, "OnHealthRestored", Ok(variables), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    discord::on_health_restored(&self.http, &def, previous, &self.identity(), now).await
                }
                Some(Kind::Webhook) => {
                    webhook::on_health(&self.http, &def, previous, &self.identity(), true, "").await
                }
                Some(Kind::Email) => email::send(self, &def.settings, HEALTH_RESTORED_TITLE, &text).await,
                Some(Kind::Telegram) => {
                    telegram::send(self, &def.settings, HEALTH_RESTORED_TITLE, &text).await
                }
                Some(Kind::MediaBrowser) => {
                    media_browser::on_event(self, &def.settings, HEALTH_RESTORED_TITLE, &text, None).await
                }
                _ => Ok(()),
            };
            self.deliver(&def, "OnHealthRestored", now, result).await;
        }
    }

    /// `Handle(UpdateInstalledEvent)`: every connection that asks, whatever
    /// its tags. Plex does not override `OnApplicationUpdate`: the base's
    /// no-op counts as sent.
    pub async fn on_application_update(&self, update: &ApplicationUpdateMessage, now: DateTime<Utc>) {
        for def in self.available(now, true).await {
            if !def.on_application_update {
                continue;
            }
            if def.is_script() {
                let (application_url, tags) = self.context_parts().await;
                let ctx = Context {
                    identity: &self.identity(),
                    application_url: &application_url,
                    tags: &tags,
                    now,
                };
                let variables = custom_script::application_update(update, &ctx);
                self.run_script(&def, "OnApplicationUpdate", Ok(variables), now)
                    .await;
                continue;
            }
            let result = match def.kind() {
                Some(Kind::Discord) => {
                    discord::on_application_update(&self.http, &def, update, &self.identity(), now).await
                }
                Some(Kind::Webhook) => {
                    let (application_url, _) = self.context_parts().await;
                    webhook::on_application_update(
                        &self.http,
                        &def,
                        update,
                        &self.identity(),
                        &application_url,
                    )
                    .await
                }
                Some(Kind::Email) => {
                    email::send(self, &def.settings, APPLICATION_UPDATE_TITLE, &update.message).await
                }
                Some(Kind::Telegram) => {
                    telegram::send(self, &def.settings, APPLICATION_UPDATE_TITLE, &update.message).await
                }
                Some(Kind::MediaBrowser) => {
                    let title = APPLICATION_UPDATE_TITLE;
                    media_browser::on_event(self, &def.settings, title, &update.message, None).await
                }
                _ => Ok(()),
            };
            self.deliver(&def, "OnApplicationUpdate", now, result).await;
        }
    }

    /// `PlexServer.UpdateIfEnabled`: plex.tv is pinged with the token (once
    /// a day), then the series joins the server's queue.
    async fn plex_update_if_enabled(&self, def: &NotificationDefinition, series: &Series) {
        let settings = plex::Settings::from_value(&def.settings);
        plex::ping_plex_tv(self, &settings.auth_token).await;
        if !settings.update_library {
            return;
        }
        tracing::debug!(series = %series.title, "scheduling library update");
        let mut pending = self.plex_pending.lock().recover();
        let queue = pending.entry(settings.host.clone()).or_default();
        if let Some(existing) = queue.iter_mut().find(|s| s.id == series.id) {
            *existing = series.clone();
        } else {
            queue.push(series.clone());
        }
    }

    /// `NotificationService.ProcessQueue`: every enabled connection flushes
    /// what it queued: Plex, and Emby or Jellyfin.
    pub async fn process_queue(&self, now: DateTime<Utc>) {
        for def in self.available(now, false).await {
            if def.kind() == Some(Kind::MediaBrowser) {
                media_browser::process_queue(self, &def.name, &def.settings).await;
                continue;
            }
            if def.kind() != Some(Kind::PlexServer) {
                continue;
            }
            let settings = plex::Settings::from_value(&def.settings);
            let items: Vec<Series> = {
                let mut pending = self.plex_pending.lock().recover();
                pending.remove(&settings.host).unwrap_or_default()
            };
            if items.is_empty() || !settings.update_library {
                continue;
            }
            tracing::debug!(count = items.len(), "performing library update");
            if let Err(e) = plex::update_library(self, &settings, &items, now).await {
                tracing::warn!(host = %settings.host, error = %e, "failed to update Plex host");
            }
        }
    }

    /// `NotificationFactory.Test(definition)`: the connection test. A
    /// stored connection (id > 0) remembers how it went: any failure is a
    /// failure, a pass clears the back-off.
    pub async fn test(&self, def: &NotificationDefinition, now: DateTime<Utc>) -> TestOutcome {
        let outcome = self.test_connection(def, now).await;
        self.record_test(def.id, def.kind().is_some() || def.is_script(), &outcome, now)
            .await;
        outcome
    }

    /// What `NotificationFactory.Test` records, for every personality: a
    /// stored connection Unarr drives (`known`) records a pass as a
    /// success and any failure as a failure. An exception escapes the
    /// factory before it records.
    pub(crate) async fn record_test(&self, id: i64, known: bool, outcome: &TestOutcome, now: DateTime<Utc>) {
        if id <= 0 || !known {
            return;
        }
        match outcome {
            TestOutcome::Failures(f) if f.is_empty() => self.record_success(id).await,
            TestOutcome::Failures(_) => self.record_failure(id, now).await,
            TestOutcome::Error(_) => {}
        }
    }

    async fn test_connection(&self, def: &NotificationDefinition, now: DateTime<Utc>) -> TestOutcome {
        if def.is_script() {
            let (application_url, tags) = self.context_parts().await;
            let ctx = Context {
                identity: &self.identity(),
                application_url: &application_url,
                tags: &tags,
                now,
            };
            return custom_script::test(&custom_script::Settings::from_value(&def.settings), &ctx).await;
        }
        match def.kind() {
            Some(Kind::Discord) => discord::test(&self.http, def, &self.identity(), now).await,
            Some(Kind::Webhook) => {
                let (application_url, tags) = self.context_parts().await;
                let ctx = Context {
                    identity: &self.identity(),
                    application_url: &application_url,
                    tags: &tags,
                    now,
                };
                webhook::test(&self.http, def, &ctx).await
            }
            Some(Kind::PlexServer) => plex::test(self, &plex::Settings::from_value(&def.settings), now).await,
            Some(Kind::Email) => email::test(self, &def.settings).await,
            Some(Kind::Telegram) => telegram::test(self, &def.settings).await,
            Some(Kind::MediaBrowser) => media_browser::test(self, &def.settings).await,
            None => TestOutcome::Failures(vec![ValidationFailure::error(
                "",
                &format!(
                    "Test was aborted due to an error: Unarr does not drive {} notifications yet",
                    def.implementation
                ),
            )]),
        }
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    pub(crate) fn media_browser_queue(&self) -> &media_browser::Queue {
        &self.media_browser
    }

    pub(crate) fn plex_versions(&self) -> &Mutex<HashMap<String, (String, DateTime<Utc>)>> {
        &self.plex_versions
    }
}

/// `GetTitle`: `{Series} - {season}x{ep:02}... - {titles joined " + "}`,
/// the air date and title for a daily series, cut at 256 characters.
pub fn title(series: &Series, episodes: &[Episode]) -> String {
    if series.series_type == SeriesType::Daily {
        if let Some(e) = episodes.first() {
            return format!(
                "{} - {} - {}",
                series.title,
                e.air_date.map(|d| d.to_string()).unwrap_or_default(),
                e.title.clone().unwrap_or_default()
            );
        }
    }
    let numbers: String = episodes
        .iter()
        .map(|e| format!("x{:02}", e.episode_number))
        .collect();
    let titles: Vec<String> = episodes
        .iter()
        .map(|e| e.title.clone().unwrap_or_default())
        .collect();
    let season = episodes.first().map(|e| e.season_number).unwrap_or(0);
    let title = format!(
        "{} - {}{} - {}",
        series.title,
        season,
        numbers,
        titles.join(" + ")
    );
    if title.chars().count() > 256 {
        format!("{}...", title.chars().take(253).collect::<String>())
    } else {
        title
    }
}

/// `NotificationService.GetMessage`: the text of an event for the
/// connections that send one, `{Series} - 1x02x03 - {titles} [{quality}]`,
/// the air date and title for a daily series. Not cut, as [`title`] is.
fn episode_message(series: &Series, episodes: &[Episode], quality: &QualityModel) -> String {
    let quality = quality_text(series, quality);
    let title = |e: &Episode| e.title.clone().unwrap_or_default();
    if let (SeriesType::Daily, Some(e)) = (series.series_type, episodes.first()) {
        let air_date = e.air_date.map(|d| d.to_string()).unwrap_or_default();
        return format!("{} - {air_date} - {} [{quality}]", series.title, title(e));
    }
    let season = episodes.first().map_or(0, |e| e.season_number);
    let numbers: String = episodes
        .iter()
        .map(|e| format!("x{:02}", e.episode_number))
        .collect();
    let titles: Vec<String> = episodes.iter().map(title).collect();
    format!(
        "{} - {season}{numbers} - {} [{quality}]",
        series.title,
        titles.join(" + ")
    )
}

/// `GetFullSeasonMessage`: `{Series} - Season 1 [{quality}]`.
fn season_message(series: &Series, episodes: &[Episode], quality: &QualityModel) -> String {
    format!(
        "{} - Season {} [{}]",
        series.title,
        episodes.first().map_or(0, |e| e.season_number),
        quality_text(series, quality)
    )
}

/// `GetQualityString`: the quality, and a later revision's version for an
/// anime, `Proper` for the others.
fn quality_text(series: &Series, quality: &QualityModel) -> String {
    let name = quality_name(quality);
    if quality.version <= 1 {
        name.to_string()
    } else if series.series_type == SeriesType::Anime {
        format!("{name} v{}", quality.version)
    } else {
        format!("{name} Proper")
    }
}

/// The text of `OnHealthRestored`.
pub(crate) fn restored_message(previous: &HealthCheck) -> String {
    format!("The following issue is now resolved: {}", previous.message)
}

/// `BytesToString`: one decimal, .NET's rounding to even, the unit of the
/// largest power of 1024 that fits (`117.2 KB`, `1.3 GB`, `3 GB`).
pub fn bytes_to_string(bytes: i64) -> String {
    const SUFFIXES: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes == 0 {
        return "0 B".to_string();
    }
    let abs = bytes.unsigned_abs() as f64;
    let place = (abs.ln() / 1024f64.ln()).floor() as usize;
    let place = place.min(SUFFIXES.len() - 1);
    let num = round_half_even(abs / 1024f64.powi(place as i32), 1);
    let num = if bytes < 0 { -num } else { num };
    format!("{} {}", format_number(num), SUFFIXES[place])
}

/// `Math.Round(x, digits)` with `MidpointRounding.ToEven`.
fn round_half_even(x: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    let scaled = x * scale;
    let floor = scaled.floor();
    let diff = scaled - floor;
    let rounded = if (diff - 0.5).abs() < 1e-9 {
        if floor % 2.0 == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        scaled.round()
    };
    rounded / scale
}

/// A double as .NET's default `ToString` writes it: no trailing `.0`.
pub fn format_number(x: f64) -> String {
    if x.fract() == 0.0 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// `UrlExtensions.IsValidUrl`: no surrounding spaces, absolute, and what
/// .NET's `Uri.IsWellFormedOriginalString` takes, as measured with .NET 8:
/// nothing left to escape (a space, `{`, `|`, a `%` alone), brackets only
/// around an IPv6 host.
fn is_valid_url(url: &str) -> bool {
    if url.starts_with(' ') || url.ends_with(' ') {
        return false;
    }
    // `Uri` drops the other white space around it.
    let Some((scheme, rest)) = url.trim_matches(['\t', '\r', '\n', ' ']).split_once(':') else {
        return false;
    };
    let scheme_ok = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let Some(after) = rest.strip_prefix("//") else {
        // `localhost:9000` is a URL whose scheme is `localhost`.
        let web = ["http", "https", "ftp", "ws", "wss"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s));
        return scheme_ok && !web && is_escaped(rest) && is_escaped(fragment);
    };
    let (authority, path) = after.split_at(after.find(['/', '?']).unwrap_or(after.len()));
    let (user, host) = authority.split_once('@').unwrap_or(("", authority));
    scheme_ok && is_escaped(user) && is_url_host(host) && is_escaped(path) && is_escaped(fragment)
}

/// Whether a part of a URL has only what may stand there unescaped:
/// letters and symbols beyond ASCII may.
fn is_escaped(part: &str) -> bool {
    let bytes = part.as_bytes();
    bytes.iter().enumerate().all(|(i, b)| match b {
        b'%' => bytes
            .get(i + 1..i + 3)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)),
        _ => b.is_ascii_alphanumeric() || !b.is_ascii() || b"-._~:/?@!$&'()*+,;=".contains(b),
    })
}

/// The host of a URL, with its port when it has one.
fn is_url_host(host: &str) -> bool {
    let (name_ok, port) =
        if let Some((address, after)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) {
            let port = after.strip_prefix(':').or(after.is_empty().then_some(""));
            (ipv6(address).is_some(), port)
        } else {
            let (name, port) = host.split_once(':').unwrap_or((host, ""));
            let labels_ok = name.strip_suffix('.').unwrap_or(name).split('.').all(|label| {
                !label.is_empty()
                    && label
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || !c.is_ascii() || "-_".contains(c))
            });
            (labels_ok, Some(port))
        };
    let port_ok = port
        .is_some_and(|p| p.is_empty() || (p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()));
    name_ok && port_ok
}

/// An IPv6 address, with or without its zone (`fe80::1%eth0`).
fn ipv6(address: &str) -> Option<std::net::Ipv6Addr> {
    address.split('%').next()?.parse().ok()
}

/// `ValidHost`: a name, or an address with or without brackets and zone.
fn valid_host(host: &str) -> Vec<ValidationFailure> {
    let mut f = Vec::new();
    if host.trim().is_empty() {
        f.push(ValidationFailure::setting_not_empty(
            "Host",
            serde_json::json!(host),
        ));
    }
    let name_ok = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    // `IPAddress.TryParse`, which takes brackets and a zone. An IPv4
    // address passes as a name.
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let ip_ok = ipv6(bare.unwrap_or(host)).is_some_and(|ip| !ip.is_multicast());
    if !name_ok && !ip_ok {
        f.push(ValidationFailure::setting(
            "Host",
            "must be valid Host without http://",
            serde_json::json!(host),
        ));
    }
    f
}

/// `IsValidUrl` as a settings rule: `Invalid Url: '{url}'` unless the
/// value is an absolute, well-formed URL without surrounding spaces.
pub fn valid_url(property: &str, url: &str) -> Option<ValidationFailure> {
    (!is_valid_url(url)).then(|| {
        ValidationFailure::setting(property, &format!("Invalid Url: '{url}'"), serde_json::json!(url))
    })
}

/// `Quality.Name` of a quality model.
pub fn quality_name(q: &QualityModel) -> &'static str {
    crate::quality::Quality::by_id(q.quality_id).name
}

/// The time in the originals' `DateTime.UtcNow.ToString("O")` shape.
pub fn timestamp(now: DateTime<Utc>) -> String {
    let fraction = now.timestamp_subsec_nanos() / 100;
    format!("{}.{:07}Z", now.format("%Y-%m-%dT%H:%M:%S"), fraction)
}

/// A `DateTime` property as the originals' `Json.ToJson` (Newtonsoft's ISO
/// format, `.FFFFFFF`) writes it: up to seven fraction digits, trailing zeros
/// dropped, none at all on a whole second.
pub fn json_date(d: DateTime<Utc>) -> String {
    let fraction = format!("{:07}", d.timestamp_subsec_nanos() / 100);
    let fraction = fraction.trim_end_matches('0');
    let base = d.format("%Y-%m-%dT%H:%M:%S");
    if fraction.is_empty() {
        format!("{base}Z")
    } else {
        format!("{base}.{fraction}Z")
    }
}

/// The error a failed HTTP call reads as: the originals' `HttpException`
/// message for an error status, the transport's for anything else.
pub(crate) enum SendError {
    /// The target answered with an error status.
    Status(u16, String),
    /// The call never got an answer: the originals let these escape.
    Transport(String),
}

pub(crate) async fn send_json(
    http: &reqwest::Client,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, SendError> {
    let request = request
        .build()
        .map_err(|e| SendError::Transport(transport_message(&e)))?;
    let method = request.method().to_string();
    // No credentials of the URL in a message that is logged: the originals'
    // `HttpUri` does not take a URL that holds them at all.
    let mut url = request.url().clone();
    let _ = url.set_password(None);
    let _ = url.set_username("");
    let url = url.to_string();
    match http.execute(request).await {
        Ok(response) => {
            let status = response.status();
            if status.is_client_error() || status.is_server_error() {
                return Err(SendError::Status(
                    status.as_u16(),
                    crate::downloadclients::http_error_message(status, &method, &url),
                ));
            }
            Ok(response)
        }
        Err(e) => Err(SendError::Transport(transport_message(&e))),
    }
}

/// The message .NET gives a connection failure, as far as it can be told
/// from the Rust side: `Connection refused (host:port)` and the like.
pub(crate) fn transport_message(e: &reqwest::Error) -> String {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    let mut innermost = e.to_string();
    while let Some(s) = source {
        innermost = s.to_string();
        source = s.source();
    }
    let target = e
        .url()
        .map(|u| {
            format!(
                "{}:{}",
                u.host_str().unwrap_or(""),
                u.port_or_known_default().unwrap_or(0)
            )
        })
        .unwrap_or_default();
    if innermost.contains("refused") {
        format!("Connection refused ({target})")
    } else if innermost.contains("resolve")
        || innermost.contains("dns")
        || innermost.contains("Name or service")
    {
        format!("Name or service not known ({target})")
    } else if e.is_timeout() {
        format!("The request was canceled due to the configured HttpClient.Timeout elapsing ({target})")
    } else {
        format!("{innermost} ({target})")
    }
}

#[cfg(test)]
pub(crate) mod custom_script_tests;

#[cfg(test)]
mod far_end;

#[cfg(test)]
mod email_tests;
#[cfg(test)]
mod media_browser_tests;

#[cfg(test)]
mod parity_tests;

#[cfg(test)]
mod telegram_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// `UrlExtensionsFixture`'s cases, and others as .NET 8 answers them.
    #[test]
    fn should_report_as_valid_url() {
        for url in [
            "http://my.local/url",
            "https://my.local/url",
            "https://discord.com/api/webhooks/1/a-_B",
            "HTTP://webhook:8080",
            "http://a_b/x",
            "http://a.b./x?q=1&r=a,b#top",
            "http://a.b:/x",
            "http://user:p%40ss@a.b/x",
            "http://192.168.1.2:9000/a/../b",
            "http://1.2.3.400/x",
            "http://[::1]:80/x",
            "http://[fe80::1%25eth0]/x",
            "http://münchen.de/é?q=日本",
            "http://a.b/x%20y",
            "http://a.b/x\n",
            "ftp://a.b/x",
            "localhost:9000/hook",
        ] {
            assert!(is_valid_url(url), "{url:?}");
        }
    }

    #[test]
    fn should_report_as_invalid_url() {
        for url in [
            "",
            " ",
            " http://my.local/url",
            "http://my.local/url ",
            "my.local/url",
            "//my.local/url",
            "C:\\url",
            "http://",
            "http:/a.b/x",
            "http:a.b/x",
            "http:///a.b/x",
            "http://a b/x",
            "http://a..b/x",
            "http://a+b/x",
            "http://a.b:99999/x",
            "http://a.b:+80/x",
            "http://::1/x",
            "http://[zz]/x",
            "http://u:p@q@a.b/x",
            "http://a.b/x y",
            "http://a.b/{x}",
            "http://a.b/x|y",
            "http://a.b/x[1]",
            "http://a.b/x\\y",
            "http://a.b/100%",
            "http://a.b/%2g",
            "http://a.b/%é",
            "http://a.b/x#f#g",
        ] {
            assert!(!is_valid_url(url), "{url:?}");
        }
    }

    /// `ValidHost`, as .NET 8 answers.
    #[test]
    fn a_plex_host_is_a_name_or_an_address() {
        let ok = |host: &str| {
            plex::Settings::from_value(&serde_json::json!({"host": host}))
                .validate()
                .is_empty()
        };
        for host in ["plex", "a_b.c", "1.2.3.4", "::1", "[::1]", "fe80::1%eth0"] {
            assert!(ok(host), "{host}");
        }
        for host in ["", "http://plex", "plex:32400", "pl ex", "ff02::1", "[1.2.3.4]"] {
            assert!(!ok(host), "{host}");
        }
    }

    #[test]
    fn sizes_read_like_the_originals() {
        assert_eq!(bytes_to_string(119980), "117.2 KB");
        assert_eq!(bytes_to_string(1395864371), "1.3 GB");
        assert_eq!(bytes_to_string(3221225472), "3 GB");
        assert_eq!(bytes_to_string(1106640), "1.1 MB");
        assert_eq!(bytes_to_string(2684354560), "2.5 GB");
        assert_eq!(bytes_to_string(0), "0 B");
        assert_eq!(bytes_to_string(1536), "1.5 KB");
        // 2.25 rounds to even: 2.2.
        assert_eq!(bytes_to_string(2304), "2.2 KB");
    }

    #[test]
    fn sonarr_tells_an_update_as_the_original() {
        let identity = Identity {
            instance_name: "Sonarr".into(),
            machine_name: "nas".into(),
            ..Identity::default()
        };
        let update = ApplicationUpdateMessage::new("Sonarr", "0.1.0", "0.2.0");
        // No application URL in Sonarr's payload.
        assert_eq!(
            webhook::application_update_payload(&update, &identity, ""),
            serde_json::json!({
                "eventType": "ApplicationUpdate",
                "instanceName": "Sonarr",
                "message": "Sonarr updated from 0.1.0 to 0.2.0",
                "previousVersion": "0.1.0",
                "newVersion": "0.2.0",
            })
        );
        let settings =
            discord::Settings::from_value(&serde_json::json!({"webHookUrl": "http://discord.test/hook"}));
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 11, 21, 10, 0, 0).unwrap();
        let payload = discord::application_update_payload(&settings, &update, &identity, now);
        assert_eq!(
            payload["embeds"][0],
            serde_json::json!({
                // Sonarr signs with the machine's name.
                "author": {"name": "nas", "icon_url": "https://raw.githubusercontent.com/Sonarr/Sonarr/develop/Logo/256.png"},
                "timestamp": "2026-11-21T10:00:00.0000000Z",
                "title": "Application Updated",
                "color": 16761392,
                "fields": [
                    {"name": "Previous Version", "value": "0.1.0", "inline": false},
                    {"name": "New Version", "value": "0.2.0", "inline": false},
                ],
            })
        );
    }

    /// Lidarr 3.1.6.5079's `Discord` and `Webhook`: the instance's name
    /// and Lidarr's logo in the embeds, the application URL in the health
    /// and update payloads (not in the restored one).
    #[test]
    fn lidarr_tells_updates_and_health_as_the_original() {
        let identity = Identity {
            instance_name: "Lidarr".into(),
            machine_name: "nas".into(),
            app_name: "Lidarr".into(),
            ..Identity::default()
        };
        let url = "http://music.local";
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 11, 21, 10, 0, 0).unwrap();
        let settings =
            discord::Settings::from_value(&serde_json::json!({"webHookUrl": "http://discord.test/hook"}));
        let author = serde_json::json!({
            "name": "Lidarr",
            "icon_url": "https://raw.githubusercontent.com/lidarr/Lidarr/develop/Logo/256.png",
        });
        let update = ApplicationUpdateMessage::new("Lidarr", "3.1.5.1", "3.1.6.1");
        assert_eq!(
            webhook::application_update_payload(&update, &identity, url),
            serde_json::json!({
                "eventType": "ApplicationUpdate",
                "instanceName": "Lidarr",
                "applicationUrl": url,
                "message": "Lidarr updated from 3.1.5.1 to 3.1.6.1",
                "previousVersion": "3.1.5.1",
                "newVersion": "3.1.6.1",
            })
        );
        let payload = discord::application_update_payload(&settings, &update, &identity, now);
        assert_eq!(payload["embeds"][0]["author"], author);

        let check = HealthCheck {
            source: "IndexerRssCheck",
            kind: HealthType::Warning,
            message: "No indexers available".into(),
            wiki_url: "https://wiki.servarr.com/lidarr/system#no-indexers".into(),
        };
        let issue = discord::health_payload(&settings, &check, &identity, now, false);
        assert_eq!(
            issue["embeds"][0],
            serde_json::json!({
                "author": author,
                "timestamp": "2026-11-21T10:00:00.0000000Z",
                "title": "IndexerRssCheck",
                "description": "No indexers available",
                "color": 16753920,
            })
        );
        let restored = discord::health_payload(&settings, &check, &identity, now, true);
        // `OnHealthRestored` spells the logo's path `Lidarr/Lidarr`.
        assert_eq!(
            restored["embeds"][0]["author"],
            serde_json::json!({
                "name": "Lidarr",
                "icon_url": "https://raw.githubusercontent.com/Lidarr/Lidarr/develop/Logo/256.png",
            })
        );
        // A set author wins over the instance's name.
        let signed = discord::Settings::from_value(
            &serde_json::json!({"webHookUrl": "http://discord.test/hook", "author": "Jukebox"}),
        );
        let issue = discord::health_payload(&signed, &check, &identity, now, false);
        assert_eq!(issue["embeds"][0]["author"]["name"], "Jukebox");

        let health = webhook::health_payload(&check, &identity, false, url);
        assert_eq!(health["applicationUrl"], url);
        assert_eq!(health["eventType"], "Health");
        let health = webhook::health_payload(&check, &identity, true, url);
        assert_eq!(health.get("applicationUrl"), None);
        assert_eq!(health["eventType"], "HealthRestored");
    }

    #[test]
    fn timestamps_carry_seven_digits() {
        let t = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 11, 8, 20, 57, 28).unwrap()
            + Duration::nanoseconds(539_056_100);
        assert_eq!(timestamp(t), "2026-11-08T20:57:28.5390561Z");
    }

    #[test]
    fn json_dates_drop_trailing_zeros() {
        let t = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 11, 8, 20, 57, 28).unwrap();
        assert_eq!(json_date(t), "2026-11-08T20:57:28Z");
        assert_eq!(
            json_date(t + Duration::milliseconds(530)),
            "2026-11-08T20:57:28.53Z"
        );
        assert_eq!(
            json_date(t + Duration::nanoseconds(539_056_100)),
            "2026-11-08T20:57:28.5390561Z"
        );
    }
}
