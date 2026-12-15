//! `GET /movie`'s answer kept ready: the JSON of every movie, built once
//! and built again only for the movies whose rows were written since.
//!
//! At 2,000 movies the answer is 8 MB of JSON, and the original reads the
//! whole library and encodes it at every call (issue #10, section 4). Here
//! the database thread tells a [`Watcher`] the rows each call writes; the
//! next answer reads again only the movies those rows belong to, and the
//! rest of the answer is the bytes it was.
//!
//! What a movie's JSON is made of, and what a write to it rebuilds:
//!
//! - its row in `movies` (path, profile, monitoring, tags, file id, the
//!   last search), its `movie_metadata` row (titles, dates, images,
//!   ratings, genres, the collection) and its file in `movie_files`
//!   (statistics, media info, quality): that movie;
//! - `alternative_titles` and `movie_translations` (rows whose movie a
//!   deleted row no longer tells), `quality_profiles` (the file's cutoff),
//!   `custom_formats`, `root_folders` (`rootFolderPath`): every movie;
//! - `config`: every movie when the metadata language or the availability
//!   delay it holds changed, none otherwise;
//! - the URL base of the host settings (the covers' addresses): every
//!   movie;
//! - the clock: `isAvailable` turns when the release date and the delay
//!   are past, so a movie not yet available is built again from that
//!   moment; a movie added less than a day ago shows its covers' cache
//!   breakers as their files appear (`cover_exists`), so it is built at
//!   every answer until the day is over. A clock set back (the tests')
//!   builds everything.
//!
//! A write the update hook cannot tell (`Changes::all`), or more rows than
//! are worth reading one by one, builds everything. The answer is the same
//! bytes `Json` of the movies would be: each movie's JSON is
//! `serde_json`'s, the list `[` and `]` around them joined by commas.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use unarr_core::db::{Changes, Watcher};
use unarr_core::movies::availability;
use unarr_core::movies::model::{Movie, MovieStatus};
use unarr_core::movies::notifications::COVER_EXISTS_CHECK_WINDOW_DAYS;
use unarr_core::movies::store as movies;

use super::movies::{library_of, library_resources, Library};
use super::resources::{ContextReader, Covers, MovieContext};
use crate::state::AppState;

/// The tables a movie's JSON reads.
pub const TABLES: &[&str] = &[
    "movies",
    "movie_metadata",
    "movie_files",
    "alternative_titles",
    "movie_translations",
    "quality_profiles",
    "custom_formats",
    "root_folders",
    "config",
];

/// Written, these build every movie again.
const EVERY_MOVIE: &[&str] = &[
    "alternative_titles",
    "movie_translations",
    "quality_profiles",
    "custom_formats",
    "root_folders",
];

/// More movies to read again than this, and the whole library is read:
/// one query instead of one a movie.
const ONE_BY_ONE: usize = 200;

/// The cache, made on the first `GET /movie`.
pub struct MovieIndex {
    watcher: Arc<Watcher>,
    ready: Arc<tokio::sync::Mutex<Option<Ready>>>,
}

/// One movie's place in the answer.
#[derive(Debug, Clone)]
struct Entry {
    id: i64,
    metadata_id: i64,
    /// The file the movie names, there or not: a file written later
    /// without the movie's row is found by it.
    file_id: i64,
    /// Its JSON in [`Ready::body`].
    range: Range<usize>,
    /// Built again from this moment on; never when none.
    until: Option<DateTime<Utc>>,
}

/// The answer as it stands, and what it was built with.
struct Ready {
    body: Bytes,
    /// In id order, as the answer.
    entries: Arc<[Entry]>,
    url_base: String,
    settings: Settings,
    /// The latest moment an answer was built for.
    now: DateTime<Utc>,
}

/// What of `config` the movies show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Settings {
    language: i64,
    availability_delay: i64,
}

impl Settings {
    fn read(conn: &rusqlite::Connection) -> anyhow::Result<Settings> {
        let config = |key: &str, default: i64| -> anyhow::Result<i64> {
            Ok(unarr_core::store::config::config(conn, key)?
                .and_then(|v| v.parse().ok())
                .unwrap_or(default))
        };
        Ok(Settings {
            language: config("movieinfolanguage", 1)?,
            availability_delay: config("availabilitydelay", 0)?,
        })
    }
}

/// What the database call read for an answer.
enum Read {
    /// Nothing written that the answer shows.
    Unchanged,
    /// The whole library.
    Whole {
        ctx: MovieContext,
        library: Library,
        settings: Settings,
    },
    /// These movies again (`ids`); those of them still in the library in
    /// `library`.
    Part {
        ctx: MovieContext,
        library: Library,
        ids: HashSet<i64>,
    },
}

/// What the answer before this one was built with, for the call to tell
/// what must be read again.
struct Basis {
    entries: Arc<[Entry]>,
    settings: Settings,
}

impl MovieIndex {
    pub fn new(state: &AppState) -> MovieIndex {
        MovieIndex {
            watcher: state.db().watch(TABLES),
            ready: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }
}

/// `GET /movie` with the local covers, the whole library: the answer's
/// bytes.
pub async fn answer(state: &AppState) -> anyhow::Result<Bytes> {
    let index = state.movie_index();
    let ready = index.ready.clone();
    let watcher = index.watcher.clone();
    let state = state.clone();
    // Not cancelled with the request: the changes taken from the watcher
    // must reach the answer, or a later one would miss them.
    tokio::spawn(async move {
        let mut ready = ready.lock_owned().await;
        match update(&state, &watcher, &mut ready).await {
            Ok(body) => Ok(body),
            Err(e) => {
                // What was taken is lost with the error: start again.
                *ready = None;
                Err(e)
            }
        }
    })
    .await?
}

async fn update(
    state: &AppState,
    watcher: &Arc<Watcher>,
    ready: &mut Option<Ready>,
) -> anyhow::Result<Bytes> {
    let reader = ContextReader::of(state);
    let now = reader.now();
    let url_base = state.settings().url_base.clone();
    // What only this side knows builds everything: the clock set back,
    // another URL base.
    let basis = ready
        .as_ref()
        .filter(|r| now >= r.now && r.url_base == url_base)
        .map(|r| Basis {
            entries: r.entries.clone(),
            settings: r.settings,
        });
    let watcher = watcher.clone();
    let read = state
        .db()
        .call(move |conn| read(conn, &reader, &watcher.take(), basis, now))
        .await?;
    let previous = ready.take();
    let built = match (read, previous) {
        (Read::Unchanged, Some(mut previous)) => {
            previous.now = now;
            previous
        }
        (Read::Unchanged, None) => anyhow::bail!("the movie index has nothing to keep"),
        (
            Read::Whole {
                ctx,
                library,
                settings,
            },
            _,
        ) => crate::blocking::run(move || whole(&ctx, &library, settings, url_base, now)).await?,
        (Read::Part { ctx, library, ids }, Some(previous)) => {
            crate::blocking::run(move || part(previous, &ctx, &library, &ids, now)).await?
        }
        (Read::Part { .. }, None) => anyhow::bail!("the movie index read a part of nothing"),
    };
    let body = built.body.clone();
    *ready = Some(built);
    Ok(body)
}

/// On the database thread: what the answer must read again.
fn read(
    conn: &rusqlite::Connection,
    reader: &ContextReader,
    changes: &Changes,
    basis: Option<Basis>,
    now: DateTime<Utc>,
) -> anyhow::Result<Read> {
    let whole = |conn: &rusqlite::Connection| -> anyhow::Result<Read> {
        Ok(Read::Whole {
            ctx: reader.read_all(conn)?,
            library: library_of(conn, movies::list_movies(conn)?, true)?,
            settings: Settings::read(conn)?,
        })
    };
    let Some(basis) = basis else {
        return whole(conn);
    };
    if changes.all || EVERY_MOVIE.iter().any(|t| changes.touches(t)) {
        return whole(conn);
    }
    if changes.touches("config") && Settings::read(conn)? != basis.settings {
        return whole(conn);
    }
    let mut ids: HashSet<i64> = changes.of("movies").collect();
    let metadata: HashSet<i64> = changes.of("movie_metadata").collect();
    let files: HashSet<i64> = changes.of("movie_files").collect();
    for e in basis.entries.iter() {
        let expired = e.until.is_some_and(|until| now >= until);
        if expired || metadata.contains(&e.metadata_id) || (e.file_id > 0 && files.contains(&e.file_id)) {
            ids.insert(e.id);
        }
    }
    // A metadata row written before its movie's row (an add) is found by
    // the movie's row; one with no movie is in no answer.
    if ids.is_empty() {
        return Ok(Read::Unchanged);
    }
    if ids.len() > ONE_BY_ONE {
        return whole(conn);
    }
    let mut wanted: Vec<i64> = ids.iter().copied().collect();
    wanted.sort_unstable();
    let mut found = Vec::with_capacity(wanted.len());
    for id in wanted {
        found.extend(movies::get_movie(conn, id)?);
    }
    let ctx = reader.read_for(conn, &found)?;
    Ok(Read::Part {
        ctx,
        library: library_of(conn, found, false)?,
        ids,
    })
}

/// Until when a movie's JSON built at `now` stays what it would be built
/// as: see the module's notes on the clock.
fn until(movie: &Movie, ctx: &MovieContext, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let window = chrono::Duration::days(COVER_EXISTS_CHECK_WINDOW_DAYS);
    if movie.added.is_some_and(|added| added > now - window) {
        // Its covers are looked for on disk at every answer.
        return Some(now);
    }
    match movie.minimum_availability {
        MovieStatus::InCinemas | MovieStatus::Released => availability::release_date(movie)
            .map(|date| date + chrono::Duration::days(ctx.availability_delay))
            .filter(|available| now < *available),
        MovieStatus::Tba | MovieStatus::Announced | MovieStatus::Deleted => None,
    }
}

/// Each movie's JSON with its entry, in the library's order.
fn build(ctx: &MovieContext, library: &Library, now: DateTime<Utc>) -> Vec<(Vec<u8>, Entry)> {
    library_resources(ctx, library, Covers::Local)
        .into_iter()
        .zip(&library.movies)
        .map(|(value, movie)| {
            let json = serde_json::to_vec(&value).expect("a JSON value serialises");
            let entry = Entry {
                id: movie.id,
                metadata_id: movie.metadata.id,
                file_id: movie.movie_file_id,
                range: 0..0,
                until: until(movie, ctx, now),
            };
            (json, entry)
        })
        .collect()
}

/// The answer of these pieces, in order: `[a,b,…]`.
fn assemble<'a>(pieces: impl Iterator<Item = (&'a [u8], Entry)>, capacity: usize) -> (Bytes, Vec<Entry>) {
    let mut body = Vec::with_capacity(capacity + 2);
    let mut entries = Vec::new();
    body.push(b'[');
    for (json, mut entry) in pieces {
        if !entries.is_empty() {
            body.push(b',');
        }
        let start = body.len();
        body.extend_from_slice(json);
        entry.range = start..body.len();
        entries.push(entry);
    }
    body.push(b']');
    (Bytes::from(body), entries)
}

fn whole(
    ctx: &MovieContext,
    library: &Library,
    settings: Settings,
    url_base: String,
    now: DateTime<Utc>,
) -> Ready {
    let built = build(ctx, library, now);
    let capacity = built.iter().map(|(json, _)| json.len() + 1).sum();
    let (body, entries) = assemble(
        built.iter().map(|(json, e)| (json.as_slice(), e.clone())),
        capacity,
    );
    Ready {
        body,
        entries: entries.into(),
        url_base,
        settings,
        now,
    }
}

/// The answer before, with `ids` read again: built anew where still in the
/// library, gone where not, the rest as it was.
fn part(
    previous: Ready,
    ctx: &MovieContext,
    library: &Library,
    ids: &HashSet<i64>,
    now: DateTime<Utc>,
) -> Ready {
    let built = build(ctx, library, now);
    let mut fresh = built.iter().peekable();
    let mut kept = previous
        .entries
        .iter()
        .filter(|e| !ids.contains(&e.id))
        .peekable();
    // Both in id order: merged.
    let mut pieces: Vec<(&[u8], Entry)> = Vec::with_capacity(previous.entries.len() + library.movies.len());
    loop {
        let take_fresh = match (kept.peek(), fresh.peek()) {
            (None, None) => break,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (Some(k), Some((_, f))) => f.id < k.id,
        };
        if take_fresh {
            let (json, entry) = fresh.next().expect("peeked");
            pieces.push((json.as_slice(), entry.clone()));
        } else {
            let entry = kept.next().expect("peeked");
            pieces.push((&previous.body[entry.range.clone()], entry.clone()));
        }
    }
    let capacity = pieces.iter().map(|(json, _)| json.len() + 1).sum();
    let (body, entries) = assemble(pieces.into_iter(), capacity);
    Ready {
        body,
        entries: entries.into(),
        url_base: previous.url_base,
        settings: previous.settings,
        now,
    }
}
