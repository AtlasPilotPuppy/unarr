//! Shared state handed to every handler.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use unarr_core::commands::{Event, Runtime};
use unarr_core::decision::RemoteEpisode;
use unarr_core::downloadclients::DownloadClientService;
use unarr_core::downloads::Downloads;
use unarr_core::indexers::IndexerClient;
use unarr_core::sync::Recover;

use chrono::{DateTime, Utc};
use serde_json::json;
use unarr_core::config::HostConfig;
use unarr_core::{Db, Personality};

use crate::logbuf::LogBuffer;
use crate::routes::signalr::Hub;

/// Host settings as the API reports them, derived from `config.xml`.
#[derive(Debug, Clone)]
pub struct Settings {
    pub host: HostConfig,
    /// Instance name after the originals' validation rule.
    pub instance_name: String,
    /// Normalised URL base: empty or `/prefix`.
    pub url_base: String,
    /// The hosts requests may name, from `AllowedHosts`.
    pub allowed_hosts: crate::hosts::AllowedHosts,
    /// The proxies whose `X-Forwarded-For` is believed, from
    /// `TrustedNetworks`.
    pub trusted_networks: crate::forwarded::TrustedNetworks,
}

impl Settings {
    pub fn from_host_config(mut host: HostConfig, personality: Personality) -> Settings {
        // The environment wins over the file and over what was saved, at
        // start and after every save.
        host.apply_environment(personality.app_name(), std::env::vars());
        // Radarr 6 has no Basic authentication any more: it writes `forms`
        // over `Basic` in `config.xml` at start and shows its login page
        // (recorded on Radarr 6.4.4).
        if personality == Personality::Radarr
            && host.authentication_method == unarr_core::config::AuthenticationMethod::Basic
        {
            tracing::info!("Basic authentication is not offered by Radarr, using Forms");
            host.authentication_method = unarr_core::config::AuthenticationMethod::Forms;
        }
        // `DisabledForLocalhost` is Radarr 7's: Sonarr's pin cannot read
        // it (`Enum.Parse` throws), and a save refuses it. One left in
        // `config.xml` or saved by an earlier Unarr keeps the credentials
        // asked rather than turn them off for a value Sonarr does not have.
        if !host.authentication_required.offered_by(personality) {
            tracing::warn!(
                "Authentication Required 'DisabledForLocalhost' is not a value of {}, using Enabled",
                personality.app_name()
            );
            host.authentication_required = unarr_core::config::AuthenticationRequired::Enabled;
        }
        // Radarr 7 says what it leaves out; Sonarr's pin says nothing.
        let bind_addresses = crate::hosts::bind_addresses(&host.allowed_hosts);
        if personality == Personality::Radarr && !bind_addresses.is_empty() {
            tracing::warn!(
                "Ignoring {} in Allowed Hosts, bind addresses are not host names",
                bind_addresses.join(", ")
            );
        }
        let allowed_hosts = crate::hosts::AllowedHosts::parse(&host.allowed_hosts, personality);
        if allowed_hosts.allows_everything() {
            tracing::info!("AllowedHosts is not configured, accepting requests for any host");
        } else {
            tracing::info!(?allowed_hosts, "accepting requests for the configured hosts only");
        }
        Settings {
            instance_name: host.effective_instance_name(personality),
            url_base: host.normalized_url_base(),
            allowed_hosts,
            trusted_networks: crate::forwarded::TrustedNetworks::parse(&host.trusted_networks),
            host,
        }
    }
}

/// Facts about the running process, for `system/status`.
#[derive(Debug, Clone)]
pub struct RuntimeInfo {
    pub start_time: DateTime<Utc>,
    /// Directory holding Unarr's databases and `config.xml`.
    pub app_data: PathBuf,
    /// Directory the executable runs from.
    pub startup_path: PathBuf,
    /// Where series images live (`<dir>/<seriesId>/poster.jpg`...).
    pub media_cover_dir: PathBuf,
    pub os_name: String,
    pub os_version: String,
    pub is_docker: bool,
    pub is_user_interactive: bool,
    /// The `config.xml` a saved `config/host` is written into: Unarr's own
    /// copy (marked `.config.xml.unarr`). `None` for an original's file,
    /// read in place and never written: the settings saved are then kept
    /// in the database (`host_overrides`).
    pub config_file: Option<PathBuf>,
}

impl RuntimeInfo {
    /// Probe the current process and host.
    pub fn detect(app_data: PathBuf) -> RuntimeInfo {
        let (os_name, os_version) = os_release();
        RuntimeInfo {
            start_time: Utc::now(),
            startup_path: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_else(|| PathBuf::from(".")),
            media_cover_dir: app_data.join("MediaCover"),
            app_data,
            os_name,
            os_version,
            is_docker: std::path::Path::new("/.dockerenv").exists(),
            is_user_interactive: std::io::IsTerminal::is_terminal(&std::io::stdin()),
            config_file: None,
        }
    }
}

/// `ID` and `VERSION_ID` from `/etc/os-release`, as the originals report
/// `osName` and `osVersion` on Linux.
fn os_release() -> (String, String) {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')))
            .map(|v| v.trim().trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let name = field("ID");
    let version = field("VERSION_ID");
    if name.is_empty() {
        (std::env::consts::OS.to_string(), String::new())
    } else {
        (name, version)
    }
}

struct Inner {
    personality: Personality,
    /// The personality's indexer client.
    indexers: &'static IndexerClient,
    db: Db,
    /// Replaced whole when the host settings are saved.
    settings: std::sync::RwLock<Arc<Settings>>,
    runtime: RuntimeInfo,
    logs: LogBuffer,
    hub: Hub,
    /// When set, the moment every time-dependent answer is computed for.
    /// Contract tests pin it to the instant each golden was recorded. Shared
    /// with the command runtime, whose clock reads it.
    fixed_now: Arc<Mutex<Option<DateTime<Utc>>>>,
    /// `ReleaseController`'s cache: the releases a search listed, by
    /// `{indexerId}_{guid}`, for half an hour, so a grab can find them.
    releases: Mutex<HashMap<String, (RemoteEpisode, DateTime<Utc>)>>,
    /// The same cache for Radarr, whose releases are mapped to movies.
    movie_releases: Mutex<HashMap<String, (unarr_core::movies::decision::RemoteMovie, DateTime<Utc>)>>,
    /// Grabs, tracked downloads and the queue.
    downloads: Arc<Downloads>,
    /// The same for Radarr, whose downloads are of movies.
    movie_downloads: Arc<unarr_core::movies::downloads::MovieDownloads>,
    /// The same for Lidarr, whose downloads are of albums.
    music_downloads: Arc<unarr_core::music::downloads::MusicDownloads>,
    /// `ReleaseController`'s cache for Lidarr.
    music_releases: Mutex<HashMap<String, (unarr_core::music::decision::RemoteAlbum, DateTime<Utc>)>>,
    /// The command queue, its workers and the scheduler, once started.
    commands: OnceLock<Arc<Runtime>>,
    /// Prowlarr's indexer definitions, found on first use.
    prowlarr: OnceLock<crate::prowlarr::Catalogue>,
    /// Prowlarr's search, served protocol and grabs, made on first use.
    prowlarr_service: OnceLock<Arc<unarr_core::prowlarr::service::Service>>,
    /// Prowlarr's applications' sync, made on first use.
    applications: OnceLock<Arc<unarr_core::prowlarr::applications::Applications>>,
    /// Radarr's `GET /movie` kept ready, made on first use.
    movie_index: OnceLock<crate::routes::radarr::movie_index::MovieIndex>,
    /// Radarr's `GET /collection` kept ready, made on first use.
    collection_index: OnceLock<crate::routes::radarr::collection_index::CollectionIndex>,
    /// `ReleasePushController.PushLock`: one push decided and processed
    /// at a time, so two pushes of one episode do not both grab.
    push_lock: tokio::sync::Mutex<()>,
    /// The session cookie's name, fixed the first time it is needed.
    auth_cookie: std::sync::OnceLock<String>,
    /// The URL base the routes and the generated pages were made with.
    url_base: std::sync::OnceLock<String>,
    /// Until the command runtime has started (`StartingUpMiddleware`).
    starting: std::sync::atomic::AtomicBool,
    /// Where the metadata hosts are asked, when not the real ones (a mock,
    /// in the tests and the replay); applied when the runtime starts.
    metadata: Mutex<Option<unarr_core::metadata::Upstreams>>,
    /// The key session cookies are signed with, read once.
    session_secret: OnceLock<Vec<u8>>,
    /// A shutdown or restart asked through the API, for the daemon to act on.
    lifecycle: tokio::sync::watch::Sender<Option<Lifecycle>>,
    /// How the program applies a log level, when it said how.
    log_level: OnceLock<LogLevelHook>,
    /// This personality's HTTP clients and the outgoing settings they
    /// follow.
    http: unarr_core::http::Clients,
}

/// How the program applies a log level.
type LogLevelHook = Box<dyn Fn(&unarr_core::config::HostConfig) + Send + Sync>;

/// What `POST /system/shutdown` and `/system/restart` ask of the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Shutdown,
    Restart,
}

/// `TimeSpan.FromMinutes(30)`.
const RELEASE_CACHE_TTL: chrono::Duration = chrono::Duration::minutes(30);

/// Cheaply cloneable handle to everything a handler needs.
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl AppState {
    /// Prowlarr's indexer layer, on this personality's database and HTTP
    /// clients.
    pub fn prowlarr(&self) -> &Arc<unarr_core::prowlarr::service::Service> {
        self.0.prowlarr_service.get_or_init(|| {
            let service = unarr_core::prowlarr::service::Service::shared(
                self.0.db.clone(),
                self.0.http.client.clone(),
                self.0.http.no_redirect.clone(),
            );
            service.set_definitions(self.prowlarr_definitions().definitions());
            // The indexer proxies' clients follow Settings > General's
            // certificate checks, as the shared clients do.
            service.set_outbound(self.0.http.outbound.clone());
            service
        })
    }

    /// Prowlarr's applications and their sync.
    pub fn applications(&self) -> &Arc<unarr_core::prowlarr::applications::Applications> {
        self.0.applications.get_or_init(|| {
            Arc::new(unarr_core::prowlarr::applications::Applications::new(
                self.0.db.clone(),
                self.0.http.client.clone(),
                self.prowlarr().clone(),
                self.settings().host.api_key.clone(),
            ))
        })
    }

    /// Radarr's movie index, kept ready.
    pub fn movie_index(&self) -> &crate::routes::radarr::movie_index::MovieIndex {
        self.0
            .movie_index
            .get_or_init(|| crate::routes::radarr::movie_index::MovieIndex::new(self))
    }

    /// Radarr's collections, kept ready.
    pub fn collection_index(&self) -> &crate::routes::radarr::collection_index::CollectionIndex {
        self.0
            .collection_index
            .get_or_init(|| crate::routes::radarr::collection_index::CollectionIndex::new(self))
    }

    /// Prowlarr's indexer definitions.
    pub fn prowlarr_definitions(&self) -> crate::prowlarr::Catalogue {
        self.0
            .prowlarr
            .get_or_init(|| crate::prowlarr::Catalogue::for_app_data(&self.0.runtime.app_data))
            .clone()
    }

    pub fn new(
        personality: Personality,
        db: Db,
        settings: Settings,
        runtime: RuntimeInfo,
        logs: LogBuffer,
    ) -> AppState {
        // The applications of this process tell this Prowlarr, by its key,
        // which searches are interactive (`INTERACTIVE_HEADER`).
        if personality == Personality::Prowlarr {
            unarr_core::indexers::set_own_prowlarr_key(None, &settings.host.api_key);
        }
        // The series side takes the process-wide clients; any other
        // personality has its own, so that the proxy and certificate
        // settings saved for one never reach another's requests.
        let http = match personality {
            Personality::Sonarr => unarr_core::http::Clients::process(),
            Personality::Radarr | Personality::Prowlarr => unarr_core::http::Clients::new(personality),
            Personality::Lidarr => unarr_core::http::Clients::new(personality),
        };
        let clients = DownloadClientService::with_client(
            db.clone(),
            http.client.clone(),
            unarr_core::downloadclients::App::of(personality),
        )
        .with_no_redirect(http.no_redirect.clone());
        let movie_downloads = Arc::new(unarr_core::movies::downloads::MovieDownloads::new(
            db.clone(),
            DownloadClientService::with_client(
                db.clone(),
                http.client.clone(),
                unarr_core::downloadclients::App::of(personality),
            )
            .with_no_redirect(http.no_redirect.clone()),
        ));
        let music_downloads = Arc::new(unarr_core::music::downloads::MusicDownloads::new(
            db.clone(),
            DownloadClientService::with_client(
                db.clone(),
                http.client.clone(),
                unarr_core::downloadclients::App::of(personality),
            )
            .with_no_redirect(http.no_redirect.clone()),
        ));
        let downloads = Arc::new(Downloads::new(db.clone(), clients));
        // The indexer client keeps the capabilities it has read, so there
        // is one per personality for the life of the process: Sonarr's is
        // the process-wide one, any other is made here and never dropped.
        let indexers: &'static IndexerClient = match personality {
            Personality::Sonarr => unarr_core::indexers::shared(),
            _ => Box::leak(Box::new(IndexerClient::for_personality(
                http.client.clone(),
                personality,
            ))),
        };
        AppState(Arc::new(Inner {
            personality,
            downloads,
            movie_downloads,
            music_downloads,
            music_releases: Mutex::new(HashMap::new()),
            db,
            settings: std::sync::RwLock::new(Arc::new(settings)),
            runtime,
            logs,
            hub: Hub::new(),
            fixed_now: Arc::new(Mutex::new(None)),
            releases: Mutex::new(HashMap::new()),
            movie_releases: Mutex::new(HashMap::new()),
            commands: OnceLock::new(),
            prowlarr: OnceLock::new(),
            prowlarr_service: OnceLock::new(),
            applications: OnceLock::new(),
            movie_index: OnceLock::new(),
            collection_index: OnceLock::new(),
            push_lock: tokio::sync::Mutex::new(()),
            auth_cookie: std::sync::OnceLock::new(),
            url_base: std::sync::OnceLock::new(),
            starting: std::sync::atomic::AtomicBool::new(false),
            metadata: Mutex::new(None),
            session_secret: OnceLock::new(),
            lifecycle: tokio::sync::watch::channel(None).0,
            log_level: OnceLock::new(),
            http,
            indexers,
        }))
    }

    /// Start the command runtime: the queue, its workers, the scheduler,
    /// and the relay of its events to SignalR. Needs a Tokio runtime; call
    /// once.
    pub async fn start_runtime(&self) -> anyhow::Result<()> {
        if self.0.commands.get().is_some() {
            return Ok(());
        }
        self.apply_network_settings().await?;
        let fixed = self.0.fixed_now.clone();
        let clock: unarr_core::commands::executor::Clock =
            Arc::new(move || fixed.lock().recover().unwrap_or_else(Utc::now));
        let identity = unarr_core::notifications::Identity {
            instance_name: self.settings().instance_name.clone(),
            url_base: self.settings().url_base.clone(),
            app_name: self.personality().app_name().to_string(),
            app_version: crate::compat::emulated_version(self.personality()).to_string(),
            media_cover_dir: Some(self.runtime().media_cover_dir.clone()),
            ..unarr_core::notifications::Identity::default()
        };
        let runtime = match self.personality() {
            // Radarr: the same queue, workers and scheduler, the commands
            // about movies done by its own downloads and searches.
            Personality::Radarr => {
                let side = unarr_core::movies::commands::MovieSide {
                    downloads: self.movie_downloads().clone(),
                    search: self.movie_search(),
                    indexers: self.indexer_service(),
                    http: Some(self.http().client.clone()),
                    notification_http: Some(self.http().no_redirect.clone()),
                };
                Runtime::new_radarr(self.db().clone(), side, clock, identity).await?
            }
            // Lidarr: the same, the commands about music done by its own
            // downloads and searches.
            Personality::Lidarr => {
                let side = unarr_core::music::commands::MusicSide {
                    downloads: self.music_downloads().clone(),
                    search: self.music_search(),
                    indexers: self.indexer_service(),
                    http: Some(self.http().client.clone()),
                    notification_http: Some(self.http().no_redirect.clone()),
                };
                Runtime::new_lidarr(self.db().clone(), side, clock, identity).await?
            }
            // Prowlarr: its own commands and tasks, no media.
            Personality::Prowlarr => {
                Runtime::new_prowlarr(
                    self.db().clone(),
                    Some(self.http().client.clone()),
                    Some(self.http().no_redirect.clone()),
                    clock,
                    identity,
                )
                .await?
            }
            _ => Runtime::new(self.db().clone(), self.downloads().clone(), clock, identity).await?,
        };
        if let Some(upstreams) = self.0.metadata.lock().recover().clone() {
            runtime.set_upstreams(upstreams);
        }
        runtime.set_backup(self.backup_context());
        runtime.set_media_cover_dir(self.runtime().media_cover_dir.clone());
        runtime.set_host_hooks(self.host_hooks());
        if self.personality() == Personality::Prowlarr {
            let service = self.prowlarr().clone();
            runtime.set_definition_hooks(unarr_core::commands::DefinitionHooks {
                dir: self.runtime().app_data.join("Definitions"),
                http: self.http().client.clone(),
                updated: Arc::new(move || service.clear_definitions()),
            });
            runtime.set_applications(self.applications().clone());
            runtime.set_prowlarr_service(self.prowlarr().clone());
            // `IndexerDownloadEvent`: the notifications hear of each grab.
            let notifier = runtime.notifier().clone();
            let state = self.clone();
            self.prowlarr().set_grab_listener(Arc::new(move |grab| {
                let notifier = notifier.clone();
                let now = state.now();
                Box::pin(async move {
                    // On a task of its own: a client that gives up while a
                    // script runs must not keep the grab from the
                    // connections that follow.
                    let told = tokio::spawn(async move { notifier.on_prowlarr_grab(&grab, now).await });
                    if let Err(e) = told.await {
                        tracing::error!(error = %e, "the notifications of a grab failed");
                    }
                })
            }));
        }
        runtime.start();
        let mut events = runtime.subscribe();
        let state = self.clone();
        // Radarr's movie events go to the hub on a task of their own.
        let (movie_events, movie_events_rx) = tokio::sync::mpsc::unbounded_channel();
        if self.personality() == Personality::Radarr {
            tokio::spawn(crate::routes::radarr::movies::relay_movie_events(
                self.clone(),
                movie_events_rx,
            ));
        }
        tokio::spawn(async move {
            use crate::routes::radarr::movies::HubMovieEvent;
            loop {
                let received = events.recv().await;
                if matches!(received, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    break;
                }
                // A panic while one event is told costs that event: the
                // relay goes on with the next, or the UI would hear of
                // nothing until the restart.
                let told = unarr_core::panics::catch(async {
                    match received {
                        Ok(Event::CommandUpdated(c)) => {
                            state.hub().broadcast(
                            "command",
                            json!({"action": "updated", "resource": crate::routes::command::command_resource(state.personality(), &c)}),
                        );
                            // `CommandController`: once the old commands are
                            // gone the UI reads the list again. Recorded from
                            // both hubs, for a clean-up the API asked for: the
                            // scheduler's own sends no updates, so none comes
                            // here.
                            if c.name() == "MessagingCleanup"
                                && c.status == unarr_core::commands::CommandStatus::Completed
                            {
                                state.hub().broadcast("command", json!({"action": "sync"}));
                            }
                        }
                        Ok(Event::QueueUpdated) => match state.personality() {
                            Personality::Radarr => crate::routes::radarr::queue::broadcast_queue(&state),
                            Personality::Lidarr => crate::routes::lidarr::queue::broadcast_queue(&state),
                            _ => crate::routes::queue::broadcast_queue(&state),
                        },
                        Ok(Event::HealthChanged) => {
                            state.hub().broadcast("health", json!({"action": "sync"}))
                        }
                        Ok(Event::CommandExecuted { name }) => {
                            state.hub().broadcast("system/task", json!({"action": "sync"}));
                            // `QualityDefinitionController`: the list as the
                            // reset left it. Recorded from Sonarr's hub and
                            // seen on Radarr's, for which the command is not
                            // there yet.
                            if name == "ResetQualityDefinitions" {
                                state
                                    .hub()
                                    .broadcast("qualitydefinition", json!({"action": "sync"}));
                            }
                        }
                        Ok(Event::EpisodesGrabbed { episode_ids }) => {
                            crate::relay::relay_grab(&state, &episode_ids).await
                        }
                        Ok(Event::MovieGrabbed { movie_id }) => {
                            let _ = movie_events.send(HubMovieEvent::Grabbed(movie_id));
                        }
                        Ok(Event::AlbumsGrabbed { album_ids }) => {
                            crate::routes::lidarr::queue::broadcast_albums(&state, &album_ids).await
                        }
                        Ok(Event::Import(e)) => crate::relay::relay_import(&state, &e).await,
                        Ok(Event::MusicImport(e)) => {
                            crate::routes::lidarr::import::broadcast_import(&state, &e).await
                        }
                        Ok(Event::MovieImport(e)) => {
                            let _ = movie_events.send(HubMovieEvent::Import(e));
                        }
                        Ok(Event::SeriesUpdated { series_id }) => {
                            crate::relay::broadcast_series(&state, series_id).await
                        }
                        Ok(Event::MovieUpdated { movie_id }) | Ok(Event::MovieCoversUpdated { movie_id }) => {
                            let _ = movie_events.send(HubMovieEvent::Updated(movie_id));
                        }
                        Ok(Event::MovieDeleted { movie_id }) => {
                            let _ = movie_events.send(HubMovieEvent::Deleted(movie_id));
                        }
                        Ok(Event::CollectionChanged {
                            collection_id,
                            action,
                        }) => {
                            crate::routes::radarr::movies::broadcast_collection(&state, collection_id, action)
                                .await
                        }
                        // Radarr's movie events are told on their own task:
                        // the marker goes there after them.
                        Ok(Event::Flushed(told)) => {
                            if state.personality() != Personality::Radarr
                                || movie_events.send(HubMovieEvent::Flushed(told.clone())).is_err()
                            {
                                told.notify_one();
                            }
                        }
                        Err(_) => {}
                    }
                });
                if let Err(panic) = told.await {
                    tracing::error!("The hub relay {panic}; the event is not sent");
                }
            }
        });
        let _ = self.0.commands.set(runtime);
        Ok(())
    }

    /// Ask the metadata hosts through `upstreams` instead of directly.
    /// Takes effect at once when the runtime is up, else when it starts.
    pub fn set_metadata_upstreams(&self, upstreams: unarr_core::metadata::Upstreams) {
        if let Some(runtime) = self.0.commands.get() {
            runtime.set_upstreams(upstreams.clone());
        }
        *self.0.metadata.lock().recover() = Some(upstreams);
    }

    /// A provider changed: the health checks that follow one, in the
    /// background, when the runtime is up.
    pub fn providers_changed(&self) {
        self.check_health_after(unarr_core::health::CheckSet::Providers);
    }

    /// Something a health check reads was saved: the checks the originals
    /// tie to that event (`CheckOn`), in the background after the
    /// debounce, when the runtime is up.
    pub fn check_health_after(&self, set: unarr_core::health::CheckSet) {
        if let Ok(runtime) = self.commands() {
            runtime.check_health_later(set);
        }
    }

    /// The command runtime; an error before `start_runtime`.
    pub fn commands(&self) -> anyhow::Result<&Arc<Runtime>> {
        self.0
            .commands
            .get()
            .ok_or_else(|| anyhow::anyhow!("the command runtime is not running"))
    }

    /// Remember a release a search listed.
    pub fn cache_release(&self, key: String, remote: RemoteEpisode) {
        let now = self.now();
        let mut cache = self.0.releases.lock().recover();
        cache.retain(|_, (_, at)| now - *at < RELEASE_CACHE_TTL);
        cache.insert(key, (remote, now));
    }

    /// A release a recent search listed.
    pub fn cached_release(&self, key: &str) -> Option<RemoteEpisode> {
        let now = self.now();
        let cache = self.0.releases.lock().recover();
        cache
            .get(key)
            .filter(|(_, at)| now - *at < RELEASE_CACHE_TTL)
            .map(|(r, _)| r.clone())
    }

    /// The name of the session cookie: `<InstanceName>Auth`, its letters
    /// stripped of their diacritics (`é` is `e`) and then anything but an
    /// ASCII letter or digit dropped. The originals build it once, so a
    /// renamed instance keeps its sessions until the next start.
    pub fn auth_cookie(&self) -> &str {
        self.0
            .auth_cookie
            .get_or_init(|| format!("{}Auth", cookie_name_part(&self.settings().instance_name)))
    }

    /// The URL base as it was when the router was made: where the routes
    /// are, and what the generated pages, the manifest and the session
    /// cookie name until the restart, as in the originals, whose mappers
    /// and `UsePathBase` read it once. What the originals read on each
    /// request (`/initialize.json`, the login's redirects) reads the
    /// settings.
    pub fn url_base(&self) -> &str {
        self.0.url_base.get_or_init(|| self.settings().url_base.clone())
    }

    /// Whether requests are still answered 503: from [`Self::set_starting`]
    /// until the command runtime has started.
    pub fn is_starting(&self) -> bool {
        self.0.starting.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Answer 503 until the runtime has started (`IsStarting`). The caller
    /// does both ends: the daemon sets it before it listens and clears it
    /// once [`Self::start_runtime`] has returned, which leaves it alone.
    pub fn set_starting(&self, starting: bool) {
        self.0
            .starting
            .store(starting, std::sync::atomic::Ordering::Release);
    }

    /// `ReconfigureLogging`: how the program changes what it logs when the
    /// level of Settings > General is saved. Set once, by the daemon.
    pub fn set_log_level_hook(
        &self,
        apply: impl Fn(&unarr_core::config::HostConfig) + Send + Sync + 'static,
    ) {
        let _ = self.0.log_level.set(Box::new(apply));
    }

    /// Log at the levels and in the console format the settings now say
    /// (`LogLevel`, `ConsoleLogLevel`, `ConsoleLogFormat`).
    pub fn apply_log_level(&self) {
        if let Some(apply) = self.0.log_level.get() {
            apply(&self.settings().host);
        }
    }

    /// Put the outgoing-connection settings of the configuration table to
    /// work: the proxy and the certificate checks. At start, and after
    /// every save of Settings > General.
    pub async fn apply_network_settings(&self) -> anyhow::Result<()> {
        let outbound = self
            .db()
            .call(|conn| unarr_core::outbound::Outbound::load(conn))
            .await?;
        self.0.http.outbound.set(outbound);
        if let Some(prowlarr) = self.0.prowlarr_service.get() {
            prowlarr.proxies_changed();
        }
        Ok(())
    }

    /// The HTTP clients of this personality.
    pub fn http(&self) -> &unarr_core::http::Clients {
        &self.0.http
    }

    /// Where the metadata and artwork hosts are asked: the real ones,
    /// unless a mock was set.
    pub fn metadata_upstreams(&self) -> unarr_core::metadata::Upstreams {
        self.0
            .metadata
            .lock()
            .recover()
            .clone()
            .unwrap_or_else(unarr_core::metadata::Upstreams::real)
    }

    /// The key session cookies are signed with: random, made on first use
    /// and kept in the database, so sessions outlive a restart and a change
    /// of the API key, as the originals' do.
    pub fn session_secret(&self) -> &[u8] {
        self.0.session_secret.get_or_init(|| {
            const KEY: &str = "session.secret";
            let stored = self.db().call_blocking(|conn| {
                if let Some(secret) = unarr_core::store::config::meta(conn, KEY)? {
                    return Ok(secret);
                }
                let secret = unarr_core::random::hex::<32>()?;
                unarr_core::store::config::set_meta(conn, KEY, &secret)?;
                Ok(secret)
            });
            match stored {
                Ok(secret) => secret.into_bytes(),
                Err(e) => {
                    // Sessions then end with the process. Still a key nobody
                    // can guess, or no key at all.
                    tracing::warn!(error = %e, "could not keep the session key; using one for this run");
                    unarr_core::random::hex::<32>()
                        .expect("random bytes for the session key")
                        .into_bytes()
                }
            }
        })
    }

    /// Ask the daemon to stop, or to stop and start again
    /// (`LifecycleService`). Nothing happens when no daemon listens, as in
    /// the tests.
    pub fn request_lifecycle(&self, what: Lifecycle) {
        self.0.lifecycle.send_replace(Some(what));
    }

    /// Resolves with the first shutdown or restart asked through the API.
    pub async fn lifecycle_requested(&self) -> Lifecycle {
        let mut requests = self.0.lifecycle.subscribe();
        loop {
            if let Some(what) = *requests.borrow_and_update() {
                return what;
            }
            if requests.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    pub fn push_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.0.push_lock
    }

    /// `ReleaseController`'s cache for Radarr: a release a search listed,
    /// kept half an hour for the grab that may follow.
    pub fn cache_movie_release(&self, key: String, remote: unarr_core::movies::decision::RemoteMovie) {
        let now = self.now();
        let mut cache = self.0.movie_releases.lock().recover();
        cache.retain(|_, (_, at)| now - *at < chrono::Duration::minutes(30));
        cache.insert(key, (remote, now));
    }

    pub fn cached_movie_release(&self, key: &str) -> Option<unarr_core::movies::decision::RemoteMovie> {
        let now = self.now();
        let cache = self.0.movie_releases.lock().recover();
        cache
            .get(key)
            .filter(|(_, at)| now - *at < chrono::Duration::minutes(30))
            .map(|(remote, _)| remote.clone())
    }

    /// The indexers of this personality, asked through its own client.
    pub fn indexer_service(&self) -> unarr_core::indexers::IndexerService {
        unarr_core::indexers::IndexerService::with_client(self.db().clone(), self.0.indexers)
    }

    /// Radarr's searches, on this personality's indexers.
    pub fn movie_search(&self) -> unarr_core::movies::search::MovieSearchService {
        unarr_core::movies::search::MovieSearchService::new(self.db().clone(), self.indexer_service())
            .with_queue(self.movie_downloads().queue_source())
    }

    /// Lidarr's searches, on this personality's indexers.
    pub fn music_search(&self) -> unarr_core::music::search::MusicSearchService {
        unarr_core::music::search::MusicSearchService::new(self.db().clone(), self.indexer_service())
            .with_queue(self.music_downloads().queue_source())
    }

    /// Lidarr's grabs, tracked downloads and queue.
    pub fn music_downloads(&self) -> &Arc<unarr_core::music::downloads::MusicDownloads> {
        &self.0.music_downloads
    }

    /// `ReleaseController`'s cache for Lidarr: a release a search listed,
    /// kept half an hour for a grab.
    pub fn cache_music_release(&self, key: String, remote: unarr_core::music::decision::RemoteAlbum) {
        let now = self.now();
        let mut cache = self.0.music_releases.lock().recover();
        cache.retain(|_, (_, at)| now - *at < RELEASE_CACHE_TTL);
        cache.insert(key, (remote, now));
    }

    pub fn cached_music_release(&self, key: &str) -> Option<unarr_core::music::decision::RemoteAlbum> {
        let now = self.now();
        let cache = self.0.music_releases.lock().recover();
        cache
            .get(key)
            .filter(|(_, at)| now - *at < RELEASE_CACHE_TTL)
            .map(|(r, _)| r.clone())
    }

    /// Radarr's grabs, tracked downloads and queue.
    pub fn movie_downloads(&self) -> &Arc<unarr_core::movies::downloads::MovieDownloads> {
        &self.0.movie_downloads
    }

    /// The personality's indexer client, on its own HTTP client.
    pub fn indexers(&self) -> &'static IndexerClient {
        self.0.indexers
    }

    pub fn downloads(&self) -> &Arc<Downloads> {
        &self.0.downloads
    }

    /// The current time, or the pinned one.
    pub fn now(&self) -> DateTime<Utc> {
        self.0.fixed_now.lock().recover().unwrap_or_else(Utc::now)
    }

    /// Pin (or unpin) the clock. For tests.
    pub fn set_now(&self, at: Option<DateTime<Utc>>) {
        *self.0.fixed_now.lock().recover() = at;
    }

    /// The SignalR fan-out to connected UIs.
    pub fn hub(&self) -> &Hub {
        &self.0.hub
    }

    /// The commands that act on the host itself.
    fn host_hooks(&self) -> unarr_core::commands::HostHooks {
        let logs = self.logs().clone();
        let log_dir = self.runtime().app_data.join("logs");
        let state = self.clone();
        unarr_core::commands::HostHooks {
            clear_log: Arc::new(move || logs.clear()),
            // `DeleteLogFilesService`: every `.txt` of the log folder.
            delete_log_files: Arc::new(move || {
                let Ok(entries) = std::fs::read_dir(&log_dir) else {
                    return Ok(());
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
                        std::fs::remove_file(&path)?;
                    }
                }
                Ok(())
            }),
            // `ConfigFileProvider.Execute(ResetApiKeyCommand)`.
            reset_api_key: Arc::new({
                let state = state.clone();
                move || {
                    let key = unarr_core::random::hex::<16>()?;
                    crate::routes::settings_writes::set_host_override_blocking(&state, "apiKey", json!(key))
                }
            }),
            host_facts: Arc::new(move || {
                let settings = state.settings();
                unarr_core::health::HostFacts {
                    api_key: settings.host.api_key.clone(),
                    allows_every_host: settings.allowed_hosts.allows_everything(),
                    authentication_required: settings.host.authentication_required,
                }
            }),
        }
    }

    /// What backups need to know about this installation.
    pub fn backup_context(&self) -> unarr_core::backup::BackupContext {
        unarr_core::backup::BackupContext {
            personality: self.personality(),
            app_data: self.runtime().app_data.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    pub fn logs(&self) -> &LogBuffer {
        &self.0.logs
    }

    pub fn personality(&self) -> Personality {
        self.0.personality
    }

    pub fn db(&self) -> &Db {
        &self.0.db
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.0.settings.read().recover().clone()
    }

    /// For the panic switch: panic as a writer of the settings, which
    /// every request reads, would.
    #[cfg(feature = "panic-switch")]
    pub fn panic_holding_the_settings(&self) -> ! {
        let _held = self.0.settings.write().recover();
        panic!("the panic switch was set for a holder of the settings")
    }

    /// Install new host settings (a saved `config/host`).
    pub fn set_settings(&self, settings: Settings) {
        // The notifications read the instance name as it is now.
        if let Some(runtime) = self.0.commands.get() {
            runtime.notifier().set_instance_name(&settings.instance_name);
        }
        let key = settings.host.api_key.clone();
        let old = self.settings().host.api_key.clone();
        let changed = old != key;
        *self.0.settings.write().recover() = Arc::new(settings);
        if changed && self.personality() == Personality::Prowlarr {
            unarr_core::indexers::set_own_prowlarr_key(Some(&old), &key);
        }
        // `ApiKeyChangedEvent`: every application's indexers carry the key.
        if changed && self.personality() == Personality::Prowlarr {
            if let Some(applications) = self.0.applications.get() {
                applications.set_api_key(key.clone());
                if tokio::runtime::Handle::try_current().is_ok() {
                    let now = self.now();
                    applications.spawn(move |a| async move { a.api_key_changed(key, now).await });
                }
            }
        }
    }

    pub fn runtime(&self) -> &RuntimeInfo {
        &self.0.runtime
    }
}

/// `RemoveDiacritics`, then `[^a-z0-9]+` removed without case: what of an
/// instance name goes into the cookie's.
fn cookie_name_part(instance_name: &str) -> String {
    use unicode_normalization::char::is_combining_mark;
    use unicode_normalization::UnicodeNormalization;
    instance_name
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_cookie_name_keeps_the_letters_under_the_diacritics() {
        assert_eq!(super::cookie_name_part("Sonarr Ünï Çafé"), "SonarrUniCafe");
        assert_eq!(super::cookie_name_part("Sonarr 4K (Salotto)"), "Sonarr4KSalotto");
        assert_eq!(super::cookie_name_part("Radarr ñ-日本"), "Radarrn");
    }
}
