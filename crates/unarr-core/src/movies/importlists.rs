//! Radarr's import lists: the movies a list names are added to the
//! library, and the library is checked against the lists
//! (`ImportListSyncService`, `FetchAndParseImportListService`,
//! `ImportListStatusService`).
//!
//! The IMDb lists (`IMDbListImport`), Simkl's user watchlist
//! (`SimklUserImport`) and the six TMDb lists (`movies::tmdb`) are
//! fetched. The other implementations keep their settings and are skipped
//! by the sync.

use crate::sync::Recover;
use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

use crate::db::Db;
use crate::importlists::simkl;
use crate::indexers::status;
use crate::metadata::{BoxFuture, Upstreams};
use crate::model::{Provider, ProviderKind};
use crate::movies::library::{self, NewMovie, WriteError};
use crate::movies::metadata::{
    CollectionInfo, MapContext, MovieInfo, MovieMetadataError, MovieMetadataProvider,
};
use crate::movies::model::MovieStatus;
use crate::movies::simkl::{self as movie_simkl, ListMovie};
use crate::movies::store as movies;
use crate::movies::tmdb;
use crate::store;
use crate::validation::ValidationFailure;

const KIND: ProviderKind = ProviderKind::ImportList;

/// The IMDb lists.
pub const IMPLEMENTATION: &str = "IMDbListImport";

/// `IMDbListImport.MinRefreshInterval`.
pub const MIN_REFRESH_INTERVAL: Duration = Duration::hours(12);

/// Simkl's settings as Radarr's list has them.
fn simkl_settings(settings: &Value) -> simkl::Settings {
    simkl::Settings::for_app(settings, &simkl::RADARR)
}

/// `ImportListDefinition` as Radarr's resource carries it.
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    /// Whether the list is fetched at all (`Enable`).
    pub enabled: bool,
    /// Whether what it names is added to the library (`EnableAuto`).
    pub enable_auto: bool,
    /// A `MonitorTypes` name, as the API spells it.
    pub monitor: String,
    pub search_on_add: bool,
    pub root_folder_path: String,
    pub quality_profile_id: i64,
    pub minimum_availability: MovieStatus,
    pub tags: Vec<i64>,
    pub settings: Value,
}

impl Definition {
    pub fn from_provider(p: &Provider) -> Definition {
        let a = &p.attributes;
        let flag = |key: &str| a[key].as_bool().unwrap_or(false);
        let text = |key: &str| a[key].as_str().unwrap_or("");
        Definition {
            id: p.id,
            name: p.name.clone(),
            implementation: p.implementation.clone(),
            enabled: flag("enabled"),
            enable_auto: flag("enableAuto"),
            monitor: text("monitor").to_string(),
            search_on_add: flag("searchOnAdd"),
            root_folder_path: text("rootFolderPath").to_string(),
            quality_profile_id: a["qualityProfileId"].as_i64().unwrap_or(0),
            minimum_availability: MovieStatus::parse(text("minimumAvailability"))
                .unwrap_or(MovieStatus::Released),
            tags: p.tags.clone(),
            settings: p.settings.clone(),
        }
    }

    /// Whether this is a list the sync knows how to fetch.
    pub fn supported(&self) -> bool {
        self.implementation == IMPLEMENTATION
            || self.implementation == simkl::IMPLEMENTATION
            || tmdb::is_tmdb(&self.implementation)
    }

    /// `MinRefreshInterval`: twelve hours for IMDb and TMDb, six for Simkl.
    fn min_refresh_interval(&self) -> Duration {
        if self.implementation == simkl::IMPLEMENTATION {
            simkl::MIN_REFRESH_INTERVAL
        } else {
            MIN_REFRESH_INTERVAL
        }
    }
}

/// `IMDbListSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub list_id: String,
}

impl Settings {
    pub fn from_json(settings: &Value) -> Settings {
        Settings {
            list_id: settings["listId"].as_str().unwrap_or("").trim().to_string(),
        }
    }

    /// `IMDbSettingsValidator`: a list id of one of the three shapes, the
    /// first failure only (the rules cascade).
    pub fn validate(&self) -> Vec<ValidationFailure> {
        if self.list_id.is_empty() {
            return vec![ValidationFailure::setting_not_empty(
                "ListId",
                json!(self.list_id),
            )];
        }
        let user_list = self
            .list_id
            .strip_prefix("ur")
            .or_else(|| self.list_id.strip_prefix("UR"))
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        if !user_list && !["top250", "popular"].contains(&self.list_id.to_lowercase().as_str()) {
            return vec![ValidationFailure::setting(
                "ListId",
                "List ID must be 'top250', 'popular' or an IMDb user watchlist of the form 'ur12345678'",
                json!(self.list_id),
            )];
        }
        Vec::new()
    }
}

/// What a sync changed in the library.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// The movies added, in the order they were.
    pub added: Vec<i64>,
    /// The movies the library clean unmonitored.
    pub updated: Vec<i64>,
    /// The movies it removed with the collections they left empty, and
    /// whether their files are to go with them.
    pub removed: Option<(library::Deleted, bool)>,
}

/// `ListSyncLevelType`: what happens to a movie no list names any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncLevel {
    Disabled,
    LogOnly,
    KeepAndUnmonitor,
    RemoveAndKeep,
    RemoveAndDelete,
}

impl SyncLevel {
    pub fn parse(s: &str) -> SyncLevel {
        match s.trim().to_ascii_lowercase().as_str() {
            "logonly" => SyncLevel::LogOnly,
            "keepandunmonitor" => SyncLevel::KeepAndUnmonitor,
            "removeandkeep" => SyncLevel::RemoveAndKeep,
            "removeanddelete" => SyncLevel::RemoveAndDelete,
            _ => SyncLevel::Disabled,
        }
    }
}

/// A provider that remembers the movies it was asked for during one
/// sync. The original asks twice for every movie a list adds, once to map
/// the list's item and once to add it; the second answer is the first.
struct Remembering<'p> {
    inner: &'p dyn MovieMetadataProvider,
    movies: std::sync::Mutex<std::collections::HashMap<i64, MovieInfo>>,
}

impl<'p> Remembering<'p> {
    fn new(inner: &'p dyn MovieMetadataProvider) -> Remembering<'p> {
        Remembering {
            inner,
            movies: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl MovieMetadataProvider for Remembering<'_> {
    fn movie_info<'a>(
        &'a self,
        tmdb_id: i64,
        ctx: &'a MapContext,
    ) -> BoxFuture<'a, Result<MovieInfo, MovieMetadataError>> {
        Box::pin(async move {
            if let Some(known) = self.movies.lock().recover().get(&tmdb_id).cloned() {
                return Ok(known);
            }
            let info = self.inner.movie_info(tmdb_id, ctx).await?;
            // Without the credits, the bulk of an answer: neither the
            // mapping of a list's item nor an add reads them (the
            // refresh that follows an add asks for the movie again).
            let mut kept = info.clone();
            kept.credits = Vec::new();
            self.movies.lock().recover().insert(tmdb_id, kept);
            Ok(info)
        })
    }

    fn movie_by_imdb_id<'a>(
        &'a self,
        imdb_id: &'a str,
        ctx: &'a MapContext,
    ) -> BoxFuture<'a, Result<Option<MovieInfo>, MovieMetadataError>> {
        self.inner.movie_by_imdb_id(imdb_id, ctx)
    }

    fn collection_info<'a>(
        &'a self,
        tmdb_id: i64,
        ctx: &'a MapContext,
    ) -> BoxFuture<'a, Result<CollectionInfo, MovieMetadataError>> {
        self.inner.collection_info(tmdb_id, ctx)
    }

    fn search<'a>(
        &'a self,
        q: &'a str,
        year: &'a str,
        ctx: &'a MapContext,
    ) -> BoxFuture<'a, Result<Vec<MovieInfo>, MovieMetadataError>> {
        self.inner.search(q, year, ctx)
    }

    fn changed_movies(
        &self,
        since: DateTime<Utc>,
    ) -> BoxFuture<'_, Result<std::collections::HashSet<i64>, MovieMetadataError>> {
        self.inner.changed_movies(since)
    }

    fn list<'a>(
        &'a self,
        route: &'a str,
        ctx: &'a MapContext,
    ) -> BoxFuture<'a, Result<Vec<MovieInfo>, MovieMetadataError>> {
        self.inner.list(route, ctx)
    }
}

/// Why a list could not be read.
pub struct FetchFailure {
    pub message: String,
    /// A transport error, which the originals do not escalate.
    pub connection: bool,
}

/// What asking a list gave.
enum Fetched {
    Movies(Vec<ListMovie>),
    /// Simkl says the user did nothing since the last fetch: nothing is
    /// read, and the list counts as failed so that nothing is cleaned.
    Unchanged,
    Failed {
        message: String,
        /// `TooManyRequestsException`'s wait.
        minimum_back_off: Duration,
        connection: bool,
    },
}

/// The import lists' service for movies: the database, and the way out.
#[derive(Debug, Clone)]
pub struct MovieImportLists {
    db: Db,
    client: reqwest::Client,
    upstreams: Upstreams,
}

/// The rules of a list's settings, by its implementation.
fn settings_failures(implementation: &str, settings: &Value) -> Vec<ValidationFailure> {
    if implementation == IMPLEMENTATION {
        Settings::from_json(settings).validate()
    } else if implementation == simkl::IMPLEMENTATION {
        simkl_settings(settings).validate()
    } else if let Some(settings) = tmdb::Settings::new(implementation, settings) {
        settings.validate()
    } else {
        Vec::new()
    }
}

impl MovieImportLists {
    /// `client` is Radarr's own, the one Simkl is asked through; the IMDb
    /// lists come from the metadata provider.
    pub fn new(db: Db, client: reqwest::Client, upstreams: Upstreams) -> MovieImportLists {
        MovieImportLists {
            db,
            client,
            upstreams,
        }
    }

    /// The settings' own rules, before anything is asked of the list.
    pub fn validate_settings(provider: &Provider) -> Vec<ValidationFailure> {
        settings_failures(&provider.implementation, &provider.settings)
    }

    /// `RequestAction`: Simkl's and TMDb's sign-in; anything else is `{}`.
    pub async fn action(
        &self,
        provider: &Provider,
        name: &str,
        query: &[(String, String)],
        now: DateTime<Utc>,
    ) -> Result<Value, String> {
        if provider.implementation == tmdb::USER {
            return tmdb::action(&self.client, &self.upstreams, name, query).await;
        }
        if provider.implementation != simkl::IMPLEMENTATION {
            return Ok(json!({}));
        }
        let settings = simkl_settings(&provider.settings);
        simkl::action(&self.client, &self.upstreams, &settings, name, query, now)
            .await
            .map_err(|f| f.message)
    }

    /// `HttpImportListBase.TestConnection`: the list answers, with
    /// something. An implementation that is not fetched passes untested.
    pub async fn test(
        &self,
        provider: &dyn MovieMetadataProvider,
        ctx: &MapContext,
        definition: &Provider,
        now: DateTime<Utc>,
    ) -> Vec<ValidationFailure> {
        let fetched =
            if let Some(settings) = tmdb::Settings::new(&definition.implementation, &definition.settings) {
                match tmdb::test(&self.client, &self.upstreams, &settings, now).await {
                    Ok(Some(count)) => Ok(count),
                    Ok(None) => {
                        return vec![ValidationFailure::warning(
                            "",
                            "No data could be retrieved from your import list, please check your settings.",
                        )]
                    }
                    Err(f) => Err(FetchFailure {
                        message: f.message,
                        connection: f.connection,
                    }),
                }
            } else if definition.implementation == IMPLEMENTATION {
                let settings = Settings::from_json(&definition.settings);
                fetch_items(provider, ctx, &settings).await.map(|ids| ids.len())
            } else if definition.implementation == simkl::IMPLEMENTATION {
                let settings = simkl_settings(&definition.settings);
                movie_simkl::fetch_items(&self.client, &self.upstreams, &settings)
                    .await
                    .map(|movies| movies.len())
                    .map_err(|f| FetchFailure {
                        message: f.message,
                        connection: f.connection,
                    })
            } else {
                tracing::warn!(
                    "Import list {} ({}) is not supported and was not tested",
                    definition.name,
                    definition.implementation
                );
                return Vec::new();
            };
        match fetched {
            Ok(0) => vec![ValidationFailure::warning(
                "",
                "No results were returned from your import list, please check your settings and the log for details.",
            )],
            Ok(_) => Vec::new(),
            Err(failure) => {
                tracing::warn!("Unable to connect to import list: {}", failure.message);
                vec![ValidationFailure::error(
                    "",
                    &format!(
                        "Unable to connect to import list: {}. Check the log surrounding this error for details.",
                        failure.message
                    ),
                )]
            }
        }
    }

    /// `ImportListFactory.Test`: a stored list remembers how its test went.
    pub async fn record_test(&self, id: i64, valid: bool, now: DateTime<Utc>) -> anyhow::Result<()> {
        if id == 0 {
            return Ok(());
        }
        if valid {
            self.record_success(id).await
        } else {
            self.record_failure(id, now, Duration::zero(), true).await
        }
    }

    async fn record_success(&self, id: i64) -> anyhow::Result<()> {
        self.db
            .call(move |conn| {
                let mut s = store::provider_status::provider_status(conn, KIND, id)?;
                if status::record_success(&mut s) {
                    store::provider_status::upsert_provider_status(conn, KIND, id, &s)?;
                }
                Ok(())
            })
            .await
    }

    async fn record_failure(
        &self,
        id: i64,
        now: DateTime<Utc>,
        minimum_back_off: Duration,
        escalate: bool,
    ) -> anyhow::Result<()> {
        self.db
            .call(move |conn| {
                let mut s = store::provider_status::provider_status(conn, KIND, id)?;
                let policy = status::Policy::indexer(Some(crate::time::process_start()));
                status::record_failure_with(&mut s, now, minimum_back_off, escalate, &policy);
                store::provider_status::upsert_provider_status(conn, KIND, id, &s)
            })
            .await
    }

    async fn definitions(&self) -> anyhow::Result<Vec<Definition>> {
        self.db
            .call(|conn| {
                Ok(store::providers::list_providers(conn, KIND)?
                    .iter()
                    .map(Definition::from_provider)
                    .collect())
            })
            .await
    }

    /// The list's movies as it names them (`IImportList.Fetch`).
    async fn fetch(
        &self,
        provider: &dyn MovieMetadataProvider,
        ctx: &MapContext,
        list: &Definition,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Fetched> {
        if list.implementation == simkl::IMPLEMENTATION {
            let settings = simkl_settings(&list.settings);
            let prepared =
                simkl::prepare(&self.db, &self.client, &self.upstreams, list.id, settings, now).await?;
            let Some(settings) = prepared else {
                return Ok(Fetched::Unchanged);
            };
            return Ok(
                match movie_simkl::fetch_items(&self.client, &self.upstreams, &settings).await {
                    Ok(movies) => Fetched::Movies(movies),
                    Err(f) => Fetched::Failed {
                        message: f.message,
                        minimum_back_off: f.minimum_back_off,
                        connection: f.connection,
                    },
                },
            );
        }
        if let Some(settings) = tmdb::Settings::new(&list.implementation, &list.settings) {
            return Ok(
                match tmdb::fetch_items(&self.client, &self.upstreams, &settings, now).await {
                    Ok(movies) => Fetched::Movies(movies),
                    Err(f) => Fetched::Failed {
                        message: f.message,
                        minimum_back_off: f.minimum_back_off,
                        connection: f.connection,
                    },
                },
            );
        }
        let settings = Settings::from_json(&list.settings);
        Ok(match fetch_items(provider, ctx, &settings).await {
            Ok(ids) => Fetched::Movies(
                ids.into_iter()
                    .map(|tmdb_id| ListMovie {
                        tmdb_id,
                        ..ListMovie::default()
                    })
                    .collect(),
            ),
            Err(f) => Fetched::Failed {
                message: f.message,
                minimum_back_off: Duration::zero(),
                connection: f.connection,
            },
        })
    }

    /// `MapMovieToTmdbMovie`: the metadata row of a list's movie, by its
    /// TMDB id, else its IMDb id, else its title; the row the library
    /// knows, or the provider's, written down. `None` when it maps to
    /// nothing.
    async fn map(
        &self,
        provider: &dyn MovieMetadataProvider,
        ctx: &MapContext,
        list: &Definition,
        movie: ListMovie,
    ) -> anyhow::Result<Option<i64>> {
        let not_mapped = |title: &str| {
            tracing::warn!("Couldn't map movie {title} to a movie on The Movie DB. It will not be added :(");
        };
        let info = if movie.tmdb_id > 0 {
            let tmdb_id = movie.tmdb_id;
            if let Some(row) = self
                .db
                .call(move |conn| movies::metadata_by_tmdb_id(conn, tmdb_id))
                .await?
            {
                return Ok(Some(row.id));
            }
            match provider.movie_info(tmdb_id, ctx).await {
                Ok(info) => info,
                Err(MovieMetadataError::MovieNotFound(_)) => return Ok(None),
                Err(e) => {
                    tracing::warn!("Error during Import List Sync of {}: {e}", list.name);
                    return Ok(None);
                }
            }
        } else if let Some(imdb_id) = movie.imdb_id.as_deref().filter(|i| !i.trim().is_empty()) {
            let Some(imdb_id) = crate::parser::title::normalize_imdb_id(imdb_id) else {
                not_mapped(&movie.title);
                return Ok(None);
            };
            let known = imdb_id.clone();
            if let Some(row) = self
                .db
                .call(move |conn| movies::metadata_by_imdb_id(conn, &known))
                .await?
            {
                return Ok(Some(row.id));
            }
            match provider.movie_by_imdb_id(&imdb_id, ctx).await {
                Ok(Some(info)) => info,
                Ok(None) | Err(_) => {
                    not_mapped(&movie.title);
                    return Ok(None);
                }
            }
        } else {
            // `SearchForNewMovie` on the title: Simkl's movies carry no
            // year the original reads.
            match library::lookup(&self.db, provider, ctx, Some(&movie.title))
                .await
                .ok()
                .and_then(|found| found.into_iter().next())
            {
                Some(library::Found::Library(known)) => return Ok(Some(known.metadata.id)),
                Some(library::Found::New(info)) => *info,
                None => {
                    not_mapped(&movie.title);
                    return Ok(None);
                }
            }
        };
        let mut metadata = info.metadata;
        Ok(Some(
            self.db
                .call(move |conn| movies::upsert_metadata(conn, &mut metadata))
                .await?,
        ))
    }

    /// One list fetched and its stored movies brought in line
    /// (`SyncMoviesForList`). Returns the metadata rows it named, or
    /// `None` when the list failed (or had nothing new to say).
    async fn fetch_and_store(
        &self,
        provider: &dyn MovieMetadataProvider,
        ctx: &MapContext,
        list: &Definition,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<Vec<i64>>> {
        if !list.supported() {
            tracing::warn!(
                "Import list {} ({}) is not supported and was not synced",
                list.name,
                list.implementation
            );
            return Ok(None);
        }
        let id = list.id;
        let found = match self.fetch(provider, ctx, list, now).await? {
            Fetched::Movies(found) => {
                self.record_success(id).await?;
                found
            }
            Fetched::Unchanged => {
                // `UpdateListSyncStatus` still runs: the list waits for
                // its interval again.
                tracing::debug!("Found 0 from Import List {} ({})", list.implementation, list.name);
                self.db
                    .call(move |conn| store::import_lists::record_sync(conn, id, now, false))
                    .await?;
                return Ok(None);
            }
            Fetched::Failed {
                message,
                minimum_back_off,
                connection,
            } => {
                tracing::warn!("Unable to connect to import list {}: {message}", list.name);
                self.record_failure(id, now, minimum_back_off, !connection)
                    .await?;
                return Ok(None);
            }
        };
        tracing::debug!(
            "Found {} from Import List {} ({})",
            found.len(),
            list.implementation,
            list.name
        );
        // `MapMovieReports`: the metadata row the library already has, or
        // the one the provider is asked for and that is written down.
        let mut metadata_ids = Vec::new();
        for movie in found {
            let Some(row) = self.map(provider, ctx, list, movie).await? else {
                continue;
            };
            if !metadata_ids.contains(&row) {
                metadata_ids.push(row);
            }
        }
        let rows = metadata_ids.clone();
        self.db
            .call(move |conn| movies::sync_movies_for_list(conn, id, &rows))
            .await?;
        self.db
            .call(move |conn| store::import_lists::record_sync(conn, id, now, false))
            .await?;
        Ok(Some(metadata_ids))
    }

    /// `ImportListSyncService.Execute`: the list named whatever its
    /// schedule, or every enabled list that is due; then the movies they
    /// name that the library lacks. A clean of the library comes first,
    /// as the original runs it before it processes the items.
    pub async fn sync(
        &self,
        provider: &dyn MovieMetadataProvider,
        definition_id: Option<i64>,
        now: DateTime<Utc>,
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> anyhow::Result<Outcome> {
        let ctx = crate::movies::refresh::map_context(&self.db, now).await?;
        let remembering = Remembering::new(provider);
        let provider: &dyn MovieMetadataProvider = &remembering;
        let lists = self.definitions().await?;
        let mut named: Vec<(i64, Vec<i64>)> = Vec::new();
        match definition_id {
            Some(id) => {
                let list = lists
                    .iter()
                    .find(|l| l.id == id)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "NzbDrone.Core.Datastore.ModelNotFoundException: ImportListDefinition with ID {id} does not exist"
                        )
                    })?;
                progress(format!("Starting Import List Refresh for List {}", list.name));
                if !list.enabled {
                    tracing::debug!(
                        "Import List {} ({}) is not enabled, skipping.",
                        list.implementation,
                        list.name
                    );
                    return Ok(Outcome::default());
                }
                if !settings_failures(&list.implementation, &list.settings).is_empty() {
                    tracing::warn!(
                        "Import List {} ({}) has invalid settings, skipping.",
                        list.implementation,
                        list.name
                    );
                    return Ok(Outcome::default());
                }
                if let Some(ids) = self.fetch_and_store(provider, &ctx, list, now).await? {
                    named.push((list.id, ids));
                }
            }
            None => {
                let enabled: Vec<&Definition> = lists.iter().filter(|l| l.enabled).collect();
                if enabled.is_empty() {
                    tracing::debug!("No enabled import lists, skipping sync and cleaning");
                    return Ok(Outcome::default());
                }
                let statuses = self
                    .db
                    .call(|conn| store::provider_status::provider_statuses(conn, KIND))
                    .await?;
                let mut synced = 0;
                let mut any_failure = false;
                for list in enabled {
                    let id = list.id;
                    let last = self
                        .db
                        .call(move |conn| store::import_lists::sync_status(conn, id))
                        .await?
                        .last_info_sync;
                    if last.is_some_and(|l| now < l + list.min_refresh_interval()) {
                        tracing::trace!(
                            "Skipping refresh of Import List {} ({}) due to minimum refresh interval",
                            list.implementation,
                            list.name
                        );
                        continue;
                    }
                    if statuses.iter().any(|(sid, s)| *sid == id && s.is_disabled(now)) {
                        tracing::debug!(
                            "Temporarily ignoring Import List {} ({}) due to recent failures.",
                            list.implementation,
                            list.name
                        );
                        any_failure = true;
                        continue;
                    }
                    progress(format!(
                        "Syncing Movies for Import List {} ({})",
                        list.implementation, list.name
                    ));
                    match self.fetch_and_store(provider, &ctx, list, now).await? {
                        Some(ids) => named.push((id, ids)),
                        None => any_failure = true,
                    }
                    synced += 1;
                }
                if synced == 0 {
                    return Ok(Outcome::default());
                }
                if !any_failure {
                    let cleaned = self.clean_library().await?;
                    let mut outcome = cleaned;
                    outcome.added = self.process(provider, &ctx, &lists, named, now, progress).await?;
                    return Ok(outcome);
                }
            }
        }
        Ok(Outcome {
            added: self.process(provider, &ctx, &lists, named, now, progress).await?,
            ..Outcome::default()
        })
    }

    /// `ProcessListItems`: the movies the lists named, less the excluded
    /// and the ones the library has, added the way their list asks.
    async fn process(
        &self,
        provider: &dyn MovieMetadataProvider,
        ctx: &MapContext,
        lists: &[Definition],
        named: Vec<(i64, Vec<i64>)>,
        now: DateTime<Utc>,
        progress: &(dyn Fn(String) + Send + Sync),
    ) -> anyhow::Result<Vec<i64>> {
        let (excluded, existing) = self
            .db
            .call(|conn| {
                let excluded: HashSet<i64> = movies::list_import_exclusions(conn)?
                    .iter()
                    .map(|e| e.tmdb_id)
                    .collect();
                Ok((excluded, movies::all_movie_tmdb_ids(conn)?))
            })
            .await?;
        let mut to_add: Vec<NewMovie> = Vec::new();
        for (list_id, metadata_ids) in named {
            let Some(list) = lists.iter().find(|l| l.id == list_id) else {
                continue;
            };
            if !list.enable_auto {
                continue;
            }
            for metadata_id in metadata_ids {
                let Some(row) = self
                    .db
                    .call(move |conn| movies::get_metadata(conn, metadata_id))
                    .await?
                else {
                    continue;
                };
                let (tmdb_id, title) = (row.tmdb_id, row.title.clone());
                if existing.contains(&tmdb_id) {
                    tracing::debug!("{tmdb_id} [{title}] Rejected, Movie Exists in DB");
                    continue;
                }
                if excluded.contains(&tmdb_id) {
                    tracing::debug!("{tmdb_id} [{title}] Rejected due to list exclusion");
                    continue;
                }
                if to_add.iter().any(|m| m.tmdb_id == tmdb_id) {
                    continue;
                }
                let monitored = !list.monitor.eq_ignore_ascii_case("none");
                to_add.push(NewMovie {
                    tmdb_id,
                    title: Some(title),
                    path: None,
                    root_folder_path: Some(list.root_folder_path.clone()),
                    quality_profile_id: list.quality_profile_id,
                    monitored,
                    minimum_availability: list.minimum_availability,
                    tags: list.tags.clone(),
                    add_options: Some(json!({
                        "searchForMovie": monitored && list.search_on_add,
                        "monitor": list.monitor,
                        "addMethod": "list",
                    })),
                });
            }
        }
        if to_add.is_empty() {
            return Ok(Vec::new());
        }
        progress(format!(
            "Adding {} movies from your auto enabled lists to library",
            to_add.len()
        ));
        // `AddMovieService.AddMovies(movies, ignoreErrors: true)`.
        let added = match library::add_many(&self.db, provider, ctx, to_add, true, true).await {
            Ok(added) => added,
            Err(WriteError::Other(e)) => return Err(e),
            Err(_) => Vec::new(),
        };
        let _ = now;
        Ok(added.iter().map(|a| a.movie.id).collect())
    }

    /// `CleanLibrary`: the movies no enabled list names are logged,
    /// unmonitored or removed, as the setting says.
    pub async fn clean_library(&self) -> anyhow::Result<Outcome> {
        let enabled: Vec<i64> = self
            .definitions()
            .await?
            .iter()
            .filter(|l| l.enabled)
            .map(|l| l.id)
            .collect();
        self.db
            .call(move |conn| {
                let level =
                    SyncLevel::parse(&store::config::config(conn, "listsynclevel")?.unwrap_or_default());
                if level == SyncLevel::Disabled {
                    return Ok(Outcome::default());
                }
                let listed = movies::list_movies_for(conn, &enabled)?;
                let mut outcome = Outcome::default();
                let mut to_remove = Vec::new();
                for mut movie in movies::list_movies(conn)? {
                    let named = listed.iter().any(|l| {
                        let m = &l.metadata;
                        m.tmdb_id == movie.metadata.tmdb_id
                            || match (&m.imdb_id, &movie.metadata.imdb_id) {
                                (Some(a), Some(b)) => !a.trim().is_empty() && a == b,
                                _ => false,
                            }
                    });
                    if named {
                        continue;
                    }
                    let title = movie.metadata.title.clone();
                    match level {
                        SyncLevel::LogOnly => tracing::info!(
                            "{title} was in your library, but not found in your lists --> You might want to unmonitor or remove it"
                        ),
                        SyncLevel::KeepAndUnmonitor if movie.monitored => {
                            tracing::info!(
                                "{title} was in your library, but not found in your lists --> Keeping in library but Unmonitoring it"
                            );
                            movie.monitored = false;
                            movies::update_movie(conn, &movie)?;
                            outcome.updated.push(movie.id);
                        }
                        SyncLevel::RemoveAndKeep | SyncLevel::RemoveAndDelete => {
                            let files = level == SyncLevel::RemoveAndDelete;
                            tracing::info!(
                                "{title} was in your library, but not found in your lists --> Removing from library{}",
                                if files { " and deleting files" } else { " (keeping files)" }
                            );
                            to_remove.push(movie.id);
                        }
                        _ => {}
                    }
                }
                if !to_remove.is_empty() {
                    // `MovieService.DeleteMovie`, as the API's own delete
                    // does it: the rows, and the collections left empty.
                    if let Ok(deleted) = library::delete(conn, &to_remove, false)? {
                        outcome.removed = Some((deleted, level == SyncLevel::RemoveAndDelete));
                    }
                }
                Ok(outcome)
            })
            .await
    }
}

/// `IMDbListRequestGenerator` and `IMDbListParser`: the TMDB ids the list
/// names. The `ls12345678` lists the original dropped raise its message.
pub async fn fetch_items(
    provider: &dyn MovieMetadataProvider,
    ctx: &MapContext,
    settings: &Settings,
) -> Result<Vec<i64>, FetchFailure> {
    if settings.list_id.to_lowercase().starts_with("ls") {
        return Err(FetchFailure {
            message: "IMDb lists of the form 'ls12345678' are no longer supported. Feel free to remove this list after you review your Clean Library Level.".into(),
            connection: false,
        });
    }
    tracing::info!("IMDb List {}: Importing movies", settings.list_id);
    let route = format!("list/imdb/{}", settings.list_id);
    match provider.list(&route, ctx).await {
        Ok(items) => Ok(items.into_iter().map(|i| i.metadata.tmdb_id).collect()),
        // `HttpImportListBase.FetchReleases`: only a host that does not
        // resolve or connect is a connection failure; an error status, a
        // timeout or an answer that does not parse is the list's own.
        Err(MovieMetadataError::Unreachable(message)) => Err(FetchFailure {
            message,
            connection: true,
        }),
        Err(e) => Err(FetchFailure {
            message: e.to_string(),
            connection: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider that fails a list request the way it is told to and
    /// counts the movies it is asked for.
    struct Failing {
        error: fn() -> MovieMetadataError,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl MovieMetadataProvider for Failing {
        fn movie_info<'a>(
            &'a self,
            tmdb_id: i64,
            _: &'a MapContext,
        ) -> BoxFuture<'a, Result<MovieInfo, MovieMetadataError>> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { Err(MovieMetadataError::MovieNotFound(tmdb_id.to_string())) })
        }
        fn movie_by_imdb_id<'a>(
            &'a self,
            _: &'a str,
            _: &'a MapContext,
        ) -> BoxFuture<'a, Result<Option<MovieInfo>, MovieMetadataError>> {
            Box::pin(async { Ok(None) })
        }
        fn collection_info<'a>(
            &'a self,
            tmdb_id: i64,
            _: &'a MapContext,
        ) -> BoxFuture<'a, Result<CollectionInfo, MovieMetadataError>> {
            Box::pin(async move { Err(MovieMetadataError::MovieNotFound(tmdb_id.to_string())) })
        }
        fn search<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: &'a MapContext,
        ) -> BoxFuture<'a, Result<Vec<MovieInfo>, MovieMetadataError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn changed_movies(
            &self,
            _: DateTime<Utc>,
        ) -> BoxFuture<'_, Result<std::collections::HashSet<i64>, MovieMetadataError>> {
            Box::pin(async { Ok(std::collections::HashSet::new()) })
        }
        fn list<'a>(
            &'a self,
            _: &'a str,
            _: &'a MapContext,
        ) -> BoxFuture<'a, Result<Vec<MovieInfo>, MovieMetadataError>> {
            let error = (self.error)();
            Box::pin(async move { Err(error) })
        }
    }

    fn failing(error: fn() -> MovieMetadataError) -> Failing {
        Failing {
            error,
            asked: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    #[tokio::test]
    async fn only_a_host_that_cannot_be_reached_is_a_connection_failure() {
        let ctx = MapContext::new(Utc::now(), "US");
        let settings = Settings {
            list_id: "ur0000001".into(),
        };
        // `RecordConnectionFailure`: the back-off does not escalate.
        let unreachable = failing(|| MovieMetadataError::Unreachable("no such host".into()));
        let failure = fetch_items(&unreachable, &ctx, &settings).await.err().unwrap();
        assert!(failure.connection);
        // `RecordFailure`: an error status and an answer that does not
        // parse are the list's own.
        for error in [
            (|| MovieMetadataError::Unavailable("[NotFound]".into())) as fn() -> MovieMetadataError,
            || MovieMetadataError::Invalid("not JSON".into()),
        ] {
            let failure = fetch_items(&failing(error), &ctx, &settings).await.err().unwrap();
            assert!(!failure.connection, "{}", failure.message);
        }
    }

    #[tokio::test]
    async fn an_answer_that_failed_is_asked_for_again() {
        let ctx = MapContext::new(Utc::now(), "US");
        let inner = failing(|| MovieMetadataError::Invalid(String::new()));
        let remembering = Remembering::new(&inner);
        // A failure is not remembered: the movie is asked for again.
        assert!(remembering.movie_info(603, &ctx).await.is_err());
        assert!(remembering.movie_info(603, &ctx).await.is_err());
        assert_eq!(inner.asked.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// `FetchSingleList`: a list whose settings break their rules is not
    /// asked, and no failure is held against it.
    #[tokio::test]
    async fn a_single_list_with_invalid_settings_is_skipped() {
        let db = Db::open_in_memory_for(crate::Personality::Radarr).unwrap();
        db.call(|conn| {
            store::providers::insert_provider(
                conn,
                &Provider {
                    kind: KIND,
                    id: 1,
                    name: "IMDb".into(),
                    implementation: IMPLEMENTATION.into(),
                    config_contract: "IMDbListSettings".into(),
                    settings: json!({"listId": ""}),
                    tags: Vec::new(),
                    attributes: json!({"enabled": true, "enableAuto": true}),
                },
            )
        })
        .await
        .unwrap();
        let lists = MovieImportLists::new(
            db.clone(),
            crate::http::shared().clone(),
            Upstreams::mock("http://unarr.invalid"),
        );
        let provider = failing(|| MovieMetadataError::Invalid("asked".into()));
        let outcome = lists.sync(&provider, Some(1), Utc::now(), &|_| {}).await.unwrap();
        assert!(outcome.added.is_empty() && outcome.updated.is_empty() && outcome.removed.is_none());
        let statuses = db
            .call(|conn| store::provider_status::provider_statuses(conn, KIND))
            .await
            .unwrap();
        assert!(statuses.is_empty(), "{statuses:?}");
    }

    #[test]
    fn the_list_id_is_one_of_three_shapes() {
        let valid = |id: &str| Settings { list_id: id.into() }.validate().is_empty();
        assert!(valid("ur12345678") && valid("top250") && valid("popular"));
        assert!(!valid("") && !valid("ls12345678") && !valid("ur") && !valid("nope"));
    }
}
