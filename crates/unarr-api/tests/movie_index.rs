//! Radarr's `GET /movie`, kept ready (`routes::radarr::movie_index`):
//! after every kind of write a movie's JSON is made of, and as the clock
//! moves, the answer is the bytes a process that never answered before
//! builds from the same database.

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::{Db, Personality};

const API_KEY: &str = "0123456789abcdef0123456789abcdef";

fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/radarr")
}

fn state_on(db: Db, covers: &Path) -> AppState {
    let host =
        unarr_import::config_xml::read(&fixture().join("config.xml"), Personality::Radarr.default_port())
            .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Radarr);
    let mut runtime = RuntimeInfo::detect(fixture());
    runtime.media_cover_dir = covers.to_path_buf();
    AppState::new(Personality::Radarr, db, settings, runtime, LogBuffer::new())
}

async fn movies(state: &AppState) -> (String, String) {
    let request = Request::builder()
        .uri("/api/v3/movie")
        .header("X-Api-Key", API_KEY)
        .body(Body::empty())
        .unwrap();
    let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers()["content-type"].to_str().unwrap().to_string();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (content_type, String::from_utf8(bytes.to_vec()).unwrap())
}

struct Index {
    db: Db,
    kept: AppState,
    covers: std::path::PathBuf,
}

impl Index {
    /// The kept answer against the one a fresh state builds, at `now`.
    async fn same(&self, what: &str, now: DateTime<Utc>) -> String {
        self.kept.set_now(Some(now));
        let kept = movies(&self.kept).await;
        let fresh = state_on(self.db.clone(), &self.covers);
        fresh.set_now(Some(now));
        let built = movies(&fresh).await;
        assert_eq!(kept.0, built.0, "{what}: the content type");
        if kept.1 != built.1 {
            let a: Vec<serde_json::Value> = serde_json::from_str(&kept.1).unwrap();
            let b: Vec<serde_json::Value> = serde_json::from_str(&built.1).unwrap();
            let first = a.iter().zip(&b).position(|(x, y)| x != y);
            panic!(
                "{what}: the kept answer differs ({} movies kept, {} built; the first that differs, at {first:?}, is movie {:?})",
                a.len(),
                b.len(),
                first.map(|i| &a[i]["id"]),
            );
        }
        kept.1
    }

    fn write(&self, sql: &'static str) {
        self.db.call_blocking(move |c| Ok(c.execute_batch(sql)?)).unwrap();
    }
}

#[tokio::test]
async fn the_kept_movie_index_is_what_a_fresh_one_builds() {
    let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
    unarr_import::radarr::import(&fixture().join(Personality::Radarr.legacy_db_file()), &db).unwrap();
    let covers = std::env::temp_dir().join(format!("unarr_movie_index_covers_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&covers);
    let index = Index {
        kept: state_on(db.clone(), &covers),
        db,
        covers: covers.clone(),
    };
    let now: DateTime<Utc> = "2026-12-15T12:00:00Z".parse().unwrap();
    let first = index.same("the first answer", now).await;
    assert!(first.len() > 10_000, "the fixture's movies");
    assert_eq!(
        index.same("nothing written", now).await,
        first,
        "nothing written, the same bytes"
    );

    // A movie's own rows.
    index.write(
        "UPDATE movies SET monitored = 1 - monitored, tags = '[1]' WHERE id = (SELECT min(id) FROM movies)",
    );
    index.same("a movie's row", now).await;
    index.write(
        "UPDATE movie_metadata SET ratings = '{\"tmdb\":{\"votes\":1,\"value\":9.5,\"type\":\"user\"}}',
             collection_title = 'Another', images = '[]'
         WHERE id = (SELECT max(movie_metadata_id) FROM movies)",
    );
    index.same("a movie's metadata", now).await;
    index.write("UPDATE movie_files SET quality_id = 7, release_group = 'GRP' WHERE id = (SELECT min(id) FROM movie_files)");
    index.same("a movie's file", now).await;
    index.write(
        "INSERT INTO movie_files (id, movie_id, relative_path, size, date_added, quality_id)
             SELECT 90001, id, 'new.mkv', 1234, '2026-12-01T00:00:00Z', 4 FROM movies WHERE movie_file_id = 0 LIMIT 1;
         UPDATE movies SET movie_file_id = 90001 WHERE id = (SELECT movie_id FROM movie_files WHERE id = 90001);",
    );
    index.same("a file imported", now).await;
    index.write("DELETE FROM movie_files WHERE id = 90001");
    index.same("a file gone, the movie's row unchanged", now).await;
    index.write("DELETE FROM movies WHERE id = (SELECT max(id) FROM movies)");
    index.same("a movie deleted", now).await;

    // What every movie is made of.
    index.write("UPDATE quality_profiles SET cutoff = 3");
    index.same("a quality profile", now).await;
    index.write("INSERT INTO root_folders (id, path) VALUES (90001, '/')");
    index.same("a root folder", now).await;
    index.write(
        "INSERT INTO alternative_titles (id, movie_metadata_id, title) SELECT 90001, movie_metadata_id, 'Other' FROM movies LIMIT 1",
    );
    index.same("an alternative title", now).await;
    index.write(
        "INSERT INTO movie_translations (id, movie_metadata_id, language_id, title, overview)
             SELECT 90001, movie_metadata_id, 1, 'Translated', 'Over' FROM movies LIMIT 1",
    );
    index.same("a translation", now).await;
    index.write("INSERT OR REPLACE INTO config (key, value) VALUES ('availabilitydelay', '30')");
    index.same("the availability delay", now).await;
    index.write("INSERT OR REPLACE INTO config (key, value) VALUES ('somethingelse', 'x')");
    index.same("a setting no movie shows", now).await;
    index.write("DELETE FROM root_folders");
    index.same("a table emptied whole", now).await;

    // The clock: a release date passes, a movie added today.
    index.write(
        "UPDATE movie_metadata SET in_cinemas = '2026-12-20T00:00:00Z', physical_release = NULL, digital_release = NULL
             WHERE id = (SELECT min(movie_metadata_id) FROM movies);
         UPDATE movies SET minimum_availability = 'inCinemas' WHERE id = (SELECT min(id) FROM movies);
         UPDATE movies SET added = '2026-12-15T11:00:00Z' WHERE id = (SELECT max(id) FROM movies);",
    );
    let before = index.same("not yet available", now).await;
    let later = now + Duration::days(60);
    assert_ne!(index.same("available since", later).await, before);
    // A cover downloaded for the movie added today: its cache breaker.
    let added: i64 = index
        .db
        .call_blocking(|c| Ok(c.query_row("SELECT max(id) FROM movies", [], |r| r.get(0))?))
        .unwrap();
    let dir = covers.join(added.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["poster.jpg", "fanart.jpg"] {
        std::fs::write(dir.join(name), b"jpg").unwrap();
    }
    index.same("a cover on disk", now).await;
    index.same("the clock set back", now - Duration::days(400)).await;
    let _ = std::fs::remove_dir_all(&covers);
}

async fn collections(state: &AppState) -> String {
    let request = Request::builder()
        .uri("/api/v3/collection")
        .header("X-Api-Key", API_KEY)
        .body(Body::empty())
        .unwrap();
    let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// `GET /collection`, kept ready (`routes::radarr::collection_index`): the
/// bytes a fresh process builds, after each write it is made of.
#[tokio::test]
async fn the_kept_collections_are_what_fresh_ones_build() {
    let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
    unarr_import::radarr::import(&fixture().join(Personality::Radarr.legacy_db_file()), &db).unwrap();
    let covers = std::env::temp_dir().join(format!("unarr_collection_index_covers_{}", std::process::id()));
    let kept = state_on(db.clone(), &covers);
    let same = |what: &'static str| {
        let (db, kept, covers) = (db.clone(), kept.clone(), covers.clone());
        async move {
            let answer = collections(&kept).await;
            assert_eq!(answer, collections(&state_on(db, &covers)).await, "{what}");
            answer
        }
    };
    let write = |sql: &'static str| db.call_blocking(move |c| Ok(c.execute_batch(sql)?)).unwrap();
    let first = same("the first answer").await;
    assert!(
        first.contains("\"movies\":[{"),
        "the fixture's collections name movies"
    );
    assert_eq!(same("nothing written").await, first);
    write("UPDATE collections SET monitored = 1 - monitored, title = 'Renamed' WHERE id = (SELECT min(id) FROM collections)");
    same("a collection").await;
    write(
        "UPDATE movie_metadata SET title = 'Moved', collection_tmdb_id = (SELECT max(tmdb_id) FROM collections)
             WHERE id = (SELECT max(id) FROM movie_metadata WHERE collection_tmdb_id > 0)",
    );
    same("a member").await;
    write("DELETE FROM movies WHERE movie_metadata_id IN (SELECT id FROM movie_metadata WHERE collection_tmdb_id > 0) AND id = (SELECT max(id) FROM movies WHERE movie_metadata_id IN (SELECT id FROM movie_metadata WHERE collection_tmdb_id > 0))");
    same("a member out of the library").await;
    write("INSERT INTO import_exclusions (id, tmdb_id) SELECT 90001, max(tmdb_id) FROM movie_metadata WHERE collection_tmdb_id > 0");
    same("an exclusion").await;
    write("UPDATE naming_config SET movie_folder_format = '{Movie CleanTitle} [{TmdbId}]'");
    same("the folder format").await;
}
