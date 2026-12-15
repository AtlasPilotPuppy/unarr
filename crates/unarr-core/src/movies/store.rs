//! Persistence of the movie side. Plain functions over a `rusqlite`
//! connection, as `crate::store` is for the series side.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rusqlite::{named_params, params, Connection, Row};

use super::model::*;
use crate::model::Protocol;
use crate::store::paging::Paging;
use crate::store::{from_json, parse_enum, parse_ts, parse_ts_required, quality_from_row, to_json, ts};

// --- metadata and movies

pub fn insert_metadata(conn: &Connection, m: &MovieMetadata) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO movie_metadata (id, tmdb_id, imdb_id, title, sort_title, clean_title, original_title,
            clean_original_title, original_language_id, status, overview, images, genres, keywords, ratings,
            recommendations, runtime, in_cinemas, physical_release, digital_release, year, secondary_year,
            certification, youtube_trailer_id, studio, website, popularity, collection_tmdb_id,
            collection_title, last_info_sync)
         VALUES (:id, :tmdb_id, :imdb_id, :title, :sort_title, :clean_title, :original_title,
            :clean_original_title, :original_language_id, :status, :overview, :images, :genres, :keywords,
            :ratings, :recommendations, :runtime, :in_cinemas, :physical_release, :digital_release, :year,
            :secondary_year, :certification, :youtube_trailer_id, :studio, :website, :popularity,
            :collection_tmdb_id, :collection_title, :last_info_sync)",
        named_params! {
            ":id": m.id, ":tmdb_id": m.tmdb_id, ":imdb_id": m.imdb_id, ":title": m.title,
            ":sort_title": m.sort_title, ":clean_title": m.clean_title, ":original_title": m.original_title,
            ":clean_original_title": m.clean_original_title, ":original_language_id": m.original_language_id,
            ":status": m.status.as_str(), ":overview": m.overview, ":images": to_json(&m.images)?,
            ":genres": to_json(&m.genres)?, ":keywords": to_json(&m.keywords)?, ":ratings": to_json(&m.ratings)?,
            ":recommendations": to_json(&m.recommendations)?, ":runtime": m.runtime,
            ":in_cinemas": ts(m.in_cinemas), ":physical_release": ts(m.physical_release),
            ":digital_release": ts(m.digital_release), ":year": m.year, ":secondary_year": m.secondary_year,
            ":certification": m.certification, ":youtube_trailer_id": m.youtube_trailer_id,
            ":studio": m.studio, ":website": m.website, ":popularity": m.popularity,
            ":collection_tmdb_id": m.collection_tmdb_id, ":collection_title": m.collection_title,
            ":last_info_sync": ts(m.last_info_sync),
        },
    )?;
    Ok(())
}

/// The metadata columns as selected by [`METADATA_COLUMNS`], prefixed `md_`.
const METADATA_COLUMNS: &str = "md.id AS md_id, md.tmdb_id AS md_tmdb_id, md.imdb_id AS md_imdb_id,
    md.title AS md_title, md.sort_title AS md_sort_title, md.clean_title AS md_clean_title,
    md.original_title AS md_original_title, md.clean_original_title AS md_clean_original_title,
    md.original_language_id AS md_original_language_id, md.status AS md_status, md.overview AS md_overview,
    md.images AS md_images, md.genres AS md_genres, md.keywords AS md_keywords, md.ratings AS md_ratings,
    md.recommendations AS md_recommendations, md.runtime AS md_runtime, md.in_cinemas AS md_in_cinemas,
    md.physical_release AS md_physical_release, md.digital_release AS md_digital_release, md.year AS md_year,
    md.secondary_year AS md_secondary_year, md.certification AS md_certification,
    md.youtube_trailer_id AS md_youtube_trailer_id, md.studio AS md_studio, md.website AS md_website,
    md.popularity AS md_popularity, md.collection_tmdb_id AS md_collection_tmdb_id,
    md.collection_title AS md_collection_title, md.last_info_sync AS md_last_info_sync";

/// Where each column the decoders read is, found once a statement:
/// `Row::get` by name compares the name with every column's, at every
/// row and for each column (a third of `GET /collection`'s time at 2,000
/// movies). The movie columns are absent from a metadata query.
struct Columns {
    md_id: usize,
    md_tmdb_id: usize,
    md_imdb_id: usize,
    md_title: usize,
    md_sort_title: usize,
    md_clean_title: usize,
    md_original_title: usize,
    md_clean_original_title: usize,
    md_original_language_id: usize,
    md_status: usize,
    md_overview: usize,
    md_images: usize,
    md_genres: usize,
    md_keywords: usize,
    md_ratings: usize,
    md_recommendations: usize,
    md_runtime: usize,
    md_in_cinemas: usize,
    md_physical_release: usize,
    md_digital_release: usize,
    md_year: usize,
    md_secondary_year: usize,
    md_certification: usize,
    md_youtube_trailer_id: usize,
    md_studio: usize,
    md_website: usize,
    md_popularity: usize,
    md_collection_tmdb_id: usize,
    md_collection_title: usize,
    md_last_info_sync: usize,
    id: usize,
    path: usize,
    monitored: usize,
    quality_profile_id: usize,
    minimum_availability: usize,
    movie_file_id: usize,
    tags: usize,
    added: usize,
    last_search_time: usize,
    add_options: usize,
}

impl Columns {
    fn of(stmt: &rusqlite::Statement<'_>) -> anyhow::Result<Columns> {
        // A column a query does not select is never read by its decoder.
        let at = |name: &str| -> anyhow::Result<usize> { Ok(stmt.column_index(name).unwrap_or(usize::MAX)) };
        Ok(Columns {
            md_id: at("md_id")?,
            md_tmdb_id: at("md_tmdb_id")?,
            md_imdb_id: at("md_imdb_id")?,
            md_title: at("md_title")?,
            md_sort_title: at("md_sort_title")?,
            md_clean_title: at("md_clean_title")?,
            md_original_title: at("md_original_title")?,
            md_clean_original_title: at("md_clean_original_title")?,
            md_original_language_id: at("md_original_language_id")?,
            md_status: at("md_status")?,
            md_overview: at("md_overview")?,
            md_images: at("md_images")?,
            md_genres: at("md_genres")?,
            md_keywords: at("md_keywords")?,
            md_ratings: at("md_ratings")?,
            md_recommendations: at("md_recommendations")?,
            md_runtime: at("md_runtime")?,
            md_in_cinemas: at("md_in_cinemas")?,
            md_physical_release: at("md_physical_release")?,
            md_digital_release: at("md_digital_release")?,
            md_year: at("md_year")?,
            md_secondary_year: at("md_secondary_year")?,
            md_certification: at("md_certification")?,
            md_youtube_trailer_id: at("md_youtube_trailer_id")?,
            md_studio: at("md_studio")?,
            md_website: at("md_website")?,
            md_popularity: at("md_popularity")?,
            md_collection_tmdb_id: at("md_collection_tmdb_id")?,
            md_collection_title: at("md_collection_title")?,
            md_last_info_sync: at("md_last_info_sync")?,
            id: at("id")?,
            path: at("path")?,
            monitored: at("monitored")?,
            quality_profile_id: at("quality_profile_id")?,
            minimum_availability: at("minimum_availability")?,
            movie_file_id: at("movie_file_id")?,
            tags: at("tags")?,
            added: at("added")?,
            last_search_time: at("last_search_time")?,
            add_options: at("add_options")?,
        })
    }
}

fn metadata_from_row(row: &Row, c: &Columns) -> anyhow::Result<MovieMetadata> {
    Ok(MovieMetadata {
        id: row.get(c.md_id)?,
        tmdb_id: row.get(c.md_tmdb_id)?,
        imdb_id: row.get(c.md_imdb_id)?,
        title: row.get(c.md_title)?,
        sort_title: row.get(c.md_sort_title)?,
        clean_title: row.get(c.md_clean_title)?,
        original_title: row.get(c.md_original_title)?,
        clean_original_title: row.get(c.md_clean_original_title)?,
        original_language_id: row.get(c.md_original_language_id)?,
        status: parse_enum!(MovieStatus, row.get(c.md_status)?)?,
        overview: row.get(c.md_overview)?,
        images: from_json(row.get(c.md_images)?)?,
        genres: from_json(row.get(c.md_genres)?)?,
        keywords: from_json(row.get(c.md_keywords)?)?,
        ratings: from_json(row.get(c.md_ratings)?)?,
        recommendations: from_json(row.get(c.md_recommendations)?)?,
        runtime: row.get(c.md_runtime)?,
        in_cinemas: parse_ts(row.get(c.md_in_cinemas)?)?,
        physical_release: parse_ts(row.get(c.md_physical_release)?)?,
        digital_release: parse_ts(row.get(c.md_digital_release)?)?,
        year: row.get(c.md_year)?,
        secondary_year: row.get(c.md_secondary_year)?,
        certification: row.get(c.md_certification)?,
        youtube_trailer_id: row.get(c.md_youtube_trailer_id)?,
        studio: row.get(c.md_studio)?,
        website: row.get(c.md_website)?,
        popularity: row.get(c.md_popularity)?,
        collection_tmdb_id: row.get(c.md_collection_tmdb_id)?,
        collection_title: row.get(c.md_collection_title)?,
        last_info_sync: parse_ts(row.get(c.md_last_info_sync)?)?,
    })
}

/// Metadata rows by a filter over `md`, in id order.
fn query_metadata(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<MovieMetadata>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {METADATA_COLUMNS} FROM movie_metadata md WHERE {filter} ORDER BY md.id"
    ))?;
    let c = Columns::of(&stmt)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(metadata_from_row(row, &c)?);
    }
    Ok(out)
}

/// The metadata of every movie a collection names, in the library or not.
pub fn metadata_by_collection(
    conn: &Connection,
    collection_tmdb_id: i64,
) -> anyhow::Result<Vec<MovieMetadata>> {
    query_metadata(conn, "md.collection_tmdb_id = ?1", &[&collection_tmdb_id])
}

/// The metadata rows of every collection at once.
pub fn metadata_in_collections(conn: &Connection) -> anyhow::Result<Vec<MovieMetadata>> {
    query_metadata(conn, "md.collection_tmdb_id > 0", &[])
}

pub fn insert_movie(conn: &Connection, m: &Movie) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO movies (id, movie_metadata_id, path, monitored, quality_profile_id, minimum_availability,
            movie_file_id, tags, added, add_options, last_search_time)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            m.id,
            m.metadata.id,
            m.path,
            m.monitored,
            m.quality_profile_id,
            m.minimum_availability.as_str(),
            m.movie_file_id,
            to_json(&m.tags)?,
            ts(m.added),
            m.add_options.as_ref().map(to_json).transpose()?,
            ts(m.last_search_time),
        ],
    )?;
    Ok(())
}

fn movie_from_row(row: &Row, c: &Columns) -> anyhow::Result<Movie> {
    Ok(Movie {
        id: row.get(c.id)?,
        metadata: metadata_from_row(row, c)?,
        path: row.get(c.path)?,
        monitored: row.get(c.monitored)?,
        quality_profile_id: row.get(c.quality_profile_id)?,
        minimum_availability: parse_enum!(MovieStatus, row.get(c.minimum_availability)?)?,
        movie_file_id: row.get(c.movie_file_id)?,
        tags: from_json(row.get(c.tags)?)?,
        added: parse_ts(row.get(c.added)?)?,
        add_options: row
            .get::<_, Option<String>>(c.add_options)?
            .map(|s| serde_json::from_str(&s))
            .transpose()?,
        last_search_time: parse_ts(row.get(c.last_search_time)?)?,
    })
}

fn query_movies(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<Movie>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT m.*, {METADATA_COLUMNS} FROM movies m JOIN movie_metadata md ON md.id = m.movie_metadata_id
         WHERE {filter} ORDER BY m.id"
    ))?;
    let c = Columns::of(&stmt)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(movie_from_row(row, &c)?);
    }
    Ok(out)
}

/// Every movie of the library, in id order.
pub fn list_movies(conn: &Connection) -> anyhow::Result<Vec<Movie>> {
    query_movies(conn, "1 = 1", &[])
}

/// `MovieRepository.MoviesBetweenDates`: the movies with a cinema,
/// physical or digital release in `[start, end]`, in id order, only the
/// monitored ones unless `include_unmonitored`. The dates are stored in
/// one spelling (`format_utc`), so the text comparison is the time order,
/// as for `episodes_between`.
pub fn movies_released_between(
    conn: &Connection,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    include_unmonitored: bool,
) -> anyhow::Result<Vec<Movie>> {
    let (start, end) = (crate::time::sql_bound(start), crate::time::sql_bound(end));
    let monitored = if include_unmonitored {
        ""
    } else {
        " AND m.monitored = 1"
    };
    query_movies(
        conn,
        &format!(
            "((md.in_cinemas >= ?1 AND md.in_cinemas <= ?2)
              OR (md.physical_release >= ?1 AND md.physical_release <= ?2)
              OR (md.digital_release >= ?1 AND md.digital_release <= ?2)){monitored}"
        ),
        &[&start, &end],
    )
}

/// What the wanted lists filter and sort on, read without the rest of a
/// movie (the metadata's JSON columns, the file's media info).
#[derive(Debug, Clone, PartialEq)]
pub struct WantedRow {
    pub id: i64,
    pub quality_profile_id: i64,
    /// The quality of the movie's file, when the file it names exists.
    pub file_quality_id: Option<i64>,
    pub year: i64,
    pub sort_title: Option<String>,
    pub in_cinemas: Option<DateTime<Utc>>,
    pub digital_release: Option<DateTime<Utc>>,
    pub physical_release: Option<DateTime<Utc>>,
    pub added: Option<DateTime<Utc>>,
    pub last_search_time: Option<DateTime<Utc>>,
}

/// The candidates of the wanted lists, monitored or not as asked, in id
/// order: without `with_file`, those of `GET /wanted/missing` (no file and
/// a year); with it, those of `GET /wanted/cutoff` (a file that exists),
/// whose cutoff the caller checks against the profiles.
pub fn wanted_rows(conn: &Connection, monitored: bool, with_file: bool) -> anyhow::Result<Vec<WantedRow>> {
    let filter = if with_file {
        "mf.id IS NOT NULL"
    } else {
        "m.movie_file_id = 0 AND md.year > 0"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id, m.quality_profile_id, mf.quality_id, md.year, md.sort_title, md.in_cinemas,
                md.digital_release, md.physical_release, m.added, m.last_search_time
         FROM movies m JOIN movie_metadata md ON md.id = m.movie_metadata_id
         LEFT JOIN movie_files mf ON mf.id = m.movie_file_id
         WHERE m.monitored = ?1 AND {filter} ORDER BY m.id"
    ))?;
    let mut rows = stmt.query([monitored])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(WantedRow {
            id: r.get(0)?,
            quality_profile_id: r.get(1)?,
            file_quality_id: r.get(2)?,
            year: r.get(3)?,
            sort_title: r.get(4)?,
            in_cinemas: parse_ts(r.get(5)?)?,
            digital_release: parse_ts(r.get(6)?)?,
            physical_release: parse_ts(r.get(7)?)?,
            added: parse_ts(r.get(8)?)?,
            last_search_time: parse_ts(r.get(9)?)?,
        });
    }
    Ok(out)
}

pub fn get_movie(conn: &Connection, id: i64) -> anyhow::Result<Option<Movie>> {
    Ok(query_movies(conn, "m.id = ?1", &[&id])?.into_iter().next())
}

pub fn movies_by_tmdb_id(conn: &Connection, tmdb_id: i64) -> anyhow::Result<Vec<Movie>> {
    query_movies(conn, "md.tmdb_id = ?1", &[&tmdb_id])
}

/// The movie with this IMDb id (`tt` and at least seven digits).
pub fn movie_by_imdb_id(conn: &Connection, imdb_id: &str) -> anyhow::Result<Option<Movie>> {
    Ok(query_movies(conn, "md.imdb_id = ?1", &[&imdb_id])?
        .into_iter()
        .next())
}

/// `MovieRepository.FindByTitles`: the movies whose clean title or clean
/// original title is one of these, then those with such an alternative
/// title, then those with such a translation, each once, with the clean
/// alternative titles and translations they are known by.
pub fn movies_by_clean_titles(
    conn: &Connection,
    titles: &[String],
) -> anyhow::Result<Vec<crate::movies::decision::LibraryMovie>> {
    let titles = serde_json::to_string(titles)?;
    let wanted = "(SELECT value FROM json_each(?1))";
    let mut movies = Vec::new();
    for filter in [
        format!("md.clean_title IN {wanted} OR md.clean_original_title IN {wanted}"),
        format!("md.id IN (SELECT movie_metadata_id FROM alternative_titles WHERE clean_title IN {wanted})"),
        format!("md.id IN (SELECT movie_metadata_id FROM movie_translations WHERE clean_title IN {wanted})"),
    ] {
        for movie in query_movies(conn, &filter, &[&titles])? {
            if !movies.iter().any(|m: &Movie| m.id == movie.id) {
                movies.push(movie);
            }
        }
    }
    movies
        .into_iter()
        .map(|movie| library_movie(conn, movie))
        .collect()
}

/// A movie with the clean titles its metadata is also known by.
pub fn library_movie(
    conn: &Connection,
    movie: Movie,
) -> anyhow::Result<crate::movies::decision::LibraryMovie> {
    let clean_titles = |table: &str| -> anyhow::Result<Vec<String>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT clean_title FROM {table} WHERE movie_metadata_id = ?1 AND clean_title IS NOT NULL ORDER BY id"
        ))?;
        let rows = stmt.query_map([movie.metadata.id], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    Ok(crate::movies::decision::LibraryMovie {
        alternative_titles: clean_titles("alternative_titles")?,
        translations: clean_titles("movie_translations")?,
        movie,
    })
}

/// `(language id, title)` of the translations of a movie's metadata.
pub fn translation_titles(conn: &Connection, movie_metadata_id: i64) -> anyhow::Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT language_id, title FROM movie_translations
         WHERE movie_metadata_id = ?1 AND title IS NOT NULL ORDER BY id",
    )?;
    let rows = stmt.query_map([movie_metadata_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `UpdateLastSearchTime`.
pub fn set_last_search_time(conn: &Connection, movie_id: i64, at: DateTime<Utc>) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movies SET last_search_time = ?2 WHERE id = ?1",
        params![movie_id, ts(Some(at))],
    )?;
    Ok(())
}

/// When the oldest release waiting for a movie was published.
pub fn oldest_pending_release(conn: &Connection, movie_id: i64) -> anyhow::Result<Option<DateTime<Utc>>> {
    let mut stmt = conn.prepare("SELECT release FROM pending_releases WHERE movie_id = ?1")?;
    let rows = stmt.query_map([movie_id], |r| r.get::<_, String>(0))?;
    let mut oldest: Option<DateTime<Utc>> = None;
    for release in rows {
        let release: serde_json::Value = serde_json::from_str(&release?).unwrap_or_default();
        let published = release["publishDate"]
            .as_str()
            .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
            .map(|d| d.with_timezone(&Utc));
        if let Some(published) = published {
            oldest = Some(oldest.map_or(published, |o| o.min(published)));
        }
    }
    Ok(oldest)
}

/// The movies some release is waiting for.
pub fn pending_movie_ids(conn: &Connection) -> anyhow::Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT DISTINCT movie_id FROM pending_releases ORDER BY movie_id")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A row of `pending_releases` as the pending releases service reads it;
/// `additional_info` is the original's `{movieMatchType, releaseSource}`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRow {
    pub id: i64,
    pub movie_id: i64,
    pub title: String,
    pub added: DateTime<Utc>,
    pub release: String,
    pub reason: i64,
    pub additional_info: Option<String>,
}

fn pending_rows(
    conn: &Connection,
    filter: &str,
    args: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<PendingRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT p.id, p.movie_id, p.title, p.added, p.release, p.reason, p.additional_info
         FROM pending_releases p {filter} ORDER BY p.id"
    ))?;
    let mut rows = stmt.query(args)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(PendingRow {
            id: row.get(0)?,
            movie_id: row.get(1)?,
            title: row.get(2)?,
            added: parse_ts_required(row.get(3)?)?,
            release: row.get(4)?,
            reason: row.get(5)?,
            additional_info: row.get(6)?,
        });
    }
    Ok(out)
}

pub fn pending_all(conn: &Connection) -> anyhow::Result<Vec<PendingRow>> {
    pending_rows(conn, "", &[])
}

pub fn pending_of_movie(conn: &Connection, movie_id: i64) -> anyhow::Result<Vec<PendingRow>> {
    pending_rows(conn, "WHERE p.movie_id = ?1", &[&movie_id])
}

/// `WithoutFallback`: joined with the movies, so a deleted movie's rows
/// stay out. `fallback` is the reason's number.
pub fn pending_without_fallback(conn: &Connection, fallback: i64) -> anyhow::Result<Vec<PendingRow>> {
    pending_rows(
        conn,
        "JOIN movies m ON m.id = p.movie_id WHERE p.reason != ?1",
        &[&fallback],
    )
}

/// Insert a row with the next free id, which is returned.
pub fn pending_insert(conn: &Connection, row: &PendingRow) -> anyhow::Result<i64> {
    let id = crate::store::sequence::next_id(conn, "pending_releases")?;
    conn.execute(
        "INSERT INTO pending_releases (id, movie_id, title, added, release, reason, additional_info)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            row.movie_id,
            row.title,
            ts(Some(row.added)),
            row.release,
            row.reason,
            row.additional_info,
        ],
    )?;
    Ok(id)
}

pub fn pending_set_reason(conn: &Connection, id: i64, reason: i64) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE pending_releases SET reason = ?2 WHERE id = ?1",
        params![id, reason],
    )?;
    Ok(())
}

pub fn pending_delete(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM pending_releases WHERE id = ?1", params![id])?;
    Ok(())
}

/// The movies with these ids, as a JSON array of ids travels to SQLite.
pub fn movies_by_ids(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<Movie>> {
    let ids = serde_json::to_string(ids)?;
    query_movies(conn, "m.id IN (SELECT value FROM json_each(?1))", &[&ids])
}

/// `MovieService.MoviePathExists`: a movie whose folder is `path`.
pub fn movie_path_exists(conn: &Connection, path: &str) -> anyhow::Result<bool> {
    let wanted = path.trim_end_matches('/');
    let mut stmt = conn.prepare("SELECT path FROM movies")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let folder: String = row.get(0)?;
        if crate::mediafiles::path_equals(folder.trim_end_matches('/'), wanted) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn count_movies(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM movies", [], |r| r.get(0))?)
}

// --- movie files

pub fn insert_movie_file(conn: &Connection, f: &MovieFile) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO movie_files (id, movie_id, relative_path, original_file_path, size, date_added, scene_name,
            release_group, edition, quality_id, revision_version, revision_real, revision_is_repack, languages,
            media_info, indexer_flags)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            f.id,
            f.movie_id,
            f.relative_path,
            f.original_file_path,
            f.size,
            ts(Some(f.date_added)),
            f.scene_name,
            f.release_group,
            f.edition,
            f.quality.quality_id,
            f.quality.version,
            f.quality.real,
            f.quality.is_repack,
            to_json(&f.languages)?,
            f.media_info.as_ref().map(to_json).transpose()?,
            f.indexer_flags,
        ],
    )?;
    Ok(())
}

fn movie_file_from_row(row: &Row) -> anyhow::Result<MovieFile> {
    Ok(MovieFile {
        id: row.get("id")?,
        movie_id: row.get("movie_id")?,
        relative_path: row.get("relative_path")?,
        original_file_path: row.get("original_file_path")?,
        size: row.get("size")?,
        date_added: parse_ts_required(row.get("date_added")?)?,
        scene_name: row.get("scene_name")?,
        release_group: row.get("release_group")?,
        edition: row.get("edition")?,
        quality: quality_from_row(row)?,
        languages: from_json(row.get("languages")?)?,
        media_info: row
            .get::<_, Option<String>>("media_info")?
            .map(|s| serde_json::from_str(&s))
            .transpose()?,
        indexer_flags: row.get("indexer_flags")?,
    })
}

fn query_movie_files(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<MovieFile>> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM movie_files WHERE {filter} ORDER BY id"))?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(movie_file_from_row(row)?);
    }
    Ok(out)
}

pub fn list_movie_files(conn: &Connection) -> anyhow::Result<Vec<MovieFile>> {
    query_movie_files(conn, "1 = 1", &[])
}

pub fn get_movie_file(conn: &Connection, id: i64) -> anyhow::Result<Option<MovieFile>> {
    Ok(query_movie_files(conn, "id = ?1", &[&id])?.into_iter().next())
}

pub fn movie_files_by_ids(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<MovieFile>> {
    let ids = serde_json::to_string(ids)?;
    query_movie_files(conn, "id IN (SELECT value FROM json_each(?1))", &[&ids])
}

pub fn movie_files_by_movies(conn: &Connection, movie_ids: &[i64]) -> anyhow::Result<Vec<MovieFile>> {
    let ids = serde_json::to_string(movie_ids)?;
    query_movie_files(conn, "movie_id IN (SELECT value FROM json_each(?1))", &[&ids])
}

/// The files of one movie.
pub fn movie_files_of(conn: &Connection, movie_id: i64) -> anyhow::Result<Vec<MovieFile>> {
    query_movie_files(conn, "movie_id = ?1", &[&movie_id])
}

/// `MediaFileRepository.GetFilesWithRelativePath`.
pub fn movie_files_with_relative_path(
    conn: &Connection,
    movie_id: i64,
    relative_path: &str,
) -> anyhow::Result<Vec<MovieFile>> {
    query_movie_files(
        conn,
        "movie_id = ?1 AND lower(relative_path) = lower(?2)",
        &[&movie_id, &relative_path],
    )
}

/// `MediaFileService.Add`: the row under the next id of the original's
/// sequence, which a deleted file never gives back.
pub fn add_movie_file(conn: &Connection, f: &mut MovieFile) -> anyhow::Result<()> {
    f.id = crate::store::sequence::next_id(conn, "movie_files")?;
    insert_movie_file(conn, f)
}

/// `MediaFileRepository.Update`: every column but the id.
pub fn update_movie_file(conn: &Connection, f: &MovieFile) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movie_files SET movie_id = ?2, relative_path = ?3, original_file_path = ?4, size = ?5,
            date_added = ?6, scene_name = ?7, release_group = ?8, edition = ?9, quality_id = ?10,
            revision_version = ?11, revision_real = ?12, revision_is_repack = ?13, languages = ?14,
            media_info = ?15, indexer_flags = ?16
         WHERE id = ?1",
        params![
            f.id,
            f.movie_id,
            f.relative_path,
            f.original_file_path,
            f.size,
            ts(Some(f.date_added)),
            f.scene_name,
            f.release_group,
            f.edition,
            f.quality.quality_id,
            f.quality.version,
            f.quality.real,
            f.quality.is_repack,
            to_json(&f.languages)?,
            f.media_info.as_ref().map(to_json).transpose()?,
            f.indexer_flags,
        ],
    )?;
    Ok(())
}

/// `MediaFileRepository.Delete`: the row goes; the movie that pointed at
/// it is detached by the caller, as the original's event handler does.
pub fn delete_movie_file(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM movie_files WHERE id = ?1", params![id])?;
    Ok(())
}

/// `MovieRepository.SetFileId`.
pub fn set_movie_file_id(conn: &Connection, movie_id: i64, file_id: i64) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movies SET movie_file_id = ?1 WHERE id = ?2",
        params![file_id, movie_id],
    )?;
    Ok(())
}

/// Detach the movie that points at `file_id`.
pub fn clear_movie_file_id(conn: &Connection, file_id: i64) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movies SET movie_file_id = 0 WHERE movie_file_id = ?1",
        params![file_id],
    )?;
    Ok(())
}

/// `MovieRepository.SetMonitored`, for one movie.
pub fn set_movie_monitored(conn: &Connection, movie_id: i64, monitored: bool) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movies SET monitored = ?1 WHERE id = ?2",
        params![monitored, movie_id],
    )?;
    Ok(())
}

// --- alternative titles, translations, credits

pub fn insert_alternative_title(conn: &Connection, t: &AlternativeTitle) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO alternative_titles (id, movie_metadata_id, title, clean_title, source_type)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![t.id, t.movie_metadata_id, t.title, t.clean_title, t.source_type],
    )?;
    Ok(())
}

fn query_alternative_titles(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<AlternativeTitle>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, movie_metadata_id, title, clean_title, source_type FROM alternative_titles
         WHERE {filter} ORDER BY id"
    ))?;
    let rows = stmt.query_map(params, |r| {
        Ok(AlternativeTitle {
            id: r.get(0)?,
            movie_metadata_id: r.get(1)?,
            title: r.get(2)?,
            clean_title: r.get(3)?,
            source_type: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn list_alternative_titles(conn: &Connection) -> anyhow::Result<Vec<AlternativeTitle>> {
    query_alternative_titles(conn, "1 = 1", &[])
}

/// The alternative titles of these metadata rows, in id order.
pub fn alternative_titles_for(
    conn: &Connection,
    movie_metadata_ids: &[i64],
) -> anyhow::Result<Vec<AlternativeTitle>> {
    let ids = serde_json::to_string(movie_metadata_ids)?;
    query_alternative_titles(
        conn,
        "movie_metadata_id IN (SELECT value FROM json_each(?1))",
        &[&ids],
    )
}

pub fn alternative_titles_of(
    conn: &Connection,
    movie_metadata_id: i64,
) -> anyhow::Result<Vec<AlternativeTitle>> {
    query_alternative_titles(conn, "movie_metadata_id = ?1", &[&movie_metadata_id])
}

pub fn get_alternative_title(conn: &Connection, id: i64) -> anyhow::Result<Option<AlternativeTitle>> {
    Ok(query_alternative_titles(conn, "id = ?1", &[&id])?
        .into_iter()
        .next())
}

pub fn insert_translation(conn: &Connection, t: &MovieTranslation) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO movie_translations (id, movie_metadata_id, language_id, title, clean_title, overview)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            t.id,
            t.movie_metadata_id,
            t.language_id,
            t.title,
            t.clean_title,
            t.overview
        ],
    )?;
    Ok(())
}

/// The translations into one language, by metadata id.
pub fn translations_in(
    conn: &Connection,
    language_id: i64,
) -> anyhow::Result<HashMap<i64, MovieTranslation>> {
    translations_where(conn, language_id, None)
}

/// [`translations_in`] for the given movie metadata only: what a page of
/// movies shows. It reads through the `(movie_metadata_id, language_id)`
/// index; the whole language means reading every translation of every
/// movie, a library's worth of overviews.
pub fn translations_in_for(
    conn: &Connection,
    language_id: i64,
    metadata_ids: &[i64],
) -> anyhow::Result<HashMap<i64, MovieTranslation>> {
    if metadata_ids.is_empty() {
        return Ok(HashMap::new());
    }
    translations_where(conn, language_id, Some(metadata_ids))
}

fn translations_where(
    conn: &Connection,
    language_id: i64,
    metadata_ids: Option<&[i64]>,
) -> anyhow::Result<HashMap<i64, MovieTranslation>> {
    let only = if metadata_ids.is_some() {
        "movie_metadata_id IN (SELECT value FROM json_each(?2)) AND "
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT id, movie_metadata_id, language_id, title, clean_title, overview FROM movie_translations
         WHERE {only}language_id = ?1 ORDER BY id"
    ))?;
    let ids = serde_json::to_string(metadata_ids.unwrap_or(&[]))?;
    let mut rows = if metadata_ids.is_some() {
        stmt.query(params![language_id, ids])?
    } else {
        stmt.query(params![language_id])?
    };
    let mut out = HashMap::new();
    while let Some(r) = rows.next()? {
        let t = MovieTranslation {
            id: r.get(0)?,
            movie_metadata_id: r.get(1)?,
            language_id: r.get(2)?,
            title: r.get(3)?,
            clean_title: r.get(4)?,
            overview: r.get(5)?,
        };
        out.entry(t.movie_metadata_id).or_insert(t);
    }
    Ok(out)
}

pub fn insert_credit(conn: &Connection, c: &Credit) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO credits (id, movie_metadata_id, credit_tmdb_id, person_tmdb_id, name, images, character,
            sort_order, job, department, type)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            c.id,
            c.movie_metadata_id,
            c.credit_tmdb_id,
            c.person_tmdb_id,
            c.name,
            to_json(&c.images)?,
            c.character,
            c.order,
            c.job,
            c.department,
            c.credit_type
        ],
    )?;
    Ok(())
}

fn query_credits(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<Credit>> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM credits WHERE {filter} ORDER BY id"))?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(Credit {
            id: row.get("id")?,
            movie_metadata_id: row.get("movie_metadata_id")?,
            credit_tmdb_id: row.get("credit_tmdb_id")?,
            person_tmdb_id: row.get("person_tmdb_id")?,
            name: row.get("name")?,
            images: from_json(row.get("images")?)?,
            character: row.get("character")?,
            order: row.get("sort_order")?,
            job: row.get("job")?,
            department: row.get("department")?,
            credit_type: row.get("type")?,
        });
    }
    Ok(out)
}

pub fn list_credits(conn: &Connection) -> anyhow::Result<Vec<Credit>> {
    query_credits(conn, "1 = 1", &[])
}

pub fn credits_of(conn: &Connection, movie_metadata_id: i64) -> anyhow::Result<Vec<Credit>> {
    query_credits(conn, "movie_metadata_id = ?1", &[&movie_metadata_id])
}

pub fn get_credit(conn: &Connection, id: i64) -> anyhow::Result<Option<Credit>> {
    Ok(query_credits(conn, "id = ?1", &[&id])?.into_iter().next())
}

// --- collections and exclusions

pub fn insert_collection(conn: &Connection, c: &Collection) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO collections (id, tmdb_id, title, sort_title, clean_title, overview, images, monitored,
            quality_profile_id, root_folder_path, minimum_availability, search_on_add, tags, added, last_info_sync)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            c.id,
            c.tmdb_id,
            c.title,
            c.sort_title,
            c.clean_title,
            c.overview,
            to_json(&c.images)?,
            c.monitored,
            c.quality_profile_id,
            c.root_folder_path,
            c.minimum_availability.as_str(),
            c.search_on_add,
            to_json(&c.tags)?,
            ts(c.added),
            ts(c.last_info_sync),
        ],
    )?;
    Ok(())
}

fn query_collections(
    conn: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<Collection>> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM collections WHERE {filter} ORDER BY id"))?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(Collection {
            id: row.get("id")?,
            tmdb_id: row.get("tmdb_id")?,
            title: row.get("title")?,
            sort_title: row.get("sort_title")?,
            clean_title: row.get("clean_title")?,
            overview: row.get("overview")?,
            images: from_json(row.get("images")?)?,
            monitored: row.get("monitored")?,
            quality_profile_id: row.get("quality_profile_id")?,
            root_folder_path: row.get("root_folder_path")?,
            minimum_availability: parse_enum!(MovieStatus, row.get("minimum_availability")?)?,
            search_on_add: row.get("search_on_add")?,
            tags: from_json(row.get("tags")?)?,
            added: parse_ts(row.get("added")?)?,
            last_info_sync: parse_ts(row.get("last_info_sync")?)?,
        });
    }
    Ok(out)
}

pub fn list_collections(conn: &Connection) -> anyhow::Result<Vec<Collection>> {
    query_collections(conn, "1 = 1", &[])
}

pub fn get_collection(conn: &Connection, id: i64) -> anyhow::Result<Option<Collection>> {
    Ok(query_collections(conn, "id = ?1", &[&id])?.into_iter().next())
}

pub fn collections_by_tmdb_id(conn: &Connection, tmdb_id: i64) -> anyhow::Result<Vec<Collection>> {
    query_collections(conn, "tmdb_id = ?1", &[&tmdb_id])
}

pub fn insert_import_exclusion(conn: &Connection, e: &ImportExclusion) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO import_exclusions (id, tmdb_id, movie_title, movie_year) VALUES (?1, ?2, ?3, ?4)",
        params![e.id, e.tmdb_id, e.movie_title, e.movie_year],
    )?;
    Ok(())
}

pub fn list_import_exclusions(conn: &Connection) -> anyhow::Result<Vec<ImportExclusion>> {
    let mut stmt =
        conn.prepare("SELECT id, tmdb_id, movie_title, movie_year FROM import_exclusions ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(ImportExclusion {
            id: r.get(0)?,
            tmdb_id: r.get(1)?,
            movie_title: r.get(2)?,
            movie_year: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `ImportListMovieService.SyncMoviesForList`: the rows the list names
/// now, the ones it no longer names removed.
pub fn sync_movies_for_list(
    conn: &Connection,
    import_list_id: i64,
    movie_metadata_ids: &[i64],
) -> anyhow::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let mut stored: Vec<(i64, i64)> = Vec::new();
    {
        let mut stmt =
            tx.prepare("SELECT id, movie_metadata_id FROM import_list_movies WHERE import_list_id = ?1")?;
        let rows = stmt.query_map([import_list_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for row in rows {
            stored.push(row?);
        }
    }
    for (id, metadata_id) in &stored {
        if !movie_metadata_ids.contains(metadata_id) {
            tx.execute("DELETE FROM import_list_movies WHERE id = ?1", [id])?;
        }
    }
    for metadata_id in movie_metadata_ids {
        if stored.iter().any(|(_, stored)| stored == metadata_id) {
            continue;
        }
        let id = crate::store::sequence::next_id(&tx, "import_list_movies")?;
        insert_import_list_movie(&tx, id, import_list_id, *metadata_id)?;
    }
    tx.commit()?;
    Ok(())
}

/// `ImportListMovieService.GetAllForLists`: what those lists named at
/// their last sync, each movie's metadata row, in the order they were
/// stored.
pub fn list_movies_for(conn: &Connection, import_list_ids: &[i64]) -> anyhow::Result<Vec<ListMovie>> {
    let mut stmt =
        conn.prepare("SELECT id, import_list_id, movie_metadata_id FROM import_list_movies ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, list_id, metadata_id) = row?;
        if !import_list_ids.contains(&list_id) {
            continue;
        }
        let Some(metadata) = get_metadata(conn, metadata_id)? else {
            continue;
        };
        out.push(ListMovie {
            id,
            import_list_id: list_id,
            metadata,
        });
    }
    Ok(out)
}

/// A row of `ImportListMovies` with the metadata it names.
#[derive(Debug, Clone, PartialEq)]
pub struct ListMovie {
    pub id: i64,
    pub import_list_id: i64,
    pub metadata: MovieMetadata,
}

pub fn insert_import_list_movie(
    conn: &Connection,
    id: i64,
    import_list_id: i64,
    movie_metadata_id: i64,
) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO import_list_movies (id, import_list_id, movie_metadata_id) VALUES (?1, ?2, ?3)",
        params![id, import_list_id, movie_metadata_id],
    )?;
    Ok(())
}

// --- history and blocklist

pub fn insert_history(conn: &Connection, h: &MovieHistoryEntry) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO history (id, movie_id, source_title, date, event_type, quality_id, revision_version,
            revision_real, revision_is_repack, languages, data, download_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            h.id,
            h.movie_id,
            h.source_title,
            ts(Some(h.date)),
            h.event_type.as_str(),
            h.quality.quality_id,
            h.quality.version,
            h.quality.real,
            h.quality.is_repack,
            to_json(&h.languages)?,
            to_json(&h.data)?,
            h.download_id,
        ],
    )?;
    Ok(())
}

fn history_from_row(row: &Row) -> anyhow::Result<MovieHistoryEntry> {
    Ok(MovieHistoryEntry {
        id: row.get("id")?,
        movie_id: row.get("movie_id")?,
        source_title: row.get("source_title")?,
        date: parse_ts_required(row.get("date")?)?,
        event_type: parse_enum!(MovieHistoryEvent, row.get("event_type")?)?,
        quality: quality_from_row(row)?,
        languages: from_json(row.get("languages")?)?,
        data: from_json(row.get("data")?)?,
        download_id: row.get("download_id")?,
    })
}

fn query_history(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<MovieHistoryEntry>> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(history_from_row(row)?);
    }
    Ok(out)
}

/// Filters of the paged `history` endpoint.
#[derive(Debug, Default, Clone)]
pub struct HistoryFilter {
    pub event_types: Vec<MovieHistoryEvent>,
    pub download_id: Option<String>,
    pub movie_ids: Vec<i64>,
    pub languages: Vec<i64>,
    pub qualities: Vec<i64>,
}

fn history_filter_sql(f: &HistoryFilter) -> anyhow::Result<(String, Vec<String>)> {
    let mut clauses = vec!["1 = 1".to_string()];
    let mut params = Vec::new();
    if !f.event_types.is_empty() {
        let names: Vec<&str> = f.event_types.iter().map(|e| e.as_str()).collect();
        params.push(serde_json::to_string(&names)?);
        clauses.push(format!(
            "h.event_type IN (SELECT value FROM json_each(?{}))",
            params.len()
        ));
    }
    if let Some(id) = &f.download_id {
        params.push(id.clone());
        clauses.push(format!("h.download_id = ?{}", params.len()));
    }
    if !f.movie_ids.is_empty() {
        params.push(serde_json::to_string(&f.movie_ids)?);
        clauses.push(format!(
            "h.movie_id IN (SELECT value FROM json_each(?{}))",
            params.len()
        ));
    }
    if !f.qualities.is_empty() {
        params.push(serde_json::to_string(&f.qualities)?);
        clauses.push(format!(
            "h.quality_id IN (SELECT value FROM json_each(?{}))",
            params.len()
        ));
    }
    if !f.languages.is_empty() {
        params.push(serde_json::to_string(&f.languages)?);
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM json_each(h.languages) l WHERE l.value IN (SELECT value FROM json_each(?{})))",
            params.len()
        ));
    }
    Ok((clauses.join(" AND "), params))
}

/// The sort keys of the paged history, as the originals' paging names them.
pub const HISTORY_SORT_KEYS: &[&str] = &[
    "date",
    "movieMetadata.sortTitle",
    "movies.sortTitle",
    "quality",
    "languages",
    "eventType",
    "sourceTitle",
    "id",
];

fn history_order(paging: &Paging) -> String {
    let dir = paging.direction_sql();
    // Ties keep insertion order, whatever the direction; by date the id
    // follows the direction, since rows written in one second are told
    // apart by the fraction this schema does not keep.
    match paging.sort_key.as_str() {
        "movieMetadata.sortTitle" | "movies.sortTitle" => format!("md.sort_title {dir}, h.id ASC"),
        "quality" => format!("h.quality_id {dir}, h.id ASC"),
        "languages" => format!("h.languages {dir}, h.id ASC"),
        "eventType" => format!("h.event_type {dir}, h.id ASC"),
        "sourceTitle" => format!("h.source_title {dir}, h.id ASC"),
        "id" => format!("h.id {dir}"),
        _ => format!("h.date {dir}, h.id {dir}"),
    }
}

/// One page of history and the total the filter matches. Rows of a movie
/// that is gone are left out, as the originals' join leaves them.
pub fn history_page(
    conn: &Connection,
    paging: &Paging,
    filter: &HistoryFilter,
) -> anyhow::Result<(Vec<MovieHistoryEntry>, i64)> {
    let (clauses, params) = history_filter_sql(filter)?;
    let from = "FROM history h JOIN movies m ON m.id = h.movie_id
                JOIN movie_metadata md ON md.id = m.movie_metadata_id";
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p as &dyn rusqlite::ToSql).collect();
    let total: i64 = conn.query_row(
        &format!("SELECT count(*) {from} WHERE {clauses}"),
        refs.as_slice(),
        |r| r.get(0),
    )?;
    let rows = query_history(
        conn,
        &format!(
            "SELECT h.* {from} WHERE {clauses} ORDER BY {} LIMIT {} OFFSET {}",
            history_order(paging),
            paging.page_size,
            paging.offset()
        ),
        refs.as_slice(),
    )?;
    Ok((rows, total))
}

/// `GetByMovieId`: a movie's history, newest first.
pub fn history_of_movie(
    conn: &Connection,
    movie_id: i64,
    event_type: Option<MovieHistoryEvent>,
) -> anyhow::Result<Vec<MovieHistoryEntry>> {
    match event_type {
        Some(event) => query_history(
            conn,
            "SELECT h.* FROM history h WHERE h.movie_id = ?1 AND h.event_type = ?2 ORDER BY h.date DESC, h.id DESC",
            &[&movie_id, &event.as_str()],
        ),
        None => query_history(
            conn,
            "SELECT h.* FROM history h WHERE h.movie_id = ?1 ORDER BY h.date DESC, h.id DESC",
            &[&movie_id],
        ),
    }
}

/// `Since`: what happened from `date` on, oldest first.
/// The ids of the history rows from `date` on (of one event type, when
/// given), oldest first: `history/since` reads and sends them a page at a
/// time.
pub fn history_since_ids(
    conn: &Connection,
    date: DateTime<Utc>,
    event_type: Option<MovieHistoryEvent>,
) -> anyhow::Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT h.id FROM history h WHERE h.date >= ?1 AND (?2 IS NULL OR h.event_type = ?2)
         ORDER BY h.date ASC, h.id ASC",
    )?;
    let ids = stmt
        .query_map(params![ts(Some(date)), event_type.map(|e| e.as_str())], |r| {
            r.get(0)
        })?
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// History rows by id, in the order of `ids`; an id no longer there is
/// left out.
pub fn history_by_ids(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<MovieHistoryEntry>> {
    let list = serde_json::to_string(ids)?;
    let mut by_id: HashMap<i64, MovieHistoryEntry> = query_history(
        conn,
        "SELECT h.* FROM history h WHERE h.id IN (SELECT value FROM json_each(?1))",
        &[&list],
    )?
    .into_iter()
    .map(|h| (h.id, h))
    .collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

pub fn insert_blocklist(conn: &Connection, b: &MovieBlocklistEntry) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO blocklist (id, movie_id, source_title, quality_id, revision_version, revision_real,
            revision_is_repack, date, published_date, size, protocol, indexer, message, torrent_info_hash,
            languages, indexer_flags)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            b.id,
            b.movie_id,
            b.source_title,
            b.quality.quality_id,
            b.quality.version,
            b.quality.real,
            b.quality.is_repack,
            ts(Some(b.date)),
            ts(b.published_date),
            b.size,
            b.protocol.as_str(),
            b.indexer,
            b.message,
            b.torrent_info_hash,
            to_json(&b.languages)?,
            b.indexer_flags,
        ],
    )?;
    Ok(())
}

fn blocklist_from_row(row: &Row) -> anyhow::Result<MovieBlocklistEntry> {
    Ok(MovieBlocklistEntry {
        id: row.get("id")?,
        movie_id: row.get("movie_id")?,
        source_title: row.get("source_title")?,
        quality: quality_from_row(row)?,
        date: parse_ts_required(row.get("date")?)?,
        published_date: parse_ts(row.get("published_date")?)?,
        size: row.get("size")?,
        protocol: parse_enum!(Protocol, row.get("protocol")?)?,
        indexer: row.get("indexer")?,
        message: row.get("message")?,
        torrent_info_hash: row.get("torrent_info_hash")?,
        languages: from_json(row.get("languages")?)?,
        indexer_flags: row.get("indexer_flags")?,
    })
}

pub const BLOCKLIST_SORT_KEYS: &[&str] = &[
    "date",
    "movieMetadata.sortTitle",
    "movies.sortTitle",
    "sourceTitle",
    "quality",
    "languages",
    "indexer",
    "id",
];

/// One page of the blocklist and its total.
pub fn blocklist_page(
    conn: &Connection,
    paging: &Paging,
    movie_ids: &[i64],
    protocols: Option<&[crate::model::Protocol]>,
) -> anyhow::Result<(Vec<MovieBlocklistEntry>, i64)> {
    let filter = crate::store::history::blocklist_filter("b.movie_id", movie_ids, protocols);
    let from = format!(
        "FROM blocklist b JOIN movies m ON m.id = b.movie_id
                JOIN movie_metadata md ON md.id = m.movie_metadata_id WHERE {filter}"
    );
    let total: i64 = conn.query_row(&format!("SELECT count(*) {from}"), [], |r| r.get(0))?;
    let dir = paging.direction_sql();
    let order = match paging.sort_key.as_str() {
        "movieMetadata.sortTitle" | "movies.sortTitle" => format!("md.sort_title {dir}, b.id ASC"),
        "sourceTitle" => format!("b.source_title {dir}, b.id ASC"),
        "quality" => format!("b.quality_id {dir}, b.id ASC"),
        "languages" => format!("b.languages {dir}, b.id ASC"),
        "indexer" => format!("b.indexer {dir}, b.id ASC"),
        "id" => format!("b.id {dir}"),
        _ => format!("b.date {dir}, b.id {dir}"),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT b.* {from} ORDER BY {order} LIMIT {} OFFSET {}",
        paging.page_size,
        paging.offset()
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(blocklist_from_row(row)?);
    }
    Ok((out, total))
}

/// `BlocklistedByMovie`, newest first.
pub fn blocklist_of_movie(conn: &Connection, movie_id: i64) -> anyhow::Result<Vec<MovieBlocklistEntry>> {
    let mut stmt = conn.prepare("SELECT * FROM blocklist WHERE movie_id = ?1 ORDER BY date DESC, id DESC")?;
    let mut rows = stmt.query([movie_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(blocklist_from_row(row)?);
    }
    Ok(out)
}

pub fn insert_download_history(conn: &Connection, h: &MovieDownloadHistoryEntry) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO download_history (id, event_type, movie_id, download_id, source_title, date, protocol,
            indexer_id, download_client_id, release, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            h.id,
            h.event_type.to_string(),
            h.movie_id,
            h.download_id,
            h.source_title,
            ts(Some(h.date)),
            h.protocol.as_str(),
            h.indexer_id,
            h.download_client_id,
            h.release.as_ref().map(to_json).transpose()?,
            to_json(&h.data)?,
        ],
    )?;
    Ok(())
}

/// The next free history id.
pub fn next_history_id(conn: &Connection) -> anyhow::Result<i64> {
    crate::store::sequence::next_id(conn, "history")
}

/// The next free blocklist id.
pub fn next_blocklist_id(conn: &Connection) -> anyhow::Result<i64> {
    crate::store::sequence::next_id(conn, "blocklist")
}

/// One history row by its id.
pub fn get_history(conn: &Connection, id: i64) -> anyhow::Result<Option<MovieHistoryEntry>> {
    Ok(
        query_history(conn, "SELECT * FROM history WHERE id = ?1", &[&id])?
            .into_iter()
            .next(),
    )
}

/// `FindByDownloadId`: every row of one download, newest first.
pub fn history_by_download_id(
    conn: &Connection,
    download_id: &str,
) -> anyhow::Result<Vec<MovieHistoryEntry>> {
    query_history(
        conn,
        "SELECT * FROM history WHERE download_id = ?1 ORDER BY date DESC, id DESC",
        &[&download_id],
    )
}

/// A download history row with the next free id.
pub fn add_download_history(conn: &Connection, h: &MovieDownloadHistoryEntry) -> anyhow::Result<()> {
    let id = crate::store::sequence::next_id(conn, "download_history")?;
    insert_download_history(conn, &MovieDownloadHistoryEntry { id, ..h.clone() })
}

/// `GetLatestDownloadHistoryItem`: the newest row of a download.
pub fn latest_download_history(
    conn: &Connection,
    download_id: &str,
) -> anyhow::Result<Option<MovieDownloadHistoryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM download_history WHERE download_id = ?1 ORDER BY date DESC, id DESC LIMIT 1",
    )?;
    let mut rows = stmt.query([download_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let event: String = row.get("event_type")?;
    let protocol: String = row.get("protocol")?;
    let release: Option<String> = row.get("release")?;
    Ok(Some(MovieDownloadHistoryEntry {
        id: row.get("id")?,
        event_type: event.parse().unwrap_or(0),
        movie_id: row.get("movie_id")?,
        download_id: row.get("download_id")?,
        source_title: row.get("source_title")?,
        date: parse_ts_required(row.get("date")?)?,
        protocol: Protocol::parse(&protocol).unwrap_or(Protocol::Unknown),
        indexer_id: row.get("indexer_id")?,
        download_client_id: row.get("download_client_id")?,
        release: match release {
            Some(s) if !s.trim().is_empty() => Some(serde_json::from_str(&s)?),
            _ => None,
        },
        data: from_json(row.get("data")?)?,
    }))
}

// --- extra files

pub fn insert_extra_file(conn: &Connection, e: &MovieExtraFile) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO extra_files (kind, source_id, movie_id, movie_file_id, relative_path, extension, added,
            last_updated, language, language_tags, title, copy, consumer, metadata_type, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            e.kind.as_str(),
            e.id,
            e.movie_id,
            e.movie_file_id,
            e.relative_path,
            e.extension,
            ts(e.added),
            ts(e.last_updated),
            e.language,
            to_json(&e.language_tags)?,
            e.title,
            e.copy,
            e.consumer,
            e.metadata_type,
            e.hash,
        ],
    )?;
    Ok(())
}

/// The extras of a movie: subtitles, then metadata files, then the others,
/// each in id order, as the originals concatenate their three tables.
pub fn extra_files_of(conn: &Connection, movie_id: i64) -> anyhow::Result<Vec<MovieExtraFile>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM extra_files WHERE movie_id = ?1
         ORDER BY CASE kind WHEN 'subtitle' THEN 0 WHEN 'metadata' THEN 1 ELSE 2 END, source_id",
    )?;
    let mut rows = stmt.query([movie_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get("kind")?;
        out.push(MovieExtraFile {
            kind: ExtraKind::parse(&kind).ok_or_else(|| anyhow::anyhow!("bad extra file kind {kind:?}"))?,
            id: row.get("source_id")?,
            movie_id: row.get("movie_id")?,
            movie_file_id: row.get("movie_file_id")?,
            relative_path: row.get("relative_path")?,
            extension: row.get("extension")?,
            added: parse_ts(row.get("added")?)?,
            last_updated: parse_ts(row.get("last_updated")?)?,
            language: row.get("language")?,
            language_tags: from_json(row.get("language_tags")?)?,
            title: row.get("title")?,
            copy: row.get("copy")?,
            consumer: row.get("consumer")?,
            metadata_type: row.get("metadata_type")?,
            hash: row.get("hash")?,
        });
    }
    Ok(out)
}

// --- settings

pub fn set_naming(conn: &Connection, n: &MovieNamingConfig) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO naming_config (id, rename_movies, replace_illegal_characters, colon_replacement_format,
            standard_movie_format, movie_folder_format)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (id) DO UPDATE SET rename_movies = excluded.rename_movies,
            replace_illegal_characters = excluded.replace_illegal_characters,
            colon_replacement_format = excluded.colon_replacement_format,
            standard_movie_format = excluded.standard_movie_format,
            movie_folder_format = excluded.movie_folder_format",
        params![
            n.rename_movies,
            n.replace_illegal_characters,
            n.colon_replacement_format,
            n.standard_movie_format,
            n.movie_folder_format
        ],
    )?;
    Ok(())
}

pub fn naming(conn: &Connection) -> anyhow::Result<MovieNamingConfig> {
    let found = conn
        .query_row(
            "SELECT rename_movies, replace_illegal_characters, colon_replacement_format, standard_movie_format,
                movie_folder_format FROM naming_config WHERE id = 1",
            [],
            |r| {
                Ok(MovieNamingConfig {
                    rename_movies: r.get(0)?,
                    replace_illegal_characters: r.get(1)?,
                    colon_replacement_format: r.get(2)?,
                    standard_movie_format: r.get(3)?,
                    movie_folder_format: r.get(4)?,
                })
            },
        )
        .ok();
    Ok(found.unwrap_or_default())
}

/// The language of each quality profile (`-1` any, `-2` original), which
/// Radarr's profiles carry next to what both applications share.
pub fn set_profile_language(conn: &Connection, profile_id: i64, language_id: i64) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE quality_profiles SET language = ?2 WHERE id = ?1",
        params![profile_id, language_id],
    )?;
    Ok(())
}

pub fn profile_languages(conn: &Connection) -> anyhow::Result<HashMap<i64, i64>> {
    let mut stmt = conn.prepare("SELECT id, language FROM quality_profiles")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

// --- extra files (writes)

/// The counter of a kind of extra file. The originals keep one table for
/// each kind (`SubtitleFiles`, `MetadataFiles`, `ExtraFiles`), so each
/// kind counts on its own.
fn extra_file_sequence(kind: ExtraKind) -> &'static str {
    match kind {
        ExtraKind::Subtitle => "extra_files.subtitle",
        ExtraKind::Metadata => "extra_files.metadata",
        ExtraKind::Other => "extra_files.other",
    }
}

/// Seed the counter of a kind (from the original's `sqlite_sequence`),
/// never lowering it below the rows already there or the ids already
/// handed out.
pub fn seed_extra_file_sequence(conn: &Connection, kind: ExtraKind, value: i64) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO sequences (name, value)
         SELECT ?1, max(?3, coalesce((SELECT max(source_id) FROM extra_files WHERE kind = ?2), 0))
         WHERE true
         ON CONFLICT (name) DO UPDATE SET value = max(value, excluded.value)",
        params![extra_file_sequence(kind), kind.as_str(), value],
    )?;
    Ok(())
}

/// The next id within a kind: past the highest one the kind ever had.
pub fn next_extra_file_id(conn: &Connection, kind: ExtraKind) -> anyhow::Result<i64> {
    // The counter starts at the kind's highest row, which the shared
    // sequence cannot read from a table three kinds share.
    seed_extra_file_sequence(conn, kind, 0)?;
    crate::store::sequence::next_id(conn, extra_file_sequence(kind))
}

/// `ExtraFileRepository.Update`: every column but the kind and the id.
pub fn update_extra_file(conn: &Connection, e: &MovieExtraFile) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE extra_files SET movie_id = ?3, movie_file_id = ?4, relative_path = ?5, extension = ?6,
            added = ?7, last_updated = ?8, language = ?9, language_tags = ?10, title = ?11, copy = ?12,
            consumer = ?13, metadata_type = ?14, hash = ?15
         WHERE kind = ?1 AND source_id = ?2",
        params![
            e.kind.as_str(),
            e.id,
            e.movie_id,
            e.movie_file_id,
            e.relative_path,
            e.extension,
            ts(e.added),
            ts(e.last_updated),
            e.language,
            to_json(&e.language_tags)?,
            e.title,
            e.copy,
            e.consumer,
            e.metadata_type,
            e.hash,
        ],
    )?;
    Ok(())
}

/// `ExtraFileService.Upsert`: a row without an id is new and dated now;
/// one with an id is written again. Either way it was last updated now.
pub fn upsert_extra_file(
    conn: &Connection,
    e: &mut MovieExtraFile,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    e.last_updated = Some(now);
    if e.id == 0 {
        e.added = Some(now);
        e.id = next_extra_file_id(conn, e.kind)?;
        insert_extra_file(conn, e)
    } else {
        update_extra_file(conn, e)
    }
}

/// `ExtraFileRepository.Delete(id)`.
pub fn delete_extra_file(conn: &Connection, kind: ExtraKind, id: i64) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM extra_files WHERE kind = ?1 AND source_id = ?2",
        params![kind.as_str(), id],
    )?;
    Ok(())
}

/// `ExtraFileRepository.GetFilesByMovieFile`, the three kinds together in
/// the order [`extra_files_of`] gives them.
pub fn extra_files_of_movie_file(
    conn: &Connection,
    movie_file_id: i64,
) -> anyhow::Result<Vec<MovieExtraFile>> {
    let movie_ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT DISTINCT movie_id FROM extra_files WHERE movie_file_id = ?1")?;
        let rows = stmt.query_map([movie_file_id], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut out = Vec::new();
    for movie_id in movie_ids {
        out.extend(
            extra_files_of(conn, movie_id)?
                .into_iter()
                .filter(|e| e.movie_file_id == Some(movie_file_id)),
        );
    }
    Ok(out)
}

/// `ExtraFileRepository.DeleteForMovieFile`, for the three kinds.
pub fn delete_extra_files_of_movie_file(conn: &Connection, movie_file_id: i64) -> anyhow::Result<usize> {
    Ok(conn.execute(
        "DELETE FROM extra_files WHERE movie_file_id = ?1",
        params![movie_file_id],
    )?)
}

// --- writes of the library: what a refresh, an add and an edit store

/// `MovieMetadataRepository.Update`: every column but the id.
pub fn update_metadata(conn: &Connection, m: &MovieMetadata) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movie_metadata SET tmdb_id = :tmdb_id, imdb_id = :imdb_id, title = :title,
            sort_title = :sort_title, clean_title = :clean_title, original_title = :original_title,
            clean_original_title = :clean_original_title, original_language_id = :original_language_id,
            status = :status, overview = :overview, images = :images, genres = :genres, keywords = :keywords,
            ratings = :ratings, recommendations = :recommendations, runtime = :runtime,
            in_cinemas = :in_cinemas, physical_release = :physical_release,
            digital_release = :digital_release, year = :year, secondary_year = :secondary_year,
            certification = :certification, youtube_trailer_id = :youtube_trailer_id, studio = :studio,
            website = :website, popularity = :popularity, collection_tmdb_id = :collection_tmdb_id,
            collection_title = :collection_title, last_info_sync = :last_info_sync
          WHERE id = :id",
        named_params! {
            ":id": m.id, ":tmdb_id": m.tmdb_id, ":imdb_id": m.imdb_id, ":title": m.title,
            ":sort_title": m.sort_title, ":clean_title": m.clean_title, ":original_title": m.original_title,
            ":clean_original_title": m.clean_original_title, ":original_language_id": m.original_language_id,
            ":status": m.status.as_str(), ":overview": m.overview, ":images": to_json(&m.images)?,
            ":genres": to_json(&m.genres)?, ":keywords": to_json(&m.keywords)?, ":ratings": to_json(&m.ratings)?,
            ":recommendations": to_json(&m.recommendations)?, ":runtime": m.runtime,
            ":in_cinemas": ts(m.in_cinemas), ":physical_release": ts(m.physical_release),
            ":digital_release": ts(m.digital_release), ":year": m.year, ":secondary_year": m.secondary_year,
            ":certification": m.certification, ":youtube_trailer_id": m.youtube_trailer_id,
            ":studio": m.studio, ":website": m.website, ":popularity": m.popularity,
            ":collection_tmdb_id": m.collection_tmdb_id, ":collection_title": m.collection_title,
            ":last_info_sync": ts(m.last_info_sync),
        },
    )?;
    Ok(())
}

/// The metadata row of a TMDB id, in the library or only known through a
/// collection or a list.
pub fn metadata_by_tmdb_id(conn: &Connection, tmdb_id: i64) -> anyhow::Result<Option<MovieMetadata>> {
    Ok(query_metadata(conn, "md.tmdb_id = ?1", &[&tmdb_id])?
        .into_iter()
        .next())
}

/// `MovieMetadataService.FindByImdbId`: the metadata row of an IMDb id,
/// in the library or not.
pub fn metadata_by_imdb_id(conn: &Connection, imdb_id: &str) -> anyhow::Result<Option<MovieMetadata>> {
    Ok(query_metadata(conn, "md.imdb_id = ?1", &[&imdb_id])?
        .into_iter()
        .next())
}

pub fn get_metadata(conn: &Connection, id: i64) -> anyhow::Result<Option<MovieMetadata>> {
    Ok(query_metadata(conn, "md.id = ?1", &[&id])?.into_iter().next())
}

/// `MovieMetadataRepository.UpsertMany` for one row: the row with this
/// TMDB id updated in place, or a new one under the next id. Returns the
/// stored id.
pub fn upsert_metadata(conn: &Connection, m: &mut MovieMetadata) -> anyhow::Result<i64> {
    match metadata_by_tmdb_id(conn, m.tmdb_id)? {
        Some(existing) => {
            m.id = existing.id;
            update_metadata(conn, m)?;
        }
        None => {
            m.id = crate::store::sequence::next_id(conn, "movie_metadata")?;
            insert_metadata(conn, m)?;
        }
    }
    Ok(m.id)
}

pub fn delete_metadata(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM movie_metadata WHERE id = ?1", [id])?;
    Ok(())
}

/// `AlternativeTitleService.UpdateTitles`: the titles of a movie replaced
/// by what the provider lists now. Left out: the main title, a title
/// twice, and a title another movie already has. A title the movie had
/// keeps its row; what the provider no longer lists goes.
pub fn update_alternative_titles(
    conn: &Connection,
    titles: Vec<AlternativeTitle>,
    metadata: &MovieMetadata,
) -> anyhow::Result<Vec<AlternativeTitle>> {
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<AlternativeTitle> = Vec::new();
    for mut title in titles {
        title.movie_metadata_id = metadata.id;
        if title.clean_title == metadata.clean_title || !seen.insert(title.clean_title.clone()) {
            continue;
        }
        let taken: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM alternative_titles WHERE clean_title IS ?1 AND movie_metadata_id <> ?2)",
            params![title.clean_title, metadata.id],
            |r| r.get(0),
        )?;
        if !taken {
            kept.push(title);
        }
    }
    let mut existing = alternative_titles_of(conn, metadata.id)?;
    for title in &mut kept {
        match existing.iter().position(|e| e.clean_title == title.clean_title) {
            Some(at) => {
                let old = existing.remove(at);
                title.id = old.id;
                if *title != old {
                    conn.execute(
                        "UPDATE alternative_titles SET title = ?2, clean_title = ?3, source_type = ?4 WHERE id = ?1",
                        params![title.id, title.title, title.clean_title, title.source_type],
                    )?;
                }
            }
            None => {
                title.id = crate::store::sequence::next_id(conn, "alternative_titles")?;
                insert_alternative_title(conn, title)?;
            }
        }
    }
    for gone in existing {
        conn.execute("DELETE FROM alternative_titles WHERE id = ?1", [gone.id])?;
    }
    Ok(kept)
}

/// Every translation of a movie, in id order.
pub fn translations_of(conn: &Connection, movie_metadata_id: i64) -> anyhow::Result<Vec<MovieTranslation>> {
    let mut stmt = conn.prepare(
        "SELECT id, movie_metadata_id, language_id, title, clean_title, overview FROM movie_translations
         WHERE movie_metadata_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([movie_metadata_id], |r| {
        Ok(MovieTranslation {
            id: r.get(0)?,
            movie_metadata_id: r.get(1)?,
            language_id: r.get(2)?,
            title: r.get(3)?,
            clean_title: r.get(4)?,
            overview: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `MovieTranslationService.UpdateTranslations`: one translation per
/// language the originals know (`language_id` 0 is one they do not).
pub fn update_translations(
    conn: &Connection,
    translations: Vec<MovieTranslation>,
    movie_metadata_id: i64,
) -> anyhow::Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut existing = translations_of(conn, movie_metadata_id)?;
    for mut translation in translations {
        translation.movie_metadata_id = movie_metadata_id;
        if translation.language_id == 0 || !seen.insert(translation.language_id) {
            continue;
        }
        match existing
            .iter()
            .position(|e| e.language_id == translation.language_id)
        {
            Some(at) => {
                let old = existing.remove(at);
                translation.id = old.id;
                if translation != old {
                    conn.execute(
                        "UPDATE movie_translations SET title = ?2, clean_title = ?3, overview = ?4 WHERE id = ?1",
                        params![
                            translation.id,
                            translation.title,
                            translation.clean_title,
                            translation.overview
                        ],
                    )?;
                }
            }
            None => {
                translation.id = crate::store::sequence::next_id(conn, "movie_translations")?;
                insert_translation(conn, &translation)?;
            }
        }
    }
    for gone in existing {
        conn.execute("DELETE FROM movie_translations WHERE id = ?1", [gone.id])?;
    }
    Ok(())
}

/// `CreditService.UpdateCredits`: the credits of a movie, one per TMDB
/// credit id.
pub fn update_credits(conn: &Connection, credits: Vec<Credit>, movie_metadata_id: i64) -> anyhow::Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut existing = credits_of(conn, movie_metadata_id)?;
    for mut credit in credits {
        credit.movie_metadata_id = movie_metadata_id;
        if !seen.insert(credit.credit_tmdb_id.clone()) {
            continue;
        }
        match existing
            .iter()
            .position(|e| e.credit_tmdb_id == credit.credit_tmdb_id)
        {
            Some(at) => {
                let old = existing.remove(at);
                credit.id = old.id;
                if credit != old {
                    conn.execute(
                        "UPDATE credits SET person_tmdb_id = ?2, name = ?3, images = ?4, character = ?5,
                            sort_order = ?6, job = ?7, department = ?8, type = ?9 WHERE id = ?1",
                        params![
                            credit.id,
                            credit.person_tmdb_id,
                            credit.name,
                            to_json(&credit.images)?,
                            credit.character,
                            credit.order,
                            credit.job,
                            credit.department,
                            credit.credit_type
                        ],
                    )?;
                }
            }
            None => {
                credit.id = crate::store::sequence::next_id(conn, "credits")?;
                insert_credit(conn, &credit)?;
            }
        }
    }
    for gone in existing {
        conn.execute("DELETE FROM credits WHERE id = ?1", [gone.id])?;
    }
    Ok(())
}

/// `MovieCollectionRepository.Insert`, under the next id.
pub fn add_collection(conn: &Connection, c: &mut Collection) -> anyhow::Result<()> {
    c.id = crate::store::sequence::next_id(conn, "collections")?;
    insert_collection(conn, c)
}

/// `MovieCollectionRepository.Update`: every column but the id.
pub fn update_collection(conn: &Connection, c: &Collection) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE collections SET tmdb_id = ?2, title = ?3, sort_title = ?4, clean_title = ?5, overview = ?6,
            images = ?7, monitored = ?8, quality_profile_id = ?9, root_folder_path = ?10,
            minimum_availability = ?11, search_on_add = ?12, tags = ?13, added = ?14, last_info_sync = ?15
          WHERE id = ?1",
        params![
            c.id,
            c.tmdb_id,
            c.title,
            c.sort_title,
            c.clean_title,
            c.overview,
            to_json(&c.images)?,
            c.monitored,
            c.quality_profile_id,
            c.root_folder_path,
            c.minimum_availability.as_str(),
            c.search_on_add,
            to_json(&c.tags)?,
            ts(c.added),
            ts(c.last_info_sync),
        ],
    )?;
    Ok(())
}

pub fn delete_collection(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM collections WHERE id = ?1", [id])?;
    Ok(())
}

/// `MovieRepository.Update` for what an edit, a refresh's tags or an add's
/// options change: every column of the movie's own row but its ids.
pub fn update_movie(conn: &Connection, m: &Movie) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE movies SET path = ?2, monitored = ?3, quality_profile_id = ?4, minimum_availability = ?5,
            tags = ?6, added = ?7, add_options = ?8, last_search_time = ?9 WHERE id = ?1",
        params![
            m.id,
            m.path,
            m.monitored,
            m.quality_profile_id,
            m.minimum_availability.as_str(),
            to_json(&m.tags)?,
            ts(m.added),
            m.add_options.as_ref().map(to_json).transpose()?,
            ts(m.last_search_time),
        ],
    )?;
    Ok(())
}

/// `MovieRepository.Insert`, under the next id.
pub fn add_movie(conn: &Connection, m: &mut Movie) -> anyhow::Result<()> {
    m.id = crate::store::sequence::next_id(conn, "movies")?;
    insert_movie(conn, m)
}

/// The TMDB ids of every movie of the library (`AllMovieTmdbIds`).
pub fn all_movie_tmdb_ids(conn: &Connection) -> anyhow::Result<std::collections::HashSet<i64>> {
    let mut stmt = conn
        .prepare("SELECT md.tmdb_id FROM movies m JOIN movie_metadata md ON md.id = m.movie_metadata_id")?;
    let ids = stmt.query_map([], |r| r.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

/// Every movie's id and path (`AllMoviePaths`).
pub fn all_movie_paths(conn: &Connection) -> anyhow::Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare("SELECT id, path FROM movies ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `RemoveAddOptions`.
pub fn clear_add_options(conn: &Connection, movie_id: i64) -> anyhow::Result<()> {
    conn.execute("UPDATE movies SET add_options = NULL WHERE id = ?1", [movie_id])?;
    Ok(())
}

/// The movie of the library a metadata row belongs to, if any.
pub fn movie_of_metadata(conn: &Connection, movie_metadata_id: i64) -> anyhow::Result<Option<Movie>> {
    Ok(
        query_movies(conn, "m.movie_metadata_id = ?1", &[&movie_metadata_id])?
            .into_iter()
            .next(),
    )
}

/// The movies of the library that belong to a collection.
pub fn movies_by_collection(conn: &Connection, collection_tmdb_id: i64) -> anyhow::Result<Vec<Movie>> {
    query_movies(conn, "md.collection_tmdb_id = ?1", &[&collection_tmdb_id])
}

/// A movie's row and everything the originals' handlers of
/// `MoviesDeletedEvent` remove with it. The metadata row stays: a
/// collection or a list may still name it, and the housekeeping removes
/// the ones nothing does.
pub fn delete_movie_cascade(conn: &Connection, movie: &Movie) -> anyhow::Result<()> {
    for (table, column) in [
        ("movie_files", "movie_id"),
        ("history", "movie_id"),
        ("blocklist", "movie_id"),
        ("download_history", "movie_id"),
        ("pending_releases", "movie_id"),
        ("extra_files", "movie_id"),
    ] {
        conn.execute(&format!("DELETE FROM {table} WHERE {column} = ?1"), [movie.id])?;
    }
    for table in ["alternative_titles", "movie_translations", "credits"] {
        conn.execute(
            &format!("DELETE FROM {table} WHERE movie_metadata_id = ?1"),
            [movie.metadata.id],
        )?;
    }
    conn.execute("DELETE FROM movies WHERE id = ?1", [movie.id])?;
    Ok(())
}

/// `ImportListExclusionRepository.Insert`, under the next id.
pub fn add_import_exclusion(conn: &Connection, e: &mut ImportExclusion) -> anyhow::Result<()> {
    e.id = crate::store::sequence::next_id(conn, "import_exclusions")?;
    insert_import_exclusion(conn, e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::movies::decision::testing;
    use crate::Personality;

    fn at(s: &str) -> DateTime<Utc> {
        crate::time::parse_utc(s).unwrap()
    }

    fn add(conn: &Connection, movie: &Movie) {
        insert_metadata(conn, &movie.metadata).unwrap();
        insert_movie(conn, movie).unwrap();
    }

    fn ids(movies: &[Movie]) -> Vec<i64> {
        movies.iter().map(|m| m.id).collect()
    }

    #[test]
    fn history_since_lists_ids_oldest_first_and_reads_them_back_in_that_order() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            add(conn, &testing::movie(1, "One", 2026));
            let row = |id: i64, date: &str, event: MovieHistoryEvent| MovieHistoryEntry {
                id,
                movie_id: 1,
                source_title: Some(format!("One.2026.1080p.WEB-DL-G{id}")),
                date: at(date),
                event_type: event,
                quality: crate::model::QualityModel::default(),
                languages: vec![1],
                data: serde_json::json!({}),
                download_id: None,
            };
            // Ids out of date order, and two rows at the same instant.
            for h in [
                row(1, "2026-03-01T00:00:00Z", MovieHistoryEvent::Grabbed),
                row(2, "2026-01-01T00:00:00Z", MovieHistoryEvent::Grabbed),
                row(
                    3,
                    "2026-02-01T00:00:00Z",
                    MovieHistoryEvent::DownloadFolderImported,
                ),
                row(4, "2026-02-01T00:00:00Z", MovieHistoryEvent::Grabbed),
                row(5, "2025-12-01T00:00:00Z", MovieHistoryEvent::Grabbed),
            ] {
                insert_history(conn, &h)?;
            }
            let from = at("2026-01-01T00:00:00Z");
            assert_eq!(history_since_ids(conn, from, None)?, vec![2, 3, 4, 1]);
            assert_eq!(
                history_since_ids(conn, from, Some(MovieHistoryEvent::Grabbed))?,
                vec![2, 4, 1]
            );
            // Read back in the order asked, without the id that is gone.
            let read: Vec<i64> = history_by_ids(conn, &[4, 99, 2, 1])?
                .iter()
                .map(|h| h.id)
                .collect();
            assert_eq!(read, vec![4, 2, 1]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn translations_in_for_some_movies_match_the_whole_language() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            for m in [
                testing::movie(1, "One", 2026),
                testing::movie(2, "Two", 2026),
                testing::movie(3, "Three", 2026),
            ] {
                add(conn, &m);
            }
            let rows = [
                (1, 1, "One"),
                (1, 2, "Uno"),
                (2, 2, "Due"),
                (3, 1, "Three"),
                (3, 1, "Three again"),
            ];
            for (id, (metadata, language, title)) in (1..).zip(rows) {
                insert_translation(
                    conn,
                    &MovieTranslation {
                        id,
                        movie_metadata_id: metadata,
                        language_id: language,
                        title: Some(title.into()),
                        clean_title: Some(title.to_lowercase()),
                        overview: None,
                    },
                )?;
            }
            let all = translations_in(conn, 1)?;
            let some = translations_in_for(conn, 1, &[1, 2, 3])?;
            let titles = |t: &HashMap<i64, MovieTranslation>| {
                let mut v: Vec<(i64, Option<String>)> = t
                    .values()
                    .map(|t| (t.movie_metadata_id, t.title.clone()))
                    .collect();
                v.sort();
                v
            };
            assert_eq!(titles(&all), titles(&some));
            // The first row of a movie wins, as in the whole language.
            assert_eq!(some[&3].title.as_deref(), Some("Three"));
            assert_eq!(
                titles(&translations_in_for(conn, 1, &[2, 3])?),
                [(3, Some("Three".to_string()))]
            );
            assert!(translations_in_for(conn, 1, &[])?.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn movies_released_between_reads_each_date_with_both_bounds_included() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            let mut cinema = testing::movie(1, "Cinema", 2026);
            cinema.metadata.in_cinemas = Some(at("2026-11-10T00:00:00Z"));
            let mut digital = testing::movie(2, "Digital On The End", 2026);
            digital.metadata.digital_release = Some(at("2026-11-30T00:00:00Z"));
            let mut physical = testing::movie(3, "Physical Before", 2026);
            physical.metadata.physical_release = Some(at("2026-10-31T23:59:59Z"));
            let undated = testing::movie(4, "Undated", 2026);
            let mut unmonitored = testing::movie(5, "Unmonitored", 2026);
            unmonitored.metadata.physical_release = Some(at("2026-11-01T00:00:00Z"));
            unmonitored.monitored = false;
            for m in [&cinema, &digital, &physical, &undated, &unmonitored] {
                add(conn, m);
            }
            let (start, end) = (at("2026-11-01T00:00:00Z"), at("2026-11-30T00:00:00Z"));
            assert_eq!(ids(&movies_released_between(conn, start, end, false)?), [1, 2]);
            assert_eq!(ids(&movies_released_between(conn, start, end, true)?), [1, 2, 5]);
            // Bounds past the four-digit years still compare as times.
            let far = start + chrono::Duration::days(3_000_000);
            let before = start - chrono::Duration::days(3_000_000);
            assert_eq!(ids(&movies_released_between(conn, start, far, true)?), [1, 2, 5]);
            assert_eq!(
                ids(&movies_released_between(conn, before, far, true)?),
                [1, 2, 3, 5]
            );
            assert!(movies_released_between(conn, end, start, true)?.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn wanted_rows_split_missing_from_cutoff_candidates() {
        let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            let missing = testing::movie(1, "Missing", 2020);
            let no_year = testing::movie(2, "No Year", 0);
            let mut with_file = testing::movie(3, "With File", 2021);
            with_file.movie_file_id = 7;
            with_file.metadata.sort_title = Some("with file".into());
            with_file.metadata.in_cinemas = Some(at("2021-05-01T00:00:00Z"));
            let mut dangling = testing::movie(4, "Dangling File", 2022);
            dangling.movie_file_id = 9;
            let mut unmonitored = testing::movie(5, "Unmonitored", 2023);
            unmonitored.monitored = false;
            for m in [&missing, &no_year, &with_file, &dangling, &unmonitored] {
                add(conn, m);
            }
            conn.execute_batch(
                "INSERT INTO movie_files (id, movie_id, relative_path, date_added, quality_id)
                 VALUES (7, 3, 'with.file.mkv', '2026-01-01T00:00:00Z', 4)",
            )?;
            let row_ids = |rows: Vec<WantedRow>| rows.iter().map(|w| w.id).collect::<Vec<_>>();
            assert_eq!(row_ids(wanted_rows(conn, true, false)?), [1]);
            assert_eq!(row_ids(wanted_rows(conn, false, false)?), [5]);
            let cutoff = wanted_rows(conn, true, true)?;
            assert_eq!(row_ids(cutoff.clone()), [3]);
            let row = &cutoff[0];
            assert_eq!(row.file_quality_id, Some(4));
            assert_eq!(row.quality_profile_id, with_file.quality_profile_id);
            assert_eq!(row.year, 2021);
            assert_eq!(row.sort_title.as_deref(), Some("with file"));
            assert_eq!(row.in_cinemas, Some(at("2021-05-01T00:00:00Z")));
            assert_eq!(row.added, with_file.added);
            Ok(())
        })
        .unwrap();
    }
}
