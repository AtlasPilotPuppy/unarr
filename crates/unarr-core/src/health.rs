//! Health checks, after the originals' `HealthCheckService` and the checks
//! in `HealthCheck/Checks` that concern acquisition: indexers and download
//! clients configured, reachable and not in back-off, sorting and remote
//! paths on the clients, the root folders of the library and the import
//! lists. Each check answers with the originals' source name, severity,
//! message and wiki link, so the UI shows what it would show them.
//!
//! Radarr's `SqliteVersionCheck` is not ported: it reports an SQLite older
//! than 3.9.0 on Linux, and Unarr links the SQLite of `rusqlite`'s
//! `bundled` feature into its binary, far newer than that, so the
//! condition cannot occur. Sonarr 4.0.20 has no such check.

use chrono::{DateTime, Duration, Utc};

use crate::downloadclients::remote_path;
use crate::downloadclients::{
    Client, ClientError, ClientKind, DownloadClientDefinition, DownloadClientService,
};
use crate::indexers::{IndexerDefinition, IndexerService};
use crate::model::ProviderKind;
use crate::store;
use crate::store::provider_status::ProviderStatus;

/// `HealthCheckResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthType {
    Ok,
    Notice,
    Warning,
    Error,
}

impl HealthType {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthType::Ok => "ok",
            HealthType::Notice => "notice",
            HealthType::Warning => "warning",
            HealthType::Error => "error",
        }
    }
}

/// `HealthCheck`: one check's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthCheck {
    /// The originals' class name (`IndexerRssCheck`), which the UI keys on.
    pub source: &'static str,
    pub kind: HealthType,
    pub message: String,
    pub wiki_url: String,
}

impl HealthCheck {
    fn ok(source: &'static str) -> HealthCheck {
        HealthCheck {
            source,
            kind: HealthType::Ok,
            message: String::new(),
            wiki_url: String::new(),
        }
    }

    fn new(source: &'static str, kind: HealthType, message: String, fragment: &str) -> HealthCheck {
        HealthCheck {
            source,
            kind,
            message,
            wiki_url: format!("https://wiki.servarr.com/sonarr/system{fragment}"),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.kind == HealthType::Ok
    }
}

/// Which checks to run: all of them (startup, schedule, a manual
/// `CheckHealth`), those that follow a provider change, those that
/// follow a provider's status change (cheap, plus the clients' reach), or
/// those the originals' `CheckOn` attributes tie to an event: an import
/// that failed or succeeded, a save of the settings, of a root folder, of
/// a remote path mapping or of an import list, a series deleted or moved.
/// The sets of the saves are the attributes of Sonarr 4.0.20's checks,
/// read from its assembly, less the checks Unarr does not have
/// (`RemovedSeriesCheck`, `UpdateCheck`); its log shows the same checks
/// starting five seconds after each of those saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSet {
    All,
    Providers,
    Statuses,
    /// `EpisodeImportFailedEvent`: the checks that look for the cause.
    ImportFailed,
    /// `EpisodeImportedEvent`: the checks whose failure an import clears.
    ImportSucceeded,
    /// `ConfigSavedEvent`: a save of the settings kept in the database,
    /// the proxy's among them.
    ConfigSaved,
    /// `ModelEvent<RootFolder>`: a root folder added; one removed raises
    /// no event. Not `RootFolderCheck`, which the originals tie to the
    /// series instead.
    RootFolders,
    /// `ModelEvent<RemotePathMapping>`: a mapping added or changed; one
    /// removed raises no event.
    RemotePathMappings,
    /// `ConfigFileSavedEvent`: a save of the settings kept in
    /// `config.xml` (the host and UI pages).
    ConfigFileSaved,
    /// `ProviderUpdatedEvent<IImportList>` and its `Deleted` twin; adding
    /// a list runs nothing.
    ImportLists,
    /// `ProviderStatusChangedEvent<IImportList>`: a list's fetch failed,
    /// or succeeded after failing.
    ImportListStatuses,
    /// `ProviderUpdatedEvent<INotification>`, its `Deleted` twin and
    /// `ProviderStatusChangedEvent<INotification>`; adding one runs
    /// nothing.
    Notifications,
    /// `SeriesDeletedEvent` and `SeriesMovedEvent`.
    SeriesGone,
    /// Radarr's `MovieRefreshCompleteEvent`, and a `MovieUpdatedEvent` or
    /// `MoviesDeletedEvent` about a movie TMDB no longer has.
    MoviesRefreshed,
    /// Radarr's `MoviesDeletedEvent` and `MovieMovedEvent`.
    MoviesGone,
    /// Radarr's `CollectionRefreshCompleteEvent`, `CollectionEditedEvent`
    /// and `CollectionDeletedEvent`.
    Collections,
    /// Radarr's `ModelEvent<NamingConfig>`: the naming settings saved.
    NamingSaved,
}

/// `CheckOnCondition`: whether a check tied to an event runs only while
/// it is passing (to catch a new failure) or only while failing (to see
/// it clear).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Always,
    SuccessfulOnly,
    FailedOnly,
}

/// What `EpisodeImportFailedEvent` carries for `RemotePathMappingCheck`.
#[derive(Debug, Clone, Default)]
pub struct ImportFailure {
    /// The file the import worked on, when it got that far.
    pub path: Option<String>,
    pub download_client: Option<String>,
    pub download_id: Option<String>,
    /// Where the client says the download is, as this process sees it.
    pub output_path: Option<String>,
}

/// What the checks read and ask.
pub struct Context<'a> {
    /// The application the verdicts are of: its name in the wiki links,
    /// its library where a check reads one.
    pub personality: crate::Personality,
    pub db: &'a crate::db::Db,
    pub indexers: &'a IndexerService,
    pub clients: &'a DownloadClientService,
    pub now: DateTime<Utc>,
    pub is_docker: bool,
    pub import_failure: Option<&'a ImportFailure>,
    /// The Servarr services' ping, which the proxy check asks through the
    /// proxy (a mock's, in the tests).
    pub services_ping: String,
    /// The application's own HTTP client, over its own proxy and
    /// certificate settings: the proxy check asks through it, as each
    /// original's `ProxyCheck` asks through its own `IHttpClient`.
    pub http: &'a reqwest::Client,
    /// Prowlarr's `Definitions` folder, when the runtime knows it.
    pub definitions_dir: Option<std::path::PathBuf>,
    /// Prowlarr's indexer layer, which tests the indexer proxies; `None`
    /// for the other applications (the check then passes).
    pub prowlarr: Option<std::sync::Arc<crate::prowlarr::service::Service>>,
    /// The Servarr services' clock (`/time`) that `SystemTimeCheck` asks;
    /// `None` skips the check, as a debug build of the original does.
    pub services_time: Option<String>,
    /// What `config.xml` says, as the server applies it; `None` where no
    /// server runs (the checks that read it then pass).
    pub host: Option<HostFacts>,
}

/// The `config.xml` settings the checks of the server read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// `ApiKey`, after the environment's override.
    pub api_key: String,
    /// `AllowedHosts` lists no host, or `*` (Radarr and Prowlarr leaving
    /// out the bind addresses first): requests for any host are served.
    pub allows_every_host: bool,
    pub authentication_required: crate::config::AuthenticationRequired,
}

type Check = for<'a> fn(
    &'a Context<'a>,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = anyhow::Result<HealthCheck>> + Send + 'a>,
>;

macro_rules! check {
    ($f:ident) => {
        (|ctx| Box::pin($f(ctx))) as Check
    };
}

/// The checks of a set with their source names and conditions, in the
/// originals' registration order.
fn checks(set: CheckSet) -> Vec<(&'static str, Condition, Check)> {
    use Condition::*;
    match set {
        CheckSet::All | CheckSet::Providers | CheckSet::Statuses => {
            let mut out = vec![
                ("IndexerRssCheck", Always, check!(indexer_rss)),
                ("IndexerSearchCheck", Always, check!(indexer_search)),
                ("IndexerStatusCheck", Always, check!(indexer_status)),
                (
                    "IndexerLongTermStatusCheck",
                    Always,
                    check!(indexer_long_term_status),
                ),
                ("DownloadClientCheck", Always, check!(download_client_reach)),
                (
                    "DownloadClientStatusCheck",
                    Always,
                    check!(download_client_status),
                ),
            ];
            // Prowlarr's: its applications' back-off, which a change to one
            // or to its status runs, and the indexers enabled at all.
            out.extend([
                ("ApplicationStatusCheck", Always, check!(application_status)),
                (
                    "ApplicationLongTermStatusCheck",
                    Always,
                    check!(application_long_term_status),
                ),
                ("IndexerCheck", Always, check!(indexer_enabled)),
            ]);
            if set != CheckSet::Providers {
                out.extend([
                    ("ImportListStatusCheck", Always, check!(import_list_status)),
                    ("NotificationStatusCheck", Always, check!(notification_status)),
                ]);
            }
            if set != CheckSet::Statuses {
                out.extend([
                    (
                        "IndexerDownloadClientCheck",
                        Always,
                        check!(indexer_download_client),
                    ),
                    ("IndexerNoDefinitionCheck", Always, check!(indexer_no_definition)),
                    ("OutdatedDefinitionCheck", Always, check!(outdated_definition)),
                    // Prowlarr's, tied to its proxies' and indexers' saves.
                    ("IndexerProxyStatusCheck", Always, check!(indexer_proxy_status)),
                    ("IndexerVIPCheck", Always, check!(indexer_vip)),
                    ("IndexerVIPExpiredCheck", Always, check!(indexer_vip_expired)),
                    (
                        "DownloadClientSortingCheck",
                        Always,
                        check!(download_client_sorting),
                    ),
                    ("RemotePathMappingCheck", Always, check!(remote_path_mapping)),
                    (
                        "DownloadClientRootFolderCheck",
                        Always,
                        check!(download_client_root_folder),
                    ),
                    (
                        "ImportListRootFolderCheck",
                        Always,
                        check!(import_list_root_folder),
                    ),
                    ("ImportMechanismCheck", Always, check!(import_mechanism)),
                    (
                        "DownloadClientRemovesCompletedDownloadsCheck",
                        Always,
                        check!(download_client_removes_completed_downloads),
                    ),
                ]);
            }
            if set == CheckSet::All {
                out.extend([
                    ("FpcalcCheck", Always, check!(fpcalc)),
                    ("RootFolderCheck", Always, check!(root_folder)),
                    (
                        "MovieCollectionRootFolderCheck",
                        Always,
                        check!(movie_collection_root_folder),
                    ),
                    ("RecyclingBinCheck", Always, check!(recycling_bin)),
                    ("MountCheck", Always, check!(mount)),
                    ("NamingConfigCheck", Always, check!(naming_config)),
                    ("ProxyCheck", Always, check!(proxy)),
                    ("RemovedMovieCheck", Always, check!(removed_movie)),
                    ("ApiKeyValidationCheck", Always, check!(api_key_validation)),
                    ("AllowedHostsCheck", Always, check!(allowed_hosts)),
                    // Prowlarr's, tied to no event: the schedule and the
                    // start run it.
                    ("SystemTimeCheck", Always, check!(system_time)),
                    // Unarr's own, last.
                    ("ScriptImportCheck", Always, check!(script_import)),
                    ("CustomScriptCheck", Always, check!(custom_script)),
                ]);
            }
            out
        }
        CheckSet::ImportFailed => vec![
            ("RootFolderCheck", SuccessfulOnly, check!(root_folder)),
            (
                "ImportListRootFolderCheck",
                SuccessfulOnly,
                check!(import_list_root_folder),
            ),
            ("RecyclingBinCheck", SuccessfulOnly, check!(recycling_bin)),
            (
                "RemotePathMappingCheck",
                SuccessfulOnly,
                check!(remote_path_mapping_after_failure),
            ),
        ],
        CheckSet::ImportSucceeded => vec![
            ("RootFolderCheck", FailedOnly, check!(root_folder)),
            (
                "ImportListRootFolderCheck",
                FailedOnly,
                check!(import_list_root_folder),
            ),
            ("RecyclingBinCheck", FailedOnly, check!(recycling_bin)),
        ],
        CheckSet::ConfigSaved => vec![
            ("ImportMechanismCheck", Always, check!(import_mechanism)),
            ("ProxyCheck", Always, check!(proxy)),
            ("ApiKeyValidationCheck", Always, check!(api_key_validation)),
            ("ScriptImportCheck", Always, check!(script_import)),
        ],
        CheckSet::ConfigFileSaved => vec![("AllowedHostsCheck", Always, check!(allowed_hosts))],
        CheckSet::RootFolders => vec![
            (
                "DownloadClientSortingCheck",
                Always,
                check!(download_client_sorting),
            ),
            (
                "DownloadClientRootFolderCheck",
                Always,
                check!(download_client_root_folder),
            ),
            (
                "ImportListRootFolderCheck",
                Always,
                check!(import_list_root_folder),
            ),
            (
                "DownloadClientRemovesCompletedDownloadsCheck",
                Always,
                check!(download_client_removes_completed_downloads),
            ),
            (
                "MovieCollectionRootFolderCheck",
                Always,
                check!(movie_collection_root_folder),
            ),
        ],
        CheckSet::RemotePathMappings => vec![
            (
                "DownloadClientSortingCheck",
                Always,
                check!(download_client_sorting),
            ),
            ("RemotePathMappingCheck", Always, check!(remote_path_mapping)),
            (
                "DownloadClientRootFolderCheck",
                Always,
                check!(download_client_root_folder),
            ),
            (
                "DownloadClientRemovesCompletedDownloadsCheck",
                Always,
                check!(download_client_removes_completed_downloads),
            ),
        ],
        CheckSet::ImportLists => vec![
            (
                "ImportListRootFolderCheck",
                Always,
                check!(import_list_root_folder),
            ),
            ("ImportListStatusCheck", Always, check!(import_list_status)),
        ],
        CheckSet::ImportListStatuses => {
            vec![("ImportListStatusCheck", Always, check!(import_list_status))]
        }
        CheckSet::Notifications => vec![
            ("NotificationStatusCheck", Always, check!(notification_status)),
            ("CustomScriptCheck", Always, check!(custom_script)),
        ],
        CheckSet::SeriesGone => vec![
            (
                "ImportListRootFolderCheck",
                Always,
                check!(import_list_root_folder),
            ),
            ("RootFolderCheck", Always, check!(root_folder)),
        ],
        CheckSet::MoviesRefreshed => vec![("RemovedMovieCheck", Always, check!(removed_movie))],
        CheckSet::MoviesGone => vec![
            ("RootFolderCheck", Always, check!(root_folder)),
            (
                "ImportListRootFolderCheck",
                Always,
                check!(import_list_root_folder),
            ),
        ],
        CheckSet::Collections => vec![(
            "MovieCollectionRootFolderCheck",
            Always,
            check!(movie_collection_root_folder),
        )],
        CheckSet::NamingSaved => vec![("NamingConfigCheck", Always, check!(naming_config))],
    }
}

/// Run the checks of some sets, each once, those with a condition only
/// when the standing verdicts allow; every verdict, ok or not, in order.
pub async fn run(ctx: &Context<'_>, sets: &[CheckSet], standing: &[HealthCheck]) -> Vec<HealthCheck> {
    let mut seen: Vec<&'static str> = Vec::new();
    let mut out = Vec::new();
    for set in sets {
        for (source, condition, check) in checks(*set) {
            if seen.contains(&source) {
                continue;
            }
            let failing = standing.iter().any(|s| s.source == source);
            let runs = match condition {
                Condition::Always => true,
                Condition::SuccessfulOnly => !failing,
                Condition::FailedOnly => failing,
            };
            if !runs {
                continue;
            }
            if !runs_for(ctx.personality, source) {
                continue;
            }
            seen.push(source);
            match check(ctx).await {
                Ok(mut result) => {
                    if ctx.personality == crate::Personality::Prowlarr {
                        result.wiki_url = result.wiki_url.replace("/sonarr/", "/prowlarr/");
                    }
                    if ctx.personality == crate::Personality::Lidarr {
                        result.wiki_url = result
                            .wiki_url
                            .replace("/sonarr/", "/lidarr/")
                            .replace("-sonarr-", "-lidarr-");
                    }
                    if ctx.personality == crate::Personality::Radarr {
                        // The same pages under the other application's name.
                        result.wiki_url = result
                            .wiki_url
                            .replace("/sonarr/", "/radarr/")
                            .replace("-sonarr-", "-radarr-");
                        // Radarr's strings for the paths of a download
                        // keep two spaces between their sentences.
                        if source == "RemotePathMappingCheck" {
                            result.message = result.message.replace(". ", ".  ");
                        }
                    }
                    out.push(result)
                }
                Err(e) => tracing::error!(source, error = %e, "health check failed to run"),
            }
        }
    }
    out
}

/// Whether a check is the personality's: those of one original alone run
/// behind it.
fn runs_for(personality: crate::Personality, source: &str) -> bool {
    match personality {
        // Prowlarr's checks: those of Prowlarr 3.1's `HealthCheck/Checks`
        // that Unarr has (`AppDataLocationCheck`, `ReleaseBranchCheck`
        // and `UpdateCheck` are about the updater, which Unarr has not).
        crate::Personality::Prowlarr => matches!(
            source,
            "IndexerStatusCheck"
                | "IndexerLongTermStatusCheck"
                | "IndexerNoDefinitionCheck"
                | "OutdatedDefinitionCheck"
                | "IndexerDownloadClientCheck"
                | "DownloadClientStatusCheck"
                | "NotificationStatusCheck"
                | "ApplicationStatusCheck"
                | "ApplicationLongTermStatusCheck"
                | "IndexerCheck"
                | "IndexerProxyStatusCheck"
                | "IndexerVIPCheck"
                | "IndexerVIPExpiredCheck"
                | "ProxyCheck"
                | "ApiKeyValidationCheck"
                | "AllowedHostsCheck"
                | "SystemTimeCheck"
                | "CustomScriptCheck"
        ),
        // The rest of Prowlarr's are its alone.
        _ if matches!(
            source,
            "ApplicationStatusCheck"
                | "ApplicationLongTermStatusCheck"
                | "IndexerCheck"
                | "IndexerProxyStatusCheck"
                | "IndexerVIPCheck"
                | "IndexerVIPExpiredCheck"
                | "SystemTimeCheck"
        ) =>
        {
            false
        }
        // Fingerprinting is Lidarr's alone.
        _ if source == "FpcalcCheck" => personality == crate::Personality::Lidarr,
        // The definitions are Prowlarr's alone.
        _ if matches!(source, "IndexerNoDefinitionCheck" | "OutdatedDefinitionCheck") => false,
        // Import lists are Radarr's with a later milestone.
        crate::Personality::Radarr => source != "ImportListRootFolderCheck",
        // Collections, movies TMDB dropped and the movie folder format
        // are Radarr's alone.
        _ => !matches!(
            source,
            "MovieCollectionRootFolderCheck" | "RemovedMovieCheck" | "NamingConfigCheck"
        ),
    }
}

/// The verdicts that stand after a run: failures replace or join the
/// earlier ones by source, in their first order; passes drop them.
pub fn merge(results: &mut Vec<HealthCheck>, run: Vec<HealthCheck>) -> bool {
    let mut changed = false;
    for r in run {
        let at = results.iter().position(|x| x.source == r.source);
        match (at, r.is_ok()) {
            (Some(i), true) => {
                results.remove(i);
                changed = true;
            }
            (Some(i), false) => {
                if results[i] != r {
                    results[i] = r;
                    changed = true;
                }
            }
            (None, true) => {}
            (None, false) => {
                results.push(r);
                changed = true;
            }
        }
    }
    changed
}

/// The folders of the library: every series', or every movie's.
fn library_paths(
    conn: &rusqlite::Connection,
    personality: crate::Personality,
) -> anyhow::Result<Vec<String>> {
    Ok(match personality {
        crate::Personality::Radarr => crate::movies::store::list_movies(conn)?
            .into_iter()
            .map(|m| m.path)
            .collect(),
        crate::Personality::Lidarr => crate::music::store::list_artists(conn)?
            .into_iter()
            .map(|a| a.path)
            .collect(),
        _ => store::series::list(conn)?.into_iter().map(|s| s.path).collect(),
    })
}

fn names<'a>(it: impl Iterator<Item = &'a str>) -> String {
    it.collect::<Vec<_>>().join(", ")
}

async fn indexer_definitions(ctx: &Context<'_>) -> anyhow::Result<Vec<IndexerDefinition>> {
    if ctx.personality == crate::Personality::Prowlarr {
        return prowlarr_indexers(ctx).await;
    }
    ctx.indexers.definitions().await
}

/// Prowlarr's indexers, every implementation, as the checks read them:
/// one `enable` flag stands for the three of the other applications.
async fn prowlarr_indexers(ctx: &Context<'_>) -> anyhow::Result<Vec<IndexerDefinition>> {
    let all = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::Indexer))
        .await?;
    Ok(all
        .iter()
        .map(|p| {
            let enable = p.attributes["enable"].as_bool().unwrap_or(false);
            IndexerDefinition {
                id: p.id,
                name: p.name.clone(),
                kind: crate::indexers::IndexerKind::Newznab,
                settings: crate::indexers::NewznabSettings::from_value(&p.settings),
                enable_rss: enable,
                enable_automatic_search: enable,
                enable_interactive_search: enable,
                priority: p.attributes["priority"].as_i64().unwrap_or(25),
                download_client_id: p.attributes["downloadClientId"].as_i64().unwrap_or(0),
                season_search_maximum_single_episode_age: 0,
                tags: p.tags.clone(),
            }
        })
        .collect())
}

async fn indexer_statuses(ctx: &Context<'_>) -> anyhow::Result<Vec<(i64, ProviderStatus)>> {
    ctx.db
        .call(|conn| store::provider_status::provider_statuses(conn, ProviderKind::Indexer))
        .await
}

fn enabled(d: &IndexerDefinition) -> bool {
    d.enable_rss || d.enable_automatic_search || d.enable_interactive_search
}

/// `IndexerRssCheck`.
async fn indexer_rss(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "IndexerRssCheck";
    let all = indexer_definitions(ctx).await?;
    let rss: Vec<&IndexerDefinition> = all.iter().filter(|d| d.enable_rss).collect();
    if rss.is_empty() {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!(
                "No indexers available with RSS sync enabled, {app} will not grab new releases automatically"
            ),
            "#no-indexers-available-with-rss-sync-enabled-sonarr-will-not-grab-new-releases-automatically",
        ));
    }
    let statuses = indexer_statuses(ctx).await?;
    let blocked = |d: &IndexerDefinition| {
        statuses
            .iter()
            .any(|(id, s)| *id == d.id && s.is_disabled(ctx.now))
    };
    if rss.iter().all(|d| blocked(d)) {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            "All rss-capable indexers are temporarily unavailable due to recent indexer errors".into(),
            "#indexers-are-unavailable-due-to-failures",
        ));
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `IndexerSearchCheck`.
async fn indexer_search(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "IndexerSearchCheck";
    let all = indexer_definitions(ctx).await?;
    if !all.iter().any(|d| d.enable_automatic_search) {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            format!("No indexers available with Automatic Search enabled, {app} will not provide any automatic search results"),
            "#no-indexers-available-with-automatic-search-enabled-sonarr-will-not-provide-any-automatic-search-results",
        ));
    }
    if !all.iter().any(|d| d.enable_interactive_search) {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            format!("No indexers available with Interactive Search enabled, {app} will not provide any interactive search results"),
            "#no-indexers-available-with-interactive-search-enabled",
        ));
    }
    let statuses = indexer_statuses(ctx).await?;
    let active = all.iter().filter(|d| d.enable_automatic_search).any(|d| {
        !statuses
            .iter()
            .any(|(id, s)| *id == d.id && s.is_disabled(ctx.now))
    });
    if !active {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            "All search-capable indexers are temporarily unavailable due to recent indexer errors".into(),
            "#indexers-are-unavailable-due-to-failures",
        ));
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `IndexerStatusCheck` (failures of the last six hours) and
/// `IndexerLongTermStatusCheck` (older ones).
async fn indexer_back_off(
    ctx: &Context<'_>,
    source: &'static str,
    recent: bool,
) -> anyhow::Result<HealthCheck> {
    let all = indexer_definitions(ctx).await?;
    let enabled: Vec<&IndexerDefinition> = all.iter().filter(|d| enabled(d)).collect();
    let statuses = indexer_statuses(ctx).await?;
    let six_hours_ago = ctx.now - Duration::hours(6);
    let backed_off: Vec<&IndexerDefinition> = enabled
        .iter()
        .copied()
        .filter(|d| {
            statuses.iter().any(|(id, s)| {
                *id == d.id
                    && s.is_disabled(ctx.now)
                    && s.initial_failure.is_some_and(|f| {
                        if recent {
                            f > six_hours_ago
                        } else {
                            f < six_hours_ago
                        }
                    })
            })
        })
        .collect();
    if backed_off.is_empty() {
        return Ok(HealthCheck::ok(source));
    }
    let (all_text, some_text) = if recent {
        (
            "All indexers are unavailable due to failures",
            "Indexers unavailable due to failures: ",
        )
    } else {
        (
            "All indexers are unavailable due to failures for more than 6 hours",
            "Indexers unavailable due to failures for more than 6 hours: ",
        )
    };
    if backed_off.len() == enabled.len() {
        return Ok(HealthCheck::new(
            source,
            HealthType::Error,
            all_text.into(),
            "#indexers-are-unavailable-due-to-failures",
        ));
    }
    Ok(HealthCheck::new(
        source,
        HealthType::Warning,
        format!("{some_text}{}", names(backed_off.iter().map(|d| d.name.as_str()))),
        "#indexers-are-unavailable-due-to-failures",
    ))
}

async fn indexer_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    indexer_back_off(ctx, "IndexerStatusCheck", true).await
}

async fn indexer_long_term_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    indexer_back_off(ctx, "IndexerLongTermStatusCheck", false).await
}

/// Prowlarr's `ApplicationStatusCheck` (failures of the last six hours)
/// and `ApplicationLongTermStatusCheck` (older ones): the applications
/// with a sync level (`ApplicationFactory.Active`) in back-off.
async fn application_back_off(
    ctx: &Context<'_>,
    source: &'static str,
    recent: bool,
) -> anyhow::Result<HealthCheck> {
    let (apps, statuses) = ctx
        .db
        .call(|conn| {
            Ok((
                store::providers::list_providers(conn, ProviderKind::Application)?,
                store::provider_status::provider_statuses(conn, ProviderKind::Application)?,
            ))
        })
        .await?;
    let enabled: Vec<(i64, String)> = apps
        .iter()
        .filter(|p| crate::prowlarr::applications::SyncLevel::parse(&p.attributes["syncLevel"]).enabled())
        .map(|p| (p.id, p.name.clone()))
        .collect();
    let six_hours_ago = ctx.now - Duration::hours(6);
    let statuses: Vec<(i64, ProviderStatus)> = statuses
        .into_iter()
        .filter(|(_, s)| {
            s.initial_failure.is_some_and(|f| {
                if recent {
                    f > six_hours_ago
                } else {
                    f < six_hours_ago
                }
            })
        })
        .collect();
    let (all_text, some_text) = if recent {
        (
            "All applications are unavailable due to failures",
            "Applications unavailable due to failures: ",
        )
    } else {
        (
            "All applications are unavailable due to failures for more than 6 hours",
            "Applications unavailable due to failures for more than 6 hours: ",
        )
    };
    Ok(back_off_verdict(
        source,
        &enabled,
        &statuses,
        ctx.now,
        all_text,
        some_text,
        "#applications-are-unavailable-due-to-failures",
    ))
}

async fn application_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    application_back_off(ctx, "ApplicationStatusCheck", true).await
}

async fn application_long_term_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    application_back_off(ctx, "ApplicationLongTermStatusCheck", false).await
}

/// Prowlarr's `IndexerCheck`: no indexer enabled at all.
async fn indexer_enabled(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerCheck";
    if indexer_definitions(ctx).await?.iter().any(enabled) {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let message = "No indexers enabled, Prowlarr will not return search results".to_string();
    let fragment = wiki_fragment(&message);
    Ok(HealthCheck::new(SOURCE, HealthType::Error, message, &fragment))
}

/// Prowlarr's `IndexerProxyStatusCheck`: each proxy in use (one with a
/// tag, valid settings) is tested, as its test button does.
async fn indexer_proxy_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerProxyStatusCheck";
    let Some(service) = &ctx.prowlarr else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    let proxies: Vec<crate::model::Provider> = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::IndexerProxy))
        .await?
        .into_iter()
        .filter(|p| {
            !p.tags.is_empty() && !crate::validation::has_errors(&crate::prowlarr::proxies::validate(p))
        })
        .collect();
    let mut bad = Vec::new();
    for p in &proxies {
        if crate::validation::has_errors(&service.test_proxy(p).await) {
            bad.push(p.name.as_str());
        }
    }
    if bad.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    const FRAGMENT: &str = "#indexer-proxies-are-unavailable-due-to-failures";
    if bad.len() == proxies.len() {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            "All indexer proxies are unavailable due to failures".into(),
            FRAGMENT,
        ));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!(
            "Indexer proxies unavailable due to failures: {}",
            names(bad.into_iter())
        ),
        FRAGMENT,
    ))
}

/// The enabled Newznab and Torznab indexers (the settings that have a
/// `VipExpiration`) whose VIP expiry matches, by name. A date the
/// original's `DateTime.Parse` cannot read fails the check.
async fn vip_indexers(
    ctx: &Context<'_>,
    matches: impl Fn(chrono::NaiveDateTime) -> bool,
) -> anyhow::Result<Vec<String>> {
    let all = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::Indexer))
        .await?;
    let mut out = Vec::new();
    for p in &all {
        if !p.attributes["enable"].as_bool().unwrap_or(false)
            || !matches!(p.implementation.as_str(), "Newznab" | "Torznab")
        {
            continue;
        }
        let Some(text) = p.settings["vipExpiration"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
        else {
            continue;
        };
        let date = crate::prowlarr::validators::parse_date(text)
            .ok_or_else(|| anyhow::anyhow!("{}: VIP expiration {text:?} is not a date", p.name))?;
        if matches(date.and_time(chrono::NaiveTime::MIN)) {
            out.push(p.name.clone());
        }
    }
    Ok(out)
}

/// Prowlarr's `IndexerVIPCheck`: VIP benefits ending within a week.
async fn indexer_vip(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerVIPCheck";
    let now = ctx.now.naive_utc();
    let expiring = vip_indexers(ctx, |d| d >= now && d <= now + Duration::days(7)).await?;
    if expiring.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!("Indexer VIP benefits expiring soon: {}", expiring.join(", ")),
        "#indexer-vip-expiring",
    ))
}

/// Prowlarr's `IndexerVIPExpiredCheck`: VIP benefits ended.
async fn indexer_vip_expired(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerVIPExpiredCheck";
    let now = ctx.now.naive_utc();
    let expired = vip_indexers(ctx, |d| d < now).await?;
    if expired.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Error,
        format!("Indexer VIP benefits have expired: {}", expired.join(", ")),
        "#indexer-vip-expired",
    ))
}

/// Prowlarr's `SystemTimeCheck`: the system clock (not the application's)
/// a day or more away from the Servarr services'. A service that cannot
/// be asked or read passes, with a warning in the log.
async fn system_time(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "SystemTimeCheck";
    let Some(url) = &ctx.services_time else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ServiceTime {
        date_time_utc: DateTime<Utc>,
    }
    let answer: Result<ServiceTime, String> = async {
        let response = ctx
            .http
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| crate::http::BodyError::Transport(e).to_string())?;
        let body = crate::http::read_text(response, crate::http::MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_str(&body).map_err(|e| e.to_string())
    }
    .await;
    let expected = match answer {
        Ok(t) => t.date_time_utc,
        Err(e) => {
            tracing::warn!("Unable to verify system time: {e}");
            return Ok(HealthCheck::ok(SOURCE));
        }
    };
    let system = Utc::now();
    if (expected - system).abs() < Duration::days(1) {
        return Ok(HealthCheck::ok(SOURCE));
    }
    tracing::error!(
        "System time mismatch. SystemTime: {system} Expected Time: {expected}. Update system time"
    );
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Error,
        "System time is off by more than 1 day. Scheduled tasks may not run correctly until the time is corrected"
            .into(),
        "#system-time-off",
    ))
}

/// The Cardigann indexers of Prowlarr: name and definition file.
async fn cardigann_indexers(ctx: &Context<'_>) -> anyhow::Result<Vec<(String, String)>> {
    let all = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::Indexer))
        .await?;
    let mut out: Vec<(i64, String, String)> = all
        .into_iter()
        .filter(|p| p.implementation == "Cardigann")
        .map(|p| {
            let file = p.settings["definitionFile"].as_str().unwrap_or("").to_string();
            (p.id, p.name, file)
        })
        .collect();
    out.sort_by_key(|(id, _, _)| *id);
    Ok(out.into_iter().map(|(_, n, f)| (n, f)).collect())
}

/// `IndexerNoDefinitionCheck`: Cardigann indexers whose definition is
/// in none of the definitions read.
async fn indexer_no_definition(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerNoDefinitionCheck";
    let defs = match &ctx.definitions_dir {
        Some(dir) => crate::prowlarr::definitions::Definitions::from_dir(dir.clone()),
        None => crate::prowlarr::definitions::Definitions::embedded(),
    };
    let files = tokio::task::spawn_blocking(move || defs.files()).await?;
    let missing: Vec<String> = cardigann_indexers(ctx)
        .await?
        .into_iter()
        .filter(|(_, f)| !files.contains(f))
        .map(|(n, _)| n)
        .collect();
    if missing.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Error,
        format!(
            "Indexers have no definition and will not work: {}. Please remove and (or) re-add to Prowlarr.",
            missing.join(", ")
        ),
        "#indexers-have-no-definition",
    ))
}

/// The native indexers the original marks `[Obsolete]` at the pin
/// (`IndexerBase.IsObsolete`): an imported one is reported. The original
/// still runs those it keeps the class of; Unarr runs those it has a
/// native for (HD-Torrents, Secret Cinema), the others never.
pub const OBSOLETE_INDEXERS: &[&str] = &[
    "Animedia",
    "BinSearch",
    "CGPeers",
    "FunFile",
    "HDSpace",
    "HDTorrents",
    "PornoLab",
    "Rarbg",
    "SceneTime",
    "SecretCinema",
    "Shizaproject",
    "Xthor",
    "ZonaQ",
];

/// `OutdatedDefinitionCheck`: indexers whose implementation is obsolete,
/// and Cardigann indexers whose definition moved to C# (the update
/// service's blocklist).
async fn outdated_definition(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "OutdatedDefinitionCheck";
    let mut all = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::Indexer))
        .await?;
    all.sort_by_key(|p| p.id);
    let old: Vec<String> = all
        .into_iter()
        .filter(|p| {
            OBSOLETE_INDEXERS.contains(&p.implementation.as_str())
                || (p.implementation == "Cardigann"
                    && crate::prowlarr::source::BLOCKLIST
                        .contains(&p.settings["definitionFile"].as_str().unwrap_or("")))
        })
        .map(|p| p.name)
        .collect();
    if old.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!(
            "Indexers are obsolete or have been updated: {}. Please remove and (or) re-add to Prowlarr",
            old.join(", ")
        ),
        "#indexers-are-obsolete",
    ))
}

/// `IndexerDownloadClientCheck`: indexers naming a client that is gone or
/// disabled.
async fn indexer_download_client(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "IndexerDownloadClientCheck";
    let clients: Vec<i64> = ctx.clients.enabled().await?.iter().map(|c| c.id).collect();
    let invalid: Vec<String> = indexer_definitions(ctx)
        .await?
        .into_iter()
        .filter(|d| enabled(d) && d.download_client_id > 0 && !clients.contains(&d.download_client_id))
        .map(|d| d.name)
        .collect();
    if invalid.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!("Indexers with invalid download clients: {}.", invalid.join(", ")),
        "#invalid-indexer-download-client-setting",
    ))
}

/// `DownloadClientCheck`: at least one client, and every enabled one
/// answers.
async fn download_client_reach(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "DownloadClientCheck";
    let clients = ctx.clients.enabled().await?;
    if clients.is_empty() {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            "No download client is available".into(),
            "#no-download-client-is-available",
        ));
    }
    let context = ctx.clients.context(ctx.now).await?;
    for definition in &clients {
        let client = Client::new(definition, &context);
        if let Err(e) = client.items().await {
            tracing::debug!(client = definition.name, error = %e.exception(), exception_type = e.exception_type(), "unable to communicate with the download client");
            return Ok(HealthCheck::new(
                SOURCE,
                HealthType::Error,
                format!("Unable to communicate with {}. {}", definition.name, e.message()),
                "#unable-to-communicate-with-download-client",
            ));
        }
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `DownloadClientStatusCheck`: enabled clients in back-off.
async fn download_client_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "DownloadClientStatusCheck";
    let clients = ctx.clients.enabled().await?;
    let blocked = ctx.clients.blocked(ctx.now).await;
    let backed_off: Vec<&DownloadClientDefinition> =
        clients.iter().filter(|c| blocked.contains(&c.id)).collect();
    if backed_off.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    if backed_off.len() == clients.len() {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            "All download clients are unavailable due to failures".into(),
            "#download-clients-are-unavailable-due-to-failures",
        ));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!(
            "Download clients unavailable due to failures: {}",
            names(backed_off.iter().map(|c| c.name.as_str()))
        ),
        "#download-clients-are-unavailable-due-to-failures",
    ))
}

/// The enabled clients that are not in back-off, with their status, for
/// the checks that read where downloads land. A client that cannot be
/// asked is left to `DownloadClientCheck`.
async fn client_statuses(
    ctx: &Context<'_>,
) -> anyhow::Result<
    Vec<(
        DownloadClientDefinition,
        crate::downloadclients::DownloadClientInfo,
    )>,
> {
    let clients = ctx.clients.download_handling_enabled(true, ctx.now).await?;
    let context = ctx.clients.context(ctx.now).await?;
    let mut out = Vec::new();
    for definition in clients {
        let client = Client::new(&definition, &context);
        match client.status().await {
            Ok(status) => out.push((definition, status)),
            Err(
                e @ (ClientError::Unavailable(_)
                | ClientError::Authentication(_)
                | ClientError::Other(_)
                | ClientError::Http { .. }
                | ClientError::Rejected(_)
                | ClientError::NotSupported(_)
                // The originals' checks catch `DownloadClientException`
                // only, and log this one as "Unknown error occurred in …
                // HealthCheck" (an error set aside in issue #9).
                | ClientError::HttpRequest(_)),
            ) => {
                tracing::debug!(client = definition.name, error = %e.exception(), exception_type = e.exception_type(), "unable to communicate with the download client");
            }
        }
    }
    Ok(out)
}

/// `DownloadClientSortingCheck`.
async fn download_client_sorting(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "DownloadClientSortingCheck";
    for (definition, status) in client_statuses(ctx).await? {
        if let Some(mode) = status.sorting_mode.filter(|m| !m.trim().is_empty()) {
            return Ok(HealthCheck::new(
                SOURCE,
                HealthType::Warning,
                format!(
                    "Download client {} has {mode} sorting enabled for {app}'s category. You should disable sorting in your download client to avoid import issues.",
                    definition.name
                ),
                "#download-folder-and-library-folder-not-different-folders",
            ));
        }
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `RemotePathMappingCheck`: the folders the clients download to, as this
/// process sees them.
async fn remote_path_mapping(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "RemotePathMappingCheck";
    let handling = ctx
        .db
        .call(|conn| store::config::config(conn, "EnableCompletedDownloadHandling"))
        .await?
        .map(|v| v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    if !handling {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let os_name = std::env::consts::OS;
    for (definition, status) in client_statuses(ctx).await? {
        let name = &definition.name;
        for folder in &status.output_root_folders {
            if !remote_path::is_rooted(folder) {
                let (message, fragment) = if !status.is_localhost {
                    (format!("Remote download client {name} places downloads in {folder} but this is not a valid {os_name} path. Review your remote path mappings and download client settings."), "#bad-remote-path-mapping")
                } else if ctx.is_docker {
                    (format!("You are using docker; download client {name} places downloads in {folder} but this is not a valid {os_name} path. Review your remote path mappings and download client settings."), "#docker-bad-remote-path-mapping")
                } else {
                    (format!("Local download client {name} places downloads in {folder} but this is not a valid {os_name} path. Review your download client settings."), "#bad-download-client-settings")
                };
                return Ok(HealthCheck::new(SOURCE, HealthType::Error, message, fragment));
            }
            if !std::path::Path::new(folder).is_dir() {
                let (message, fragment) = if ctx.is_docker {
                    (format!("You are using docker; download client {name} places downloads in {folder} but this directory does not appear to exist inside the container. Review your remote path mappings and container volume settings."), "#docker-bad-remote-path-mapping")
                } else if !status.is_localhost {
                    (format!("Remote download client {name} places downloads in {folder} but this directory does not appear to exist. Likely missing or incorrect remote path mapping."), "#bad-remote-path-mapping")
                } else {
                    (format!("Download client {name} places downloads in {folder} but {app} cannot see this directory. You may need to adjust the folder's permissions."), "#permissions-error")
                };
                return Ok(HealthCheck::new(SOURCE, HealthType::Error, message, fragment));
            }
        }
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `DownloadClientRootFolderCheck`: a client downloading into a root folder.
async fn download_client_root_folder(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "DownloadClientRootFolderCheck";
    let root_folders = ctx
        .db
        .call(|conn| store::catalog::list_root_folders(conn))
        .await?;
    for (definition, status) in client_statuses(ctx).await? {
        for folder in &status.output_root_folders {
            if let Some(root) = root_folders.iter().find(|r| paths_equal(&r.path, folder)) {
                return Ok(HealthCheck::new(
                    SOURCE,
                    HealthType::Warning,
                    format!(
                        "Download client {} places downloads in the root folder {}. You should not download to a root folder.",
                        definition.name, root.path
                    ),
                    "#downloads-in-root-folder",
                ));
            }
        }
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `PathEquals`: the same folder, trailing separators aside.
fn paths_equal(a: &str, b: &str) -> bool {
    let trim = |p: &str| p.trim_end_matches(['/', '\\']).to_string();
    trim(a) == trim(b)
}

/// `RootFolderService.GetBestRootFolderPath`: the longest root folder
/// holding the path, else the path's parent.
pub(crate) fn best_root_folder(path: &str, root_folders: &[String]) -> String {
    root_folders
        .iter()
        .filter(|r| remote_path::contains(r, path))
        .max_by_key(|r| r.len())
        .cloned()
        .or_else(|| remote_path::parent(path))
        .unwrap_or_else(|| path.to_string())
}

/// `RootFolderCheck`: every series' root folder must exist.
async fn root_folder(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "RootFolderCheck";
    let personality = ctx.personality;
    let (paths, root_folders) = ctx
        .db
        .call(move |conn| {
            let paths = library_paths(conn, personality)?;
            let roots: Vec<String> = store::catalog::list_root_folders(conn)?
                .into_iter()
                .map(|r| r.path)
                .collect();
            Ok((paths, roots))
        })
        .await?;
    let mut missing: Vec<String> = Vec::new();
    for path in paths {
        let root = best_root_folder(&path, &root_folders);
        if (!remote_path::is_rooted(&root) || !std::path::Path::new(&root).is_dir())
            && !missing.contains(&root)
        {
            missing.push(root);
        }
    }
    match missing.len() {
        0 => Ok(HealthCheck::ok(SOURCE)),
        1 => Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("Missing root folder: {}", missing[0]),
            "#missing-root-folder",
        )),
        _ => Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("Multiple root folders are missing: {}", missing.join(" | ")),
            "#missing-root-folder",
        )),
    }
}

/// Radarr's `RemovedMovieCheck`: the movies TMDB no longer has, which a
/// refresh marked as deleted.
async fn removed_movie(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "RemovedMovieCheck";
    let deleted: Vec<String> = ctx
        .db
        .call(|conn| {
            Ok(crate::movies::store::list_movies(conn)?
                .into_iter()
                .filter(|m| m.metadata.status == crate::movies::model::MovieStatus::Deleted)
                .map(|m| format!("{} (tmdbid {})", m.metadata.title, m.metadata.tmdb_id))
                .collect())
        })
        .await?;
    if deleted.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let message = if deleted.len() == 1 {
        format!("Movie {} was removed from TMDb", deleted[0])
    } else {
        format!("Movies {} were removed from TMDb", deleted.join(", "))
    };
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Error,
        message,
        "#movie-was-removed-from-tmdb",
    ))
}

/// `HealthCheck.MakeWikiFragment`: the fragment of a check that names
/// none, from its message.
fn wiki_fragment(message: &str) -> String {
    let kept: String = message
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || *c == ' ')
        .collect();
    format!("#{}", kept.replace(' ', "-"))
}

/// Radarr's `NamingConfigCheck`: a movie folder format holding tokens of
/// a file's properties. The settings page refuses them; a database
/// imported from an older Radarr can still hold them.
async fn naming_config(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    ctx.db.call(|conn| naming_config_verdict(conn)).await
}

fn naming_config_verdict(conn: &rusqlite::Connection) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "NamingConfigCheck";
    let format = crate::movies::store::naming(conn)?.movie_folder_format;
    let tokens = crate::movies::naming::deprecated_folder_tokens(&format);
    if tokens.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let message = format!(
        "Movie Folder Format must not contain deprecated file related tokens: {}",
        tokens.join(", ")
    );
    let fragment = wiki_fragment(&message);
    Ok(HealthCheck::new(SOURCE, HealthType::Error, message, &fragment))
}

/// Radarr's `MovieCollectionRootFolderCheck`: the folder each collection
/// adds its movies under must be a root folder that exists.
async fn movie_collection_root_folder(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "MovieCollectionRootFolderCheck";
    let (collections, root_folders) = ctx
        .db
        .call(|conn| {
            let collections: Vec<(String, String)> = crate::movies::store::list_collections(conn)?
                .into_iter()
                .map(|c| (c.root_folder_path.unwrap_or_default(), c.title))
                .collect();
            let roots: Vec<String> = store::catalog::list_root_folders(conn)?
                .into_iter()
                .map(|r| r.path)
                .collect();
            Ok((collections, roots))
        })
        .await?;
    Ok(collection_root_folders_verdict(
        SOURCE,
        &collections,
        &root_folders,
        |path| std::path::Path::new(path).is_dir(),
    ))
}

/// The verdict of `MovieCollectionRootFolderCheck` over `(root folder,
/// title)` pairs: the missing folders in the order met, each with the
/// collections under it.
fn collection_root_folders_verdict(
    source: &'static str,
    collections: &[(String, String)],
    root_folders: &[String],
    exists: impl Fn(&str) -> bool,
) -> HealthCheck {
    let mut missing: Vec<(String, Vec<String>)> = Vec::new();
    for (path, title) in collections {
        if let Some((_, titles)) = missing.iter_mut().find(|(p, _)| p == path) {
            titles.push(title.clone());
            continue;
        }
        let known = root_folders
            .iter()
            .any(|r| crate::mediafiles::path_equals(r.trim_end_matches('/'), path.trim_end_matches('/')));
        if path.trim().is_empty() || !remote_path::is_rooted(path) || !known || !exists(path) {
            missing.push((path.clone(), vec![title.clone()]));
        }
    }
    let format = |(path, titles): &(String, Vec<String>)| format!("{path} ({})", titles.join(", "));
    match missing.as_slice() {
        [] => HealthCheck::ok(source),
        [one] => HealthCheck::new(
            source,
            HealthType::Error,
            format!("Missing root folder for movie collection: {}", format(one)),
            "#movie-collection-missing-root-folder",
        ),
        many => HealthCheck::new(
            source,
            HealthType::Error,
            format!(
                "Multiple root folders are missing for movie collections: {}",
                many.iter().map(format).collect::<Vec<_>>().join(" | ")
            ),
            "#movie-collection-missing-root-folder",
        ),
    }
}

/// `ImportListRootFolderCheck`: every import list's root folder must be a
/// known, existing root folder.
async fn import_list_root_folder(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "ImportListRootFolderCheck";
    let (lists, root_folders) = ctx
        .db
        .call(|conn| {
            let lists: Vec<(String, String)> =
                store::providers::list_providers(conn, ProviderKind::ImportList)?
                    .into_iter()
                    .map(|p| {
                        let root = p.attributes["rootFolderPath"].as_str().unwrap_or("").to_string();
                        (p.name, root)
                    })
                    .collect();
            let roots: Vec<String> = store::catalog::list_root_folders(conn)?
                .into_iter()
                .map(|r| r.path)
                .collect();
            Ok((lists, roots))
        })
        .await?;
    // Missing root folders in order of first appearance, with their lists.
    let mut missing: Vec<(String, Vec<String>)> = Vec::new();
    for (name, root) in lists {
        if let Some((_, names)) = missing.iter_mut().find(|(r, _)| *r == root) {
            names.push(name);
            continue;
        }
        let bad = root.trim().is_empty()
            || !remote_path::is_rooted(&root)
            || !root_folders.iter().any(|r| paths_equal(r, &root))
            || !std::path::Path::new(&root).is_dir();
        if bad {
            missing.push((root, vec![name]));
        }
    }
    let format = |(root, names): &(String, Vec<String>)| format!("{root} ({})", names.join(", "));
    match missing.len() {
        0 => Ok(HealthCheck::ok(SOURCE)),
        1 => Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("Missing root folder for import list(s): {}", format(&missing[0])),
            "#import-list-missing-root-folder",
        )),
        _ => Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!(
                "Multiple root folders are missing for import lists: {}",
                missing.iter().map(format).collect::<Vec<_>>().join(" | ")
            ),
            "#import-list-missing-root-folder",
        )),
    }
}

/// Unarr's own check, which the originals do not have. Import Using
/// Script is a setting Unarr keeps and does not apply, by decision
/// (`docs/DESIGN.md`, section 21.3): while it is on, the
/// files are moved, copied or hardlinked as the other media management
/// settings say, and this says so, where nothing did.
async fn script_import(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    ctx.db.call(|conn| script_import_verdict(conn)).await
}

fn script_import_verdict(conn: &rusqlite::Connection) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "ScriptImportCheck";
    let on = store::config::config(conn, "UseScriptImport")?
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if !on {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck {
        source: SOURCE,
        kind: HealthType::Warning,
        message: "Import Using Script is on, and Unarr does not run import scripts: \
                  files are moved, copied or hardlinked as the other media management settings say"
            .to_string(),
        wiki_url: String::new(),
    })
}

/// Unarr's own check: a *Custom Script* connection that is used, and whose
/// script needs a program that is not there, as in the default image,
/// which has no shell.
async fn custom_script(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let providers = ctx
        .db
        .call(|conn| store::providers::list_providers(conn, ProviderKind::Notification))
        .await?;
    // The scripts may be on a disk that does not answer.
    let personality = ctx.personality;
    Ok(tokio::task::spawn_blocking(move || custom_script_verdict(personality, &providers)).await?)
}

/// `NotificationFactory.Active()`: the connections with valid settings and
/// an event on, by the application's own events. Prowlarr's are all among
/// Sonarr's, under the same names.
fn notification_active(personality: crate::Personality, p: &crate::model::Provider) -> bool {
    use crate::movies::notifications::MovieNotificationDefinition;
    use crate::music::notifications::MusicNotificationDefinition;
    use crate::notifications::{is_active, validate_settings, NotificationDefinition};
    use crate::Personality::*;
    let enabled = match personality {
        Radarr => MovieNotificationDefinition::from_provider(p).enabled(),
        Lidarr => MusicNotificationDefinition::from_provider(p).enabled(),
        Sonarr | Prowlarr => NotificationDefinition::from_provider(p).enabled(),
    };
    enabled
        && is_active(
            &p.name,
            &validate_settings(personality, &p.implementation, &p.settings),
        )
}

fn custom_script_verdict(
    personality: crate::Personality,
    providers: &[crate::model::Provider],
) -> HealthCheck {
    use crate::notifications::{custom_script, script};
    const SOURCE: &str = "CustomScriptCheck";
    let missing: Vec<String> = providers
        .iter()
        .filter(|p| p.implementation == "CustomScript")
        .filter(|p| notification_active(personality, p))
        .filter_map(|p| {
            let path = custom_script::Settings::from_value(&p.settings).path;
            script::missing_interpreter(&path).map(|program| format!("{} ({program})", p.name))
        })
        .collect();
    if missing.is_empty() {
        return HealthCheck::ok(SOURCE);
    }
    HealthCheck {
        source: SOURCE,
        kind: HealthType::Warning,
        message: format!(
            "Custom scripts that cannot start, because the program that runs them is not there: {}. {}",
            missing.join(", "),
            script::FULL_IMAGE
        ),
        wiki_url: String::new(),
    }
}

/// `ImportMechanismCheck`: completed download handling must be on. In
/// Sonarr a client that cannot be asked leaves the verdict for later.
async fn import_mechanism(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "ImportMechanismCheck";
    // Radarr 7.0.3's and Lidarr 3.1.6's ask no client and have no
    // migration helper: the setting alone, on when never saved.
    if matches!(
        ctx.personality,
        crate::Personality::Radarr | crate::Personality::Lidarr
    ) {
        return ctx
            .db
            .call(|conn| setting_only_import_mechanism_verdict(conn))
            .await;
    }
    let clients = ctx.clients.enabled().await?;
    let context = ctx.clients.context(ctx.now).await?;
    let mut statuses = Vec::new();
    for definition in &clients {
        match Client::new(definition, &context).status().await {
            Ok(status) => statuses.push((definition, status)),
            // One or more download clients failed: assume the health is
            // okay and verify later.
            Err(_) => return Ok(HealthCheck::ok(SOURCE)),
        }
    }
    let defined = ctx
        .db
        .call(|conn| store::config::config(conn, "EnableCompletedDownloadHandling"))
        .await?;
    let Some(value) = defined else {
        // Migration helper logic.
        let all_local = statuses.iter().all(|(_, s)| s.is_localhost);
        let message = if !all_local {
            "Enable Completed Download Handling if possible (Multi-Computer unsupported)".to_string()
        } else if !clients.is_empty() && clients.iter().all(|d| d.kind == ClientKind::Sabnzbd) {
            "Enable Completed Download Handling if possible (Sabnzbd)".to_string()
        } else if !clients.is_empty() && clients.iter().all(|d| d.kind == ClientKind::Nzbget) {
            "Enable Completed Download Handling if possible (Nzbget)".to_string()
        } else {
            "Enable Completed Download Handling if possible".to_string()
        };
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            message,
            "#completedfailed-download-handling",
        ));
    };
    if !value.trim().eq_ignore_ascii_case("true") {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Warning,
            "Enable Completed Download Handling".into(),
            "#completed-download-handling-is-disabled",
        ));
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// Radarr's and Lidarr's `ImportMechanismCheck`.
fn setting_only_import_mechanism_verdict(conn: &rusqlite::Connection) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "ImportMechanismCheck";
    let on = store::config::config(conn, "EnableCompletedDownloadHandling")?
        .is_none_or(|v| v.trim().eq_ignore_ascii_case("true"));
    if on {
        return Ok(HealthCheck::ok(SOURCE));
    }
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        "Enable Completed Download Handling".into(),
        "#completed-download-handling-is-disabled",
    ))
}

/// `DownloadClientRemovesCompletedDownloadsCheck`.
async fn download_client_removes_completed_downloads(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "DownloadClientRemovesCompletedDownloadsCheck";
    for (definition, status) in client_statuses(ctx).await? {
        if status.removes_completed_downloads {
            return Ok(HealthCheck::new(
                SOURCE,
                HealthType::Warning,
                format!(
                    "Download client {} is set to remove completed downloads. This can result in downloads being removed from your client before {app} can import them.",
                    definition.name
                ),
                "#download-client-removes-completed-downloads",
            ));
        }
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `DiskProvider.FolderWritable`: a file written and removed.
fn folder_writable(path: &str) -> bool {
    let test = std::path::Path::new(path).join("unarr_write_test.txt");
    match std::fs::write(&test, "") {
        Ok(()) => {
            let _ = std::fs::remove_file(&test);
            true
        }
        Err(_) => false,
    }
}

/// `RecyclingBinCheck`: a configured recycle bin must be writable.
async fn recycling_bin(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "RecyclingBinCheck";
    let recycle_bin = ctx
        .db
        .call(|conn| store::config::config(conn, "RecycleBin"))
        .await?
        .unwrap_or_default();
    if recycle_bin.trim().is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    if !folder_writable(&recycle_bin) {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("Unable to write to configured recycling bin folder: {recycle_bin}. Ensure this path exists and is writable by the user running {app}"),
            "#cannot-write-recycle-bin",
        ));
    }
    Ok(HealthCheck::ok(SOURCE))
}

/// `ProxyCheck`: with a proxy configured, its host resolves and a
/// request through it is answered. Only a 400 counts against it; any
/// other answer came through. The request goes out through the
/// application's own client, so the proxy tested is the one of its own
/// settings, not another personality's.
async fn proxy(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "ProxyCheck";
    let (enabled, host) = ctx
        .db
        .call(|conn| {
            Ok((
                store::config::config(conn, "ProxyEnabled")?.is_some_and(|v| v.eq_ignore_ascii_case("true")),
                store::config::config(conn, "ProxyHostname")?.unwrap_or_default(),
            ))
        })
        .await?;
    if !enabled {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let name = host.clone();
    let resolves = tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        name.parse::<std::net::IpAddr>().is_ok()
            || (name.as_str(), 0)
                .to_socket_addrs()
                .is_ok_and(|mut a| a.next().is_some())
    })
    .await?;
    if !resolves {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("Failed to resolve the IP Address for the Configured Proxy Host {host}"),
            "#proxy-failed-resolve-ip",
        ));
    }
    match ctx.http.get(&ctx.services_ping).send().await {
        Ok(response) if response.status() == reqwest::StatusCode::BAD_REQUEST => {
            tracing::error!("Proxy Health Check failed: BadRequest");
            // `ProxyBadRequestHealthCheckMessage` and Radarr's
            // `ProxyCheckBadRequestMessage`, which spell it differently.
            let message = match ctx.personality {
                crate::Personality::Radarr => "Failed to test proxy. StatusCode: BadRequest",
                crate::Personality::Prowlarr => "Failed to test proxy. Status code: BadRequest",
                _ => "Failed to test proxy. Status Code: BadRequest",
            };
            Ok(HealthCheck::new(
                SOURCE,
                HealthType::Error,
                message.to_string(),
                "#proxy-failed-test",
            ))
        }
        Ok(_) => Ok(HealthCheck::ok(SOURCE)),
        Err(e) => {
            tracing::error!(
                "Proxy Health Check failed: {}",
                crate::http::BodyError::Transport(e)
            );
            Ok(HealthCheck::new(
                SOURCE,
                HealthType::Error,
                format!("Failed to test proxy: {}", ctx.services_ping),
                "#proxy-failed-test",
            ))
        }
    }
}

/// A mounted file system as `/proc/mounts` lists it.
struct Mount {
    device: String,
    root: String,
    read_only: bool,
}

/// `ProcMountProvider.GetMounts`, from the given table text.
fn parse_mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let device = parts.next()?.to_string();
            let root = parts.next()?.replace("\\040", " ");
            let _fs_type = parts.next()?;
            let options = parts.next().unwrap_or("");
            let read_only = options.split(',').any(|o| o == "ro");
            Some(Mount {
                device,
                root,
                read_only,
            })
        })
        .collect()
}

/// `DiskProvider.GetMount`: the mount with the longest root above the path.
fn mount_of<'m>(mounts: &'m [Mount], path: &str) -> Option<&'m Mount> {
    mounts
        .iter()
        .filter(|m| m.root == "/" || path == m.root || path.starts_with(&format!("{}/", m.root)))
        .max_by_key(|m| m.root.len())
}

/// `MountCheck`: a series on a read-only mount.
async fn mount(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "MountCheck";
    let Ok(table) = std::fs::read_to_string("/proc/mounts") else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    let mounts = parse_mounts(&table);
    let personality = ctx.personality;
    let paths: Vec<String> = ctx.db.call(move |conn| library_paths(conn, personality)).await?;
    let mut seen_roots: Vec<&str> = Vec::new();
    let mut found: Vec<String> = Vec::new();
    for path in &paths {
        let Some(m) = mount_of(&mounts, path).filter(|m| m.read_only) else {
            continue;
        };
        if seen_roots.contains(&m.root.as_str()) {
            continue;
        }
        seen_roots.push(&m.root);
        found.push(format!("{} ({path})", m.device));
    }
    if found.is_empty() {
        return Ok(HealthCheck::ok(SOURCE));
    }
    let (what, fragment) = match ctx.personality {
        crate::Personality::Radarr => ("a movie", "#movies-mount-ro"),
        crate::Personality::Lidarr => ("an artist", "#artist-mount-is-read-only"),
        _ => ("a series", "#series-mount-ro"),
    };
    Ok(HealthCheck::new(
        SOURCE,
        HealthType::Error,
        format!(
            "Mount containing {what} path is mounted read-only: {}",
            found.join(", ")
        ),
        fragment,
    ))
}

/// `RemotePathMappingCheck.Check(EpisodeImportFailedEvent)`: what a failed
/// import says about the paths.
async fn remote_path_mapping_after_failure(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let app = ctx.clients.app().name;
    const SOURCE: &str = "RemotePathMappingCheck";
    let handling = ctx
        .db
        .call(|conn| store::config::config(conn, "EnableCompletedDownloadHandling"))
        .await?
        .map(|v| v.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    let Some(failure) = ctx.import_failure.filter(|_| handling) else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    if let Some(path) = failure.path.as_deref().filter(|p| !p.is_empty()) {
        // The file is there but the import failed: likely permissions;
        // gone: removed part way through processing.
        if std::path::Path::new(path).is_file() {
            return Ok(HealthCheck::new(
                SOURCE,
                HealthType::Error,
                format!("{app} can see but not access downloaded episode {path}. Likely permissions error."),
                "#permissions-error",
            ));
        }
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("File {path} was removed part way through processing."),
            "#remote-path-file-removed",
        ));
    }
    // The failure came before any file was found: ask the client where
    // the download is.
    let Some(name) = failure.download_client.as_deref() else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    let Some((definition, status)) = client_statuses(ctx)
        .await?
        .into_iter()
        .find(|(d, _)| d.name == name)
    else {
        return Ok(HealthCheck::ok(SOURCE));
    };
    let os_name = std::env::consts::OS;
    let Some(dlpath) = failure.output_path.as_deref().filter(|p| !p.trim().is_empty()) else {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("{app} failed to import (an) episode(s). Check your logs for details."),
            "#remote-path-import-failed",
        ));
    };
    let name = &definition.name;
    if !remote_path::is_rooted(dlpath) {
        let (message, fragment) = if !status.is_localhost {
            (format!("Remote download client {name} reported files in {dlpath} but this is not a valid {os_name} path. Review your remote path mappings and download client settings."), "#bad-remote-path-mapping")
        } else if ctx.is_docker {
            (format!("You are using docker; download client {name} reported files in {dlpath} but this is not a valid {os_name} path. Review your remote path mappings and download client settings."), "#docker-bad-remote-path-mapping")
        } else {
            (format!("Local download client {name} reported files in {dlpath} but this is not a valid {os_name} path. Review your download client settings."), "#bad-download-client-settings")
        };
        return Ok(HealthCheck::new(SOURCE, HealthType::Error, message, fragment));
    }
    if std::path::Path::new(dlpath).is_dir() {
        return Ok(HealthCheck::new(
            SOURCE,
            HealthType::Error,
            format!("{app} can see but not access download directory {dlpath}. Likely permissions error."),
            "#permissions-error",
        ));
    }
    let (message, fragment) = if ctx.is_docker {
        (
            format!("{app} can see but not access download directory {dlpath}. Likely permissions error."),
            "#docker-bad-remote-path-mapping",
        )
    } else if !status.is_localhost {
        (format!("Remote download client {name} reported files in {dlpath} but this directory does not appear to exist. Likely missing remote path mapping."), "#bad-remote-path-mapping")
    } else {
        (format!("Download client {name} reported files in {dlpath} but {app} cannot see this directory. You may need to adjust the folder's permissions."), "#permissions-error")
    };
    Ok(HealthCheck::new(SOURCE, HealthType::Error, message, fragment))
}

/// `ImportListStatusCheck`: the enabled lists whose fetches failed and
/// are in back-off, whichever list they are. Sonarr's `Enable` is
/// `EnableAutomaticAdd`, Radarr's its own `Enabled`.
async fn import_list_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let (personality, now) = (ctx.personality, ctx.now);
    ctx.db
        .call(move |conn| import_list_status_verdict(conn, personality, now))
        .await
}

fn import_list_status_verdict(
    conn: &rusqlite::Connection,
    personality: crate::Personality,
    now: DateTime<Utc>,
) -> anyhow::Result<HealthCheck> {
    let enabled: Vec<(i64, String)> = store::providers::list_providers(conn, ProviderKind::ImportList)?
        .iter()
        .filter_map(|p| {
            let enabled = match personality {
                crate::Personality::Radarr => {
                    crate::movies::importlists::Definition::from_provider(p).enabled
                }
                _ => crate::importlists::Definition::from_provider(p).enable_automatic_add,
            };
            enabled.then(|| (p.id, p.name.clone()))
        })
        .collect();
    let statuses = store::provider_status::provider_statuses(conn, ProviderKind::ImportList)?;
    Ok(back_off_verdict(
        "ImportListStatusCheck",
        &enabled,
        &statuses,
        now,
        "All lists are unavailable due to failures",
        "Lists unavailable due to failures: ",
        "#import-lists-are-unavailable-due-to-failures",
    ))
}

/// `NotificationStatusCheck`: the active connections (any event on, valid
/// settings) whose sends failed and are in back-off.
async fn notification_status(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    let (personality, now) = (ctx.personality, ctx.now);
    ctx.db
        .call(move |conn| notification_status_verdict(conn, personality, now))
        .await
}

fn notification_status_verdict(
    conn: &rusqlite::Connection,
    personality: crate::Personality,
    now: DateTime<Utc>,
) -> anyhow::Result<HealthCheck> {
    let enabled: Vec<(i64, String)> = store::providers::list_providers(conn, ProviderKind::Notification)?
        .iter()
        .filter(|p| notification_active(personality, p))
        .map(|p| (p.id, p.name.clone()))
        .collect();
    let statuses = store::provider_status::provider_statuses(conn, ProviderKind::Notification)?;
    Ok(back_off_verdict(
        "NotificationStatusCheck",
        &enabled,
        &statuses,
        now,
        "All notifications are unavailable due to failures",
        "Notifications unavailable due to failures: ",
        "#notifications-are-unavailable-due-to-failures",
    ))
}

/// The originals' status checks of a provider kind: nothing while no
/// enabled provider is in back-off, an error when all are, a warning
/// naming them, in id order, otherwise.
fn back_off_verdict(
    source: &'static str,
    enabled: &[(i64, String)],
    statuses: &[(i64, ProviderStatus)],
    now: DateTime<Utc>,
    all_text: &str,
    some_text: &str,
    fragment: &str,
) -> HealthCheck {
    let backed_off: Vec<&str> = enabled
        .iter()
        .filter(|(id, _)| statuses.iter().any(|(sid, s)| sid == id && s.is_disabled(now)))
        .map(|(_, name)| name.as_str())
        .collect();
    if backed_off.is_empty() {
        return HealthCheck::ok(source);
    }
    if backed_off.len() == enabled.len() {
        return HealthCheck::new(source, HealthType::Error, all_text.into(), fragment);
    }
    HealthCheck::new(
        source,
        HealthType::Warning,
        format!("{some_text}{}", names(backed_off.into_iter())),
        fragment,
    )
}

/// Lidarr's `FpcalcCheck`: `fpcalc` found and recent enough, unless
/// fingerprinting is off.
async fn fpcalc(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    const SOURCE: &str = "FpcalcCheck";
    use crate::music::fingerprint;
    let setting = ctx
        .db
        .call(|conn| fingerprint::AllowFingerprinting::load(conn))
        .await?;
    let found = fingerprint::detected();
    Ok(match fingerprint::health_message(setting, found.as_ref()) {
        None => HealthCheck::ok(SOURCE),
        Some((message, fragment)) => {
            HealthCheck::new(SOURCE, HealthType::Warning, message.to_string(), fragment)
        }
    })
}

/// `ApiKeyValidationCheck`.
async fn api_key_validation(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    Ok(api_key_verdict(ctx.host.as_ref()))
}

/// The originals' `MinimumLength`.
const API_KEY_MINIMUM_LENGTH: usize = 20;

fn api_key_verdict(host: Option<&HostFacts>) -> HealthCheck {
    const SOURCE: &str = "ApiKeyValidationCheck";
    // `string.Length`: UTF-16 code units.
    let short = host.is_some_and(|h| h.api_key.encode_utf16().count() < API_KEY_MINIMUM_LENGTH);
    if !short {
        return HealthCheck::ok(SOURCE);
    }
    let message = format!(
        "Please update your API key to be at least {API_KEY_MINIMUM_LENGTH} characters long. \
         You can do this via settings or the config file"
    );
    tracing::warn!("{message}");
    HealthCheck::new(SOURCE, HealthType::Warning, message, "#invalid-api-key")
}

/// `AllowedHostsCheck`.
async fn allowed_hosts(ctx: &Context<'_>) -> anyhow::Result<HealthCheck> {
    Ok(allowed_hosts_verdict(
        ctx.personality,
        ctx.personality.app_name(),
        ctx.host.as_ref(),
    ))
}

fn allowed_hosts_verdict(
    personality: crate::Personality,
    app: &str,
    host: Option<&HostFacts>,
) -> HealthCheck {
    const SOURCE: &str = "AllowedHostsCheck";
    let open = host.is_some_and(|h| {
        h.allows_every_host && h.authentication_required != crate::config::AuthenticationRequired::Enabled
    });
    if !open {
        return HealthCheck::ok(SOURCE);
    }
    tracing::warn!(
        "Allowed Hosts is not configured, requests for any hostname will be accepted. \
         You can set this via settings or the config file"
    );
    // Sonarr's string names the IP addresses too; Radarr 7's does not.
    let what = match personality {
        crate::Personality::Radarr => "any hostname",
        _ => "any hostname or IP address",
    };
    HealthCheck::new(
        SOURCE,
        HealthType::Warning,
        format!(
            "Allowed Hosts is not configured, {app} will accept requests for {what}. \
             Set Allowed Hosts in General settings to restrict which hostnames can be used to reach {app}."
        ),
        "#allowed-hosts-not-configured",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definitions_checks_are_prowlarrs_alone() {
        for source in ["IndexerNoDefinitionCheck", "OutdatedDefinitionCheck"] {
            assert!(runs_for(crate::Personality::Prowlarr, source));
            assert!(!runs_for(crate::Personality::Sonarr, source));
            assert!(!runs_for(crate::Personality::Radarr, source));
        }
    }

    /// Import Using Script on is a warning, off is nothing to say.
    #[test]
    fn script_import_on_is_said_to_be_ignored() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call_blocking(|conn| {
            assert!(script_import_verdict(conn)?.is_ok());
            store::config::set_config(conn, "UseScriptImport", "True")?;
            let verdict = script_import_verdict(conn)?;
            assert_eq!(
                (verdict.source, verdict.kind),
                ("ScriptImportCheck", HealthType::Warning)
            );
            assert!(verdict.message.starts_with("Import Using Script is on"));
            store::config::set_config(conn, "UseScriptImport", "False")?;
            assert!(script_import_verdict(conn)?.is_ok());
            Ok(())
        })
        .unwrap();
    }

    /// A connection with invalid settings is not among those the checks
    /// look at (`GetAvailableProviders`).
    #[test]
    fn a_connection_with_invalid_settings_is_not_checked() {
        let now = Utc::now();
        let verdict = |url: &str| {
            let p = crate::model::Provider {
                kind: ProviderKind::Notification,
                id: 1,
                name: "Hook".into(),
                implementation: "Webhook".into(),
                config_contract: "WebhookSettings".into(),
                settings: serde_json::json!({"url": url}),
                tags: Vec::new(),
                attributes: serde_json::json!({"onHealthIssue": true}),
            };
            crate::Db::open_in_memory()
                .unwrap()
                .call_blocking(move |conn| {
                    store::providers::insert_provider(conn, &p)?;
                    let failed = ProviderStatus {
                        escalation_level: 3,
                        disabled_till: Some(now + chrono::Duration::hours(1)),
                        ..ProviderStatus::default()
                    };
                    store::provider_status::upsert_provider_status(conn, p.kind, p.id, &failed)?;
                    notification_status_verdict(conn, crate::Personality::Sonarr, now)
                })
                .unwrap()
        };
        assert_eq!(verdict("http://hook.test/x").kind, HealthType::Error);
        assert!(verdict("http://hook.test/{x}").is_ok());
    }

    /// A connection that is on, whose script's interpreter is not there.
    #[test]
    fn a_custom_script_without_its_interpreter_is_a_warning() {
        let folder = std::env::temp_dir().join(format!("unarr-script-check-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let provider = |name: &str, text: &str, on: bool| {
            let path = folder.join(name);
            std::fs::write(&path, text).unwrap();
            crate::model::Provider {
                kind: ProviderKind::Notification,
                id: 1,
                name: name.into(),
                implementation: "CustomScript".into(),
                config_contract: "CustomScriptSettings".into(),
                settings: serde_json::json!({"path": path}),
                tags: Vec::new(),
                attributes: serde_json::json!({"onGrab": on}),
            }
        };
        let fine = provider("fine", "#!/bin/sh\n", true);
        let off = provider("off", "#!/nowhere/python3\n", false);
        let sonarr = crate::Personality::Sonarr;
        assert!(custom_script_verdict(sonarr, &[fine.clone(), off.clone()]).is_ok());
        let broken = provider("broken", "#!/nowhere/python3\n", true);
        let verdict = custom_script_verdict(sonarr, &[fine, off, broken.clone()]);
        // Each application by its own events.
        let (radarr, lidarr) = (crate::Personality::Radarr, crate::Personality::Lidarr);
        let mut own = broken;
        for (event, its, other) in [
            ("onMovieAdded", radarr, lidarr),
            ("onReleaseImport", lidarr, radarr),
        ] {
            own.attributes = serde_json::json!({event: true});
            assert!(!custom_script_verdict(its, &[own.clone()]).is_ok());
            assert!(custom_script_verdict(other, &[own.clone()]).is_ok());
        }
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(
            (verdict.source, verdict.kind),
            ("CustomScriptCheck", HealthType::Warning)
        );
        assert!(
            verdict.message.contains("broken (/nowhere/python3). ") && verdict.message.contains("-full"),
            "{}",
            verdict.message
        );
        for one in [sonarr, radarr, lidarr, crate::Personality::Prowlarr] {
            assert!(runs_for(one, "CustomScriptCheck"));
        }
    }

    /// Lidarr's `ImportMechanismCheck`: a setting never saved is on, as
    /// for its original (no migration helper); off is the warning.
    #[test]
    fn lidarr_import_mechanism_is_the_setting_alone() {
        let db = crate::db::Db::open_in_memory_for(crate::Personality::Lidarr).unwrap();
        db.call_blocking(|conn| {
            assert!(setting_only_import_mechanism_verdict(conn)?.is_ok());
            store::config::set_config(conn, "EnableCompletedDownloadHandling", "False")?;
            let verdict = setting_only_import_mechanism_verdict(conn)?;
            assert_eq!(
                (verdict.source, verdict.kind, verdict.message.as_str()),
                (
                    "ImportMechanismCheck",
                    HealthType::Warning,
                    "Enable Completed Download Handling"
                )
            );
            assert!(verdict
                .wiki_url
                .ends_with("#completed-download-handling-is-disabled"));
            store::config::set_config(conn, "EnableCompletedDownloadHandling", "True")?;
            assert!(setting_only_import_mechanism_verdict(conn)?.is_ok());
            Ok(())
        })
        .unwrap();
    }

    /// Through Lidarr's runtime, a save with the setting never saved and
    /// no client leaves no `ImportMechanismCheck` verdict, where Sonarr's
    /// migration helper would warn.
    #[tokio::test]
    async fn lidarr_runtime_has_no_import_mechanism_warning_by_default() {
        use crate::downloadclients::DownloadClientService;
        use crate::indexers::IndexerService;
        use crate::music::commands::MusicSide;
        use crate::music::downloads::MusicDownloads;
        use crate::music::search::MusicSearchService;
        use std::sync::Arc;

        let db = crate::db::Db::open_in_memory_for(crate::Personality::Lidarr).unwrap();
        let side = MusicSide {
            downloads: Arc::new(MusicDownloads::new(
                db.clone(),
                DownloadClientService::new(db.clone()),
            )),
            search: MusicSearchService::new(db.clone(), IndexerService::new(db.clone())),
            indexers: IndexerService::new(db.clone()),
            http: None,
            notification_http: None,
        };
        let clock: crate::commands::executor::Clock = Arc::new(chrono::Utc::now);
        let runtime = crate::commands::Runtime::new_lidarr(db, side, clock, Default::default())
            .await
            .unwrap();
        runtime.check_health(CheckSet::ConfigSaved).await;
        let health = runtime.health();
        assert!(
            !health.iter().any(|h| h.source == "ImportMechanismCheck"),
            "{health:?}"
        );
    }

    /// Through Radarr's runtime, with a client that cannot be reached: the
    /// setting never saved leaves no `ImportMechanismCheck` verdict, and
    /// the setting off warns, where Sonarr's would wait for the client.
    #[tokio::test]
    async fn radarr_runtime_import_mechanism_is_the_setting_alone() {
        use crate::downloadclients::DownloadClientService;
        use crate::indexers::IndexerService;
        use crate::movies::commands::MovieSide;
        use crate::movies::downloads::MovieDownloads;
        use crate::movies::search::MovieSearchService;
        use std::sync::Arc;

        let db = crate::db::Db::open_in_memory_for(crate::Personality::Radarr).unwrap();
        db.call(|conn| {
            store::providers::insert_provider(
                conn,
                &crate::model::Provider {
                    implementation: "Sabnzbd".into(),
                    config_contract: "SabnzbdSettings".into(),
                    // Nothing listens on port 1.
                    settings: serde_json::json!({"host": "127.0.0.1", "port": 1, "apiKey": "k"}),
                    ..provider(
                        ProviderKind::DownloadClient,
                        1,
                        "Unreachable",
                        serde_json::json!({"enable": true}),
                    )
                },
            )
        })
        .await
        .unwrap();
        let side = MovieSide {
            downloads: Arc::new(MovieDownloads::new(
                db.clone(),
                DownloadClientService::new(db.clone()),
            )),
            search: MovieSearchService::new(db.clone(), IndexerService::new(db.clone())),
            indexers: IndexerService::new(db.clone()),
            http: None,
            notification_http: None,
        };
        let clock: crate::commands::executor::Clock = Arc::new(chrono::Utc::now);
        let runtime = crate::commands::Runtime::new_radarr(db.clone(), side, clock, Default::default())
            .await
            .unwrap();
        let verdict = |runtime: &crate::commands::Runtime| {
            runtime
                .health()
                .into_iter()
                .find(|h| h.source == "ImportMechanismCheck")
        };
        runtime.check_health(CheckSet::ConfigSaved).await;
        assert_eq!(verdict(&runtime), None);

        db.call(|conn| store::config::set_config(conn, "EnableCompletedDownloadHandling", "False"))
            .await
            .unwrap();
        runtime.check_health(CheckSet::ConfigSaved).await;
        let warning = verdict(&runtime).expect("a warning");
        assert_eq!(warning.kind, HealthType::Warning);
        assert_eq!(warning.message, "Enable Completed Download Handling");
        assert_eq!(
            warning.wiki_url,
            "https://wiki.servarr.com/radarr/system#completed-download-handling-is-disabled"
        );
    }

    /// The `CheckOn` attributes of Sonarr 4.0.20's checks for the events
    /// of a save, as its assembly declares them.
    #[test]
    fn the_sets_of_a_save_are_the_originals() {
        let sources = |set: CheckSet| -> Vec<&'static str> {
            let mut names: Vec<_> = checks(set)
                .into_iter()
                .map(|(source, condition, _)| {
                    assert_eq!(condition, Condition::Always, "{source}");
                    source
                })
                .collect();
            names.sort_unstable();
            names
        };
        // And Unarr's own, which says that Import Using Script is not applied.
        assert_eq!(
            sources(CheckSet::ConfigSaved),
            [
                "ApiKeyValidationCheck",
                "ImportMechanismCheck",
                "ProxyCheck",
                "ScriptImportCheck"
            ]
        );
        assert_eq!(sources(CheckSet::ConfigFileSaved), ["AllowedHostsCheck"]);
        assert_eq!(
            sources(CheckSet::RootFolders),
            [
                "DownloadClientRemovesCompletedDownloadsCheck",
                "DownloadClientRootFolderCheck",
                "DownloadClientSortingCheck",
                "ImportListRootFolderCheck",
                // Radarr's alone, left out of a Sonarr run.
                "MovieCollectionRootFolderCheck",
            ]
        );
        // Radarr 6.4.4's own, by the attributes of its source.
        assert_eq!(sources(CheckSet::MoviesRefreshed), ["RemovedMovieCheck"]);
        assert_eq!(
            sources(CheckSet::MoviesGone),
            ["ImportListRootFolderCheck", "RootFolderCheck"]
        );
        assert_eq!(sources(CheckSet::Collections), ["MovieCollectionRootFolderCheck"]);
        // Radarr 7.0.3's, by the attribute of its source; Sonarr has none.
        assert_eq!(sources(CheckSet::NamingSaved), ["NamingConfigCheck"]);
        assert_eq!(
            sources(CheckSet::RemotePathMappings),
            [
                "DownloadClientRemovesCompletedDownloadsCheck",
                "DownloadClientRootFolderCheck",
                "DownloadClientSortingCheck",
                "RemotePathMappingCheck",
            ]
        );
        assert_eq!(
            sources(CheckSet::ImportLists),
            ["ImportListRootFolderCheck", "ImportListStatusCheck"]
        );
        // And `ProviderStatusChangedEvent` of a list, of a connection.
        assert_eq!(sources(CheckSet::ImportListStatuses), ["ImportListStatusCheck"]);
        assert_eq!(
            sources(CheckSet::Notifications),
            ["CustomScriptCheck", "NotificationStatusCheck"]
        );
        assert_eq!(
            sources(CheckSet::SeriesGone),
            ["ImportListRootFolderCheck", "RootFolderCheck"]
        );
    }

    /// Radarr's `NamingConfigCheck`: an error naming the deprecated tokens
    /// of the movie folder format, nothing for a format without them.
    #[test]
    fn deprecated_movie_folder_tokens_are_an_error() {
        let db = crate::db::Db::open_in_memory_for(crate::Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            let mut naming = crate::movies::store::naming(conn)?;
            assert!(naming_config_verdict(conn)?.is_ok(), "the default format");
            naming.movie_folder_format =
                "{Movie Title} ({Release Year}) {Quality Full} [{MediaInfo VideoCodec}]".into();
            crate::movies::store::set_naming(conn, &naming)?;
            let verdict = naming_config_verdict(conn)?;
            assert_eq!(
                verdict,
                HealthCheck {
                    source: "NamingConfigCheck",
                    kind: HealthType::Error,
                    message: "Movie Folder Format must not contain deprecated file related tokens: \
                              {Quality Full}, {MediaInfo VideoCodec}"
                        .into(),
                    wiki_url: "https://wiki.servarr.com/sonarr/system#movie-folder-format-must-not-contain-\
                               deprecated-file-related-tokens-quality-full-mediainfo-videocodec"
                        .into(),
                }
            );
            naming.movie_folder_format = "{Movie CleanTitle} ({Release Year}) {imdb-{ImdbId}}".into();
            crate::movies::store::set_naming(conn, &naming)?;
            assert!(naming_config_verdict(conn)?.is_ok());
            Ok(())
        })
        .unwrap();
    }

    /// `NamingConfigCheck` is Radarr 7.0.3's; Sonarr 4.0.20 has none, and
    /// a Sonarr run leaves it out, as after a save of its naming.
    #[test]
    fn the_naming_check_is_radarrs_alone() {
        use crate::Personality::*;
        let all = |p| -> Vec<&'static str> {
            checks(CheckSet::All)
                .into_iter()
                .map(|(source, _, _)| source)
                .filter(|source| runs_for(p, source))
                .collect()
        };
        assert!(all(Radarr).contains(&"NamingConfigCheck"));
        assert!(!all(Sonarr).contains(&"NamingConfigCheck"));
        assert!(runs_for(Radarr, "NamingConfigCheck"));
        assert!(!runs_for(Sonarr, "NamingConfigCheck"));
        assert!(!runs_for(Lidarr, "NamingConfigCheck"));
    }

    /// The four checks of a silent failure are both originals': every
    /// run, of either personality, has them; a run after a status change
    /// has the two of the statuses, one after a provider change neither.
    #[test]
    fn the_checks_of_a_silent_failure_are_both_personalities() {
        use crate::Personality::*;
        let run = |set, p| -> Vec<&'static str> {
            checks(set)
                .into_iter()
                .map(|(source, _, _)| source)
                .filter(|source| runs_for(p, source))
                .collect()
        };
        for p in [Sonarr, Radarr] {
            for source in [
                "ImportListStatusCheck",
                "NotificationStatusCheck",
                "ApiKeyValidationCheck",
                "AllowedHostsCheck",
            ] {
                assert!(run(CheckSet::All, p).contains(&source), "{p:?} {source}");
            }
            let statuses = run(CheckSet::Statuses, p);
            assert!(statuses.contains(&"ImportListStatusCheck"));
            assert!(statuses.contains(&"NotificationStatusCheck"));
            let providers = run(CheckSet::Providers, p);
            assert!(!providers.contains(&"ImportListStatusCheck"));
            assert!(!providers.contains(&"NotificationStatusCheck"));
        }
    }

    fn provider(
        kind: ProviderKind,
        id: i64,
        name: &str,
        attributes: serde_json::Value,
    ) -> crate::model::Provider {
        crate::model::Provider {
            kind,
            id,
            name: name.into(),
            implementation: "Whatever".into(),
            config_contract: "WhateverSettings".into(),
            settings: serde_json::json!({}),
            tags: Vec::new(),
            attributes,
        }
    }

    fn backed_off(conn: &rusqlite::Connection, kind: ProviderKind, id: i64, now: DateTime<Utc>, till: i64) {
        store::provider_status::upsert_provider_status(
            conn,
            kind,
            id,
            &ProviderStatus {
                initial_failure: Some(now - Duration::minutes(10)),
                most_recent_failure: Some(now - Duration::minutes(1)),
                escalation_level: 1,
                disabled_till: Some(now + Duration::minutes(till)),
                last_rss_sync_release_info: None,
            },
        )
        .unwrap();
    }

    /// `ImportListStatusCheck`, per personality: a list in back-off is a
    /// warning naming it, all of them an error; a list not enabled is not
    /// counted, nor is a back-off that has run out. Sonarr counts the
    /// lists that add automatically, Radarr those enabled.
    #[test]
    fn import_lists_in_back_off_are_reported() {
        use crate::Personality::*;
        use serde_json::json;
        const KIND: ProviderKind = ProviderKind::ImportList;
        let now = Utc::now();
        for p in [Sonarr, Radarr] {
            let on = match p {
                Radarr => json!({"enabled": true, "enableAuto": false}),
                _ => json!({"enableAutomaticAdd": true}),
            };
            // Radarr's `enableAuto` and Sonarr's absent flag: not enabled.
            let off = match p {
                Radarr => json!({"enabled": false, "enableAuto": true}),
                _ => json!({"enableAutomaticAdd": false}),
            };
            let db = crate::db::Db::open_in_memory_for(p).unwrap();
            db.call_blocking(move |conn| {
                for (id, name, a) in [(1, "Simkl", &on), (2, "IMDb", &on), (3, "Off", &off)] {
                    store::providers::insert_provider(conn, &provider(KIND, id, name, a.clone()))?;
                }
                assert!(
                    import_list_status_verdict(conn, p, now)?.is_ok(),
                    "{p:?}: none failed"
                );
                // A back-off that has run out, and one of a list not enabled.
                backed_off(conn, KIND, 1, now, -1);
                backed_off(conn, KIND, 3, now, 5);
                assert!(
                    import_list_status_verdict(conn, p, now)?.is_ok(),
                    "{p:?}: none blocked"
                );
                backed_off(conn, KIND, 2, now, 5);
                let one = import_list_status_verdict(conn, p, now)?;
                assert_eq!(
                    (one.source, one.kind, one.message.as_str()),
                    (
                        "ImportListStatusCheck",
                        HealthType::Warning,
                        "Lists unavailable due to failures: IMDb"
                    ),
                    "{p:?}"
                );
                assert_eq!(
                    one.wiki_url,
                    "https://wiki.servarr.com/sonarr/system#import-lists-are-unavailable-due-to-failures"
                );
                backed_off(conn, KIND, 1, now, 5);
                let all = import_list_status_verdict(conn, p, now)?;
                assert_eq!(
                    (all.kind, all.message.as_str()),
                    (HealthType::Error, "All lists are unavailable due to failures"),
                    "{p:?}"
                );
                Ok(())
            })
            .unwrap();
        }
    }

    /// `NotificationStatusCheck`, per personality: a connection with no
    /// event on is not counted; `OnUpgrade` alone turns none on.
    #[test]
    fn notifications_in_back_off_are_reported() {
        use crate::Personality::*;
        use serde_json::json;
        const KIND: ProviderKind = ProviderKind::Notification;
        let now = Utc::now();
        for p in [Sonarr, Radarr, Lidarr, Prowlarr] {
            let db = crate::db::Db::open_in_memory_for(p).unwrap();
            db.call_blocking(move |conn| {
                let added = match p {
                    Sonarr => "onSeriesAdd",
                    Radarr => "onMovieAdded",
                    Lidarr => "onReleaseImport",
                    Prowlarr => "onApplicationUpdate",
                };
                store::providers::insert_provider(
                    conn,
                    &provider(KIND, 1, "Discord", json!({"onGrab": true})),
                )?;
                store::providers::insert_provider(conn, &provider(KIND, 2, "Hook", json!({added: true})))?;
                store::providers::insert_provider(
                    conn,
                    &provider(KIND, 3, "Upgrades", json!({"onUpgrade": true})),
                )?;
                assert!(notification_status_verdict(conn, p, now)?.is_ok());
                backed_off(conn, KIND, 3, now, 5);
                assert!(
                    notification_status_verdict(conn, p, now)?.is_ok(),
                    "{p:?}: not enabled"
                );
                backed_off(conn, KIND, 2, now, 5);
                let one = notification_status_verdict(conn, p, now)?;
                assert_eq!(
                    (one.source, one.kind, one.message.as_str()),
                    (
                        "NotificationStatusCheck",
                        HealthType::Warning,
                        "Notifications unavailable due to failures: Hook"
                    ),
                    "{p:?}"
                );
                assert!(one
                    .wiki_url
                    .ends_with("#notifications-are-unavailable-due-to-failures"));
                backed_off(conn, KIND, 1, now, 5);
                let all = notification_status_verdict(conn, p, now)?;
                assert_eq!(
                    (all.kind, all.message.as_str()),
                    (
                        HealthType::Error,
                        "All notifications are unavailable due to failures"
                    )
                );
                Ok(())
            })
            .unwrap();
        }
    }

    fn facts(
        api_key: &str,
        allows_every_host: bool,
        required: crate::config::AuthenticationRequired,
    ) -> HostFacts {
        HostFacts {
            api_key: api_key.into(),
            allows_every_host,
            authentication_required: required,
        }
    }

    /// `ApiKeyValidationCheck`: a key under 20 characters is a warning.
    #[test]
    fn a_short_api_key_is_a_warning() {
        use crate::config::AuthenticationRequired::Enabled;
        assert!(api_key_verdict(None).is_ok());
        assert!(api_key_verdict(Some(&facts(&"a".repeat(20), false, Enabled))).is_ok());
        assert!(api_key_verdict(Some(&facts("0123456789abcdef0123456789abcdef", false, Enabled))).is_ok());
        let short = api_key_verdict(Some(&facts(&"a".repeat(19), false, Enabled)));
        assert_eq!(
            short,
            HealthCheck {
                source: "ApiKeyValidationCheck",
                kind: HealthType::Warning,
                message: "Please update your API key to be at least 20 characters long. \
                          You can do this via settings or the config file"
                    .into(),
                wiki_url: "https://wiki.servarr.com/sonarr/system#invalid-api-key".into(),
            }
        );
    }

    /// `AllowedHostsCheck`, per personality: every host served without
    /// authentication required is a warning, with each original's string.
    #[test]
    fn allowed_hosts_unset_without_authentication_is_a_warning() {
        use crate::config::AuthenticationRequired::*;
        use crate::Personality::*;
        for p in [Sonarr, Radarr] {
            assert!(allowed_hosts_verdict(p, "App", None).is_ok());
            assert!(allowed_hosts_verdict(p, "App", Some(&facts("k", true, Enabled))).is_ok());
            assert!(
                allowed_hosts_verdict(p, "App", Some(&facts("k", false, DisabledForLocalAddresses))).is_ok()
            );
            for required in [DisabledForLocalAddresses, DisabledForLocalhost] {
                let open = allowed_hosts_verdict(p, "App", Some(&facts("k", true, required)));
                assert_eq!(
                    (open.source, open.kind),
                    ("AllowedHostsCheck", HealthType::Warning)
                );
                assert!(open.wiki_url.ends_with("#allowed-hosts-not-configured"));
            }
        }
        let message = |p| {
            allowed_hosts_verdict(p, "Sonarr", Some(&facts("k", true, DisabledForLocalAddresses))).message
        };
        assert_eq!(
            message(Sonarr),
            "Allowed Hosts is not configured, Sonarr will accept requests for any hostname or IP address. \
             Set Allowed Hosts in General settings to restrict which hostnames can be used to reach Sonarr."
        );
        assert_eq!(
            message(Radarr),
            "Allowed Hosts is not configured, Sonarr will accept requests for any hostname. \
             Set Allowed Hosts in General settings to restrict which hostnames can be used to reach Sonarr."
        );
    }

    #[test]
    fn collections_under_a_missing_root_folder_are_named() {
        const SOURCE: &str = "MovieCollectionRootFolderCheck";
        let roots = vec!["/movies".to_string()];
        let on_disk = |path: &str| path.trim_end_matches('/') == "/movies";
        let collection = |path: &str, title: &str| (path.to_string(), title.to_string());
        // Every collection under a root folder that is there: no verdict.
        let fine = collection_root_folders_verdict(
            SOURCE,
            &[
                collection("/movies", "Alien Collection"),
                collection("/movies/", "Dune Collection"),
            ],
            &roots,
            on_disk,
        );
        assert_eq!(fine.kind, HealthType::Ok);
        // One folder that is no root folder, with both its collections.
        let one = collection_root_folders_verdict(
            SOURCE,
            &[
                collection("/films", "Alien Collection"),
                collection("/movies", "Dune Collection"),
                collection("/films", "Blade Runner Collection"),
            ],
            &roots,
            on_disk,
        );
        assert_eq!(one.kind, HealthType::Error);
        assert_eq!(
            one.message,
            "Missing root folder for movie collection: /films (Alien Collection, Blade Runner Collection)"
        );
        assert!(one.wiki_url.ends_with("#movie-collection-missing-root-folder"));
        // A root folder that is known and not on the disk, and a blank one.
        let many = collection_root_folders_verdict(
            SOURCE,
            &[
                collection("/movies", "Alien Collection"),
                collection("", "Dune Collection"),
            ],
            &roots,
            |_| false,
        );
        assert_eq!(
            many.message,
            "Multiple root folders are missing for movie collections: /movies (Alien Collection) |  (Dune Collection)"
        );
    }

    #[test]
    fn mounts_are_read_and_matched() {
        let table = "/dev/sda1 / ext4 rw,relatime 0 0\n/dev/sdb1 /mnt/media ext4 ro,relatime 0 0\ntmpfs /mnt/media\\040two tmpfs rw 0 0\n";
        let mounts = parse_mounts(table);
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[2].root, "/mnt/media two");
        let m = mount_of(&mounts, "/mnt/media/tv/Show").unwrap();
        assert_eq!(m.device, "/dev/sdb1");
        assert!(m.read_only);
        let root = mount_of(&mounts, "/home/user/tv").unwrap();
        assert_eq!(root.root, "/");
        assert!(!root.read_only);
        assert_eq!(mount_of(&mounts, "/mnt/mediax").unwrap().root, "/");
    }

    #[test]
    fn a_missing_recycle_bin_is_not_writable() {
        assert!(!folder_writable("/nonexistent/unarr/recycle"));
        let dir = std::env::temp_dir().join(format!("unarr_health_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(folder_writable(dir.to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_verdicts_by_source() {
        let mut results = Vec::new();
        let bad = HealthCheck::new(
            "RootFolderCheck",
            HealthType::Error,
            "Missing root folder: /tv".into(),
            "#missing-root-folder",
        );
        assert!(merge(
            &mut results,
            vec![HealthCheck::ok("IndexerRssCheck"), bad.clone()]
        ));
        assert_eq!(results, vec![bad.clone()]);
        assert_eq!(
            results[0].wiki_url,
            "https://wiki.servarr.com/sonarr/system#missing-root-folder"
        );
        assert!(
            !merge(&mut results, vec![bad.clone()]),
            "the same verdict changes nothing"
        );
        assert!(merge(&mut results, vec![HealthCheck::ok("RootFolderCheck")]));
        assert!(results.is_empty());
    }

    #[test]
    fn picks_the_best_root_folder() {
        let roots = vec!["/tv".to_string(), "/tv/kids".to_string()];
        assert_eq!(best_root_folder("/tv/kids/Bluey", &roots), "/tv/kids");
        assert_eq!(best_root_folder("/tv/The Pitt", &roots), "/tv");
        assert_eq!(best_root_folder("/media/Other", &roots), "/media");
        assert!(paths_equal("/downloads/", "/downloads"));
    }
}
