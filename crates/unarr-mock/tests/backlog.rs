//! The backlog search (`Unarr.BacklogSearchCommand`) on the fixture
//! libraries and the mock indexers and clients: what a run picks and in
//! which order, that it searches as the scheduler would even when run by
//! hand, that an item no indexer takes does not hold the others back, that
//! it stops when no indexer is left, and the scheduler's wait after start.
//! No real indexer is contacted: the fixtures' own are removed.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use unarr_core::commands::backlog::{self, Settings};
use unarr_core::commands::{
    CommandBody, CommandModel, CommandPriority, CommandStatus, CommandTrigger, Runtime,
};
use unarr_core::db::Db;
use unarr_core::downloadclients::{ClientKind, DownloadClientService, LIDARR, RADARR};
use unarr_core::indexers::settings::NewznabSettings;
use unarr_core::indexers::{IndexerClient, IndexerService};
use unarr_core::model::{Provider, ProviderKind, ScheduledTask};
use unarr_core::movies::commands::MovieSide;
use unarr_core::movies::downloads::MovieDownloads;
use unarr_core::movies::search::MovieSearchService;
use unarr_core::music::commands::MusicSide;
use unarr_core::music::downloads::MusicDownloads;
use unarr_core::music::search::MusicSearchService;
use unarr_core::store;
use unarr_core::Personality;
use unarr_mock::clients::{MOCK_PASSWORD, MOCK_USER};
use unarr_mock::{fixtures_dir, Mock, API_KEY};

/// Every test of this file runs with the same settings, so that they can
/// run side by side in one process: Sonarr one search per run, Radarr and
/// Lidarr two.
fn turn_on() {
    backlog::set_settings(
        Personality::Sonarr,
        Settings {
            minutes: 60,
            count: 1,
        },
    );
    backlog::set_settings(
        Personality::Radarr,
        Settings {
            minutes: 60,
            count: 2,
        },
    );
    backlog::set_settings(
        Personality::Lidarr,
        Settings {
            minutes: 60,
            count: 2,
        },
    );
}

/// A clock the tests move.
#[derive(Clone)]
struct Clock(Arc<Mutex<DateTime<Utc>>>);

impl Clock {
    fn at(t: &str) -> Clock {
        Clock(Arc::new(Mutex::new(t.parse().unwrap())))
    }

    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }

    fn set(&self, t: DateTime<Utc>) {
        *self.0.lock().unwrap() = t;
    }

    fn source(&self) -> unarr_core::commands::executor::Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

fn indexer(id: i64, implementation: &str, base_url: &str) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: format!("Mock {implementation} {id}"),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings: NewznabSettings {
            base_url: base_url.into(),
            api_key: API_KEY.into(),
            ..Default::default()
        }
        .to_value(),
        tags: vec![],
        attributes: json!({
            "enableRss": true, "enableAutomaticSearch": true, "enableInteractiveSearch": true, "priority": 25
        }),
    }
}

fn client(id: i64, kind: ClientKind, port: u16, category: &str) -> Provider {
    let settings = match kind {
        ClientKind::Sabnzbd => {
            json!({"host": "127.0.0.1", "port": port, "urlBase": "/sabnzbd", "apiKey": API_KEY, (category): "backlog"})
        }
        _ => {
            json!({"host": "127.0.0.1", "port": port, "urlBase": "/qbittorrent", "username": MOCK_USER, "password": MOCK_PASSWORD, (category): "backlog"})
        }
    };
    Provider {
        kind: ProviderKind::DownloadClient,
        id,
        name: format!("Mock {}", kind.display_name()),
        implementation: kind.implementation().into(),
        config_contract: format!("{}Settings", kind.implementation()),
        settings,
        tags: vec![],
        attributes: json!({"enable": true, "priority": 1, "removeCompletedDownloads": true, "removeFailedDownloads": true}),
    }
}

/// Push a command and run what is queued until it has run, as the workers
/// would.
async fn run(runtime: &Runtime, body: CommandBody, trigger: CommandTrigger) -> CommandModel {
    let model = runtime
        .queue()
        .push(body, CommandPriority::Normal, trigger, runtime.now())
        .await
        .unwrap();
    while let Some(started) = runtime.queue().try_start(runtime.now()) {
        runtime.execute(started).await;
    }
    runtime.queue().get(model.id).await.unwrap().unwrap()
}

/// The ids the mock indexers were searched for (`tmdbid`, `tvdbid`), and
/// the text searches.
fn searched(mock: &Mock) -> Vec<String> {
    let mut out: Vec<String> = mock
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/api"))
        // The indexers' searches, not their caps nor the clients' calls.
        .filter(|r| r.query.get("t").is_some_and(|t| t != "caps"))
        .map(|r| {
            r.query
                .get("tmdbid")
                .map(|id| format!("tmdb {id}"))
                .or_else(|| r.query.get("q").map(|q| format!("q {q}")))
                .unwrap_or_else(|| format!("{:?}", r.query))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn at(now: DateTime<Utc>, days_ago: i64) -> String {
    unarr_core::time::format_utc(now - Duration::days(days_ago))
}

// --- Radarr

const RADARR_NOW: &str = "2026-11-11T17:00:00Z";

/// The Radarr fixture with the mock indexers and clients in place of its
/// own, and five movies monitored: The Holdovers (116), Nightmare Alley
/// (70), Last Night in Soho (62) and Lamb (61) without a file, Batman
/// Begins (11) with one.
async fn radarr_db(mock: &Mock) -> Db {
    let db = Db::open_in_memory_for(Personality::Radarr).unwrap();
    unarr_import::radarr::import(&fixtures_dir().join("radarr/radarr.db"), &db).expect("import fixture");
    let (url, port) = (mock.url(), mock.port());
    db.call(move |conn| {
        conn.execute(
            "DELETE FROM providers WHERE kind IN ('indexer', 'downloadClient')",
            [],
        )?;
        store::providers::insert_provider(conn, &indexer(20, "Newznab", &format!("{url}/movies/newznab")))?;
        store::providers::insert_provider(conn, &indexer(21, "Torznab", &format!("{url}/movies/torznab")))?;
        store::providers::insert_provider(conn, &client(4, ClientKind::Sabnzbd, port, "movieCategory"))?;
        store::providers::insert_provider(conn, &client(6, ClientKind::QBittorrent, port, "movieCategory"))?;
        conn.execute(
            "UPDATE movies SET monitored = 0 WHERE id NOT IN (116, 70, 62, 61, 11)",
            [],
        )?;
        store::config::set_config(conn, "SkipFreeSpaceCheckWhenImporting", "True")?;
        Ok(())
    })
    .await
    .unwrap();
    db
}

async fn radarr_runtime(db: &Db, clock: &Clock) -> (Arc<Runtime>, Arc<MovieDownloads>) {
    turn_on();
    let http = unarr_core::http::build(std::time::Duration::from_secs(10));
    let indexers: &'static IndexerClient = Box::leak(Box::new(IndexerClient::for_personality(
        http.clone(),
        Personality::Radarr,
    )));
    indexers.set_rate_limit(std::time::Duration::ZERO);
    let downloads = Arc::new(MovieDownloads::new(
        db.clone(),
        DownloadClientService::with_client(db.clone(), http, RADARR),
    ));
    let service = IndexerService::with_client(db.clone(), indexers);
    let side = MovieSide {
        downloads: downloads.clone(),
        search: MovieSearchService::new(db.clone(), service.clone()).with_queue(downloads.queue_source()),
        indexers: service,
        http: None,
        notification_http: None,
    };
    let runtime = Runtime::new_radarr(db.clone(), side, clock.source(), Default::default())
        .await
        .unwrap();
    (runtime, downloads)
}

async fn exec(db: &Db, sql: &'static str) {
    db.call(move |conn| {
        conn.execute_batch(sql)?;
        Ok(())
    })
    .await
    .unwrap();
}

async fn movie_searched_at(db: &Db, movie_id: i64) -> Option<DateTime<Utc>> {
    db.call(move |conn| {
        Ok(unarr_core::movies::store::get_movie(conn, movie_id)?
            .unwrap()
            .last_search_time)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_radarr_run_searches_the_oldest_missing_movies_first_then_the_cutoff_unmet_as_scheduled() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let now = clock.now();
    let db = radarr_db(&mock).await;
    // Last Night in Soho never searched, Nightmare Alley a month ago, Lamb
    // ten days ago, The Holdovers three days ago: within the week, it waits.
    // A delay longer than the releases are old, on both protocols: a
    // scheduled search holds the wanted release back, where one the user
    // starts would grab it.
    let (nightmare, lamb, holdovers) = (at(now, 30), at(now, 10), at(now, 3));
    db.call(move |conn| {
        conn.execute("UPDATE movies SET last_search_time = NULL WHERE id = 62", [])?;
        conn.execute("UPDATE movies SET last_search_time = ?1 WHERE id = 70", [&nightmare])?;
        conn.execute("UPDATE movies SET last_search_time = ?1 WHERE id = 61", [&lamb])?;
        conn.execute("UPDATE movies SET last_search_time = ?1 WHERE id = 116", [&holdovers])?;
        conn.execute(
            "UPDATE delay_profiles SET usenet_delay = 200000, torrent_delay = 200000, bypass_if_highest_quality = 0",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (runtime, _) = radarr_runtime(&db, &clock).await;

    // Run by hand from System > Tasks: still a scheduled search.
    let first = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Manual).await;
    assert_eq!(first.status, CommandStatus::Completed, "{:?}", first.exception);
    let message = first.message.clone().unwrap();
    assert!(
        message.starts_with("Backlog search: 2 searched (Last Night in Soho (2021) (missing), Nightmare Alley (2021) (missing))"),
        "{message}"
    );
    assert!(
        message.contains("Stopped: the count for the run was reached; 1 more due."),
        "{message}"
    );
    let asked = searched(&mock);
    assert!(asked.contains(&"tmdb 576845".to_string()), "{asked:?}");
    assert!(asked.contains(&"tmdb 597208".to_string()), "{asked:?}");
    assert!(
        !asked.contains(&"tmdb 788929".to_string()),
        "Lamb is third: {asked:?}"
    );
    assert!(
        !asked.contains(&"tmdb 840430".to_string()),
        "The Holdovers waits: {asked:?}"
    );
    assert_eq!(movie_searched_at(&db, 62).await, Some(now));
    assert_eq!(movie_searched_at(&db, 70).await, Some(now));
    // Nothing grabbed: Nightmare Alley's release waits for the delay.
    let grabbed: i64 = db
        .call(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM history WHERE event_type = 'grabbed' AND id > 1008",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(grabbed, 0, "a user-invoked search would have skipped the delay");
    let pending: Vec<i64> = db
        .call(move |conn| unarr_core::movies::downloads::pending::pending_queue(conn, now))
        .await
        .unwrap()
        .iter()
        .filter_map(|q| q.movie.as_ref().map(|m| m.id))
        .collect();
    assert!(pending.contains(&70), "{pending:?}");

    // Next run: Nightmare Alley is pending and left out, even marked as
    // never searched; Last Night in Soho was just searched; Lamb, then
    // Batman Begins, whose file is now below the cutoff (HDTV-720p),
    // searched ten days ago.
    exec(
        &db,
        "UPDATE movie_files SET quality_id = 4 WHERE id = 391;
         UPDATE movies SET last_search_time = NULL WHERE id = 70;",
    )
    .await;
    mock.clear();
    let second = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    let message = second.message.clone().unwrap();
    assert_eq!(
        message,
        "Backlog search: 2 searched (Lamb (2021) (missing), Batman Begins (2005) (cutoff unmet)). Stopped: nothing else is due."
    );
    let asked = searched(&mock);
    assert!(asked.contains(&"tmdb 788929".to_string()), "{asked:?}");
    assert!(asked.contains(&"tmdb 272".to_string()), "{asked:?}");
    assert!(!asked.contains(&"tmdb 597208".to_string()), "{asked:?}");

    // A movie not yet available (released next year) is not due.
    exec(
        &db,
        "UPDATE movies SET last_search_time = NULL;
         UPDATE movie_metadata SET in_cinemas = '2027-06-01 00:00:00Z', digital_release = '2027-09-01 00:00:00Z',
             physical_release = '2027-09-01 00:00:00Z'
          WHERE id = (SELECT movie_metadata_id FROM movies WHERE id = 116);",
    )
    .await;
    let (missing, _) = db
        .call(move |conn| backlog::radarr_items(conn, now, &HashSet::new()))
        .await
        .unwrap();
    let ids: Vec<i64> = missing.iter().map(|i| i.id).collect();
    assert!(!ids.contains(&116), "{ids:?}");
    assert!(ids.contains(&61), "{ids:?}");
}

#[tokio::test]
async fn an_item_no_indexer_takes_is_skipped_and_does_not_hold_the_others_back() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let db = radarr_db(&mock).await;
    // The indexers serve tag 7 only; Lamb alone has it.
    exec(
        &db,
        "UPDATE movies SET last_search_time = NULL;
         UPDATE providers SET tags = '[7]' WHERE kind = 'indexer';
         UPDATE movies SET tags = '[7]' WHERE id = 61;",
    )
    .await;
    let (runtime, _) = radarr_runtime(&db, &clock).await;
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    let message = model.message.unwrap();
    assert!(
        message.starts_with("Backlog search: 1 searched (Lamb (2021) (missing))"),
        "{message}"
    );
    assert!(
        message.contains("3 skipped: no indexer matches their tags"),
        "{message}"
    );
    assert!(message.ends_with("Stopped: nothing else is due."), "{message}");
    let asked = searched(&mock);
    assert!(asked.contains(&"tmdb 788929".to_string()), "{asked:?}");
    for other in ["tmdb 576845", "tmdb 597208", "tmdb 840430"] {
        assert!(!asked.contains(&other.to_string()), "{asked:?}");
    }
    for never in [62, 70, 116] {
        assert_eq!(movie_searched_at(&db, never).await, None);
    }
}

#[tokio::test]
async fn a_movie_in_the_queue_is_left_out() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let db = radarr_db(&mock).await;
    let (runtime, downloads) = radarr_runtime(&db, &clock).await;
    // The Holdovers grabbed by a search of its own, and tracked.
    run(
        &runtime,
        CommandBody::MoviesSearch { movie_ids: vec![116] },
        CommandTrigger::Manual,
    )
    .await;
    let queued: Vec<i64> = downloads
        .queue()
        .iter()
        .filter_map(|q| q.movie.as_ref().map(|m| m.id))
        .collect();
    assert_eq!(queued, vec![116]);
    // Marked as never searched and the only movie due, it would be
    // searched; downloading, it is left out.
    let yesterday = at(clock.now(), 1);
    db.call(move |conn| {
        conn.execute("UPDATE movies SET last_search_time = ?1", [&yesterday])?;
        conn.execute("UPDATE movies SET last_search_time = NULL WHERE id = 116", [])?;
        Ok(())
    })
    .await
    .unwrap();
    mock.clear();
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert_eq!(
        model.message.as_deref(),
        Some("Backlog search: 0 searched. Stopped: nothing else is due.")
    );
    assert!(!searched(&mock).contains(&"tmdb 840430".to_string()));
}

#[tokio::test]
async fn an_item_tried_and_not_searched_waits_and_the_next_run_moves_on() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let db = radarr_db(&mock).await;
    // Every movie search fails before it reaches an indexer: no
    // `lastSearchTime` is written.
    exec(
        &db,
        "UPDATE movies SET last_search_time = NULL; DROP TABLE movie_translations;",
    )
    .await;
    let (runtime, _) = radarr_runtime(&db, &clock).await;
    let first = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert_eq!(
        first.message.as_deref(),
        Some(
            "Backlog search: 0 searched, 2 reached no indexer and wait (Lamb (2021), Last Night in Soho (2021)). \
             Stopped: the count for the run was reached; 2 more due."
        )
    );
    // Still never searched, but set aside: the next run takes the others.
    let second = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert_eq!(
        second.message.as_deref(),
        Some(
            "Backlog search: 0 searched, 2 reached no indexer and wait (Nightmare Alley (2021), The Holdovers (2023)). \
             Stopped: nothing else is due."
        )
    );
    // A week on, they are due again.
    clock.set(clock.now() + Duration::days(7));
    let third = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert!(
        third
            .message
            .as_deref()
            .unwrap()
            .contains("2 reached no indexer and wait (Lamb (2021)"),
        "{:?}",
        third.message
    );
    for movie in [61, 62, 70, 116] {
        assert_eq!(movie_searched_at(&db, movie).await, None);
    }
}

#[tokio::test]
async fn a_run_stops_when_no_indexer_is_enabled_for_automatic_search() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let db = radarr_db(&mock).await;
    exec(
        &db,
        "UPDATE movies SET last_search_time = NULL;
         UPDATE providers SET attributes = json_set(attributes, '$.enableAutomaticSearch', json('false'))
          WHERE kind = 'indexer';",
    )
    .await;
    let (runtime, _) = radarr_runtime(&db, &clock).await;
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert_eq!(model.status, CommandStatus::Completed, "{:?}", model.exception);
    assert_eq!(
        model.message.as_deref(),
        Some("Backlog search: 0 searched. Stopped: no indexer is enabled for automatic search; 4 more due.")
    );
    assert!(searched(&mock).is_empty());

    // Turned back on, the same movies are searched: the stopped run did
    // not set them aside.
    exec(
        &db,
        "UPDATE providers SET attributes = json_set(attributes, '$.enableAutomaticSearch', json('true'))
          WHERE kind = 'indexer';",
    )
    .await;
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert!(
        model
            .message
            .as_deref()
            .unwrap()
            .starts_with("Backlog search: 2 searched"),
        "{:?}",
        model.message
    );
}

#[tokio::test]
async fn the_scheduler_holds_the_first_run_after_the_start_and_keeps_radarr_five_minutes_on() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(RADARR_NOW);
    let start = clock.now();
    let db = radarr_db(&mock).await;
    // Overdue for a day when Unarr starts.
    db.call(move |conn| {
        conn.execute("DELETE FROM scheduled_tasks", [])?;
        store::providers::insert_scheduled_task(
            conn,
            &ScheduledTask {
                id: 0,
                type_name: backlog::TYPE_NAME.into(),
                interval_minutes: 60,
                last_execution: Some(start - Duration::days(1)),
                last_start_time: Some(start - Duration::days(1)),
            },
        )
    })
    .await
    .unwrap();
    let (runtime, _) = radarr_runtime(&db, &clock).await;
    let backlog_pushed = |runtime: &Runtime| {
        runtime
            .queue()
            .all()
            .into_iter()
            .filter(|c| c.body == CommandBody::BacklogSearch)
            .collect::<Vec<_>>()
    };
    for minutes in [1, 15, 19] {
        clock.set(start + Duration::minutes(minutes));
        runtime.tick_scheduler().await.unwrap();
        assert!(backlog_pushed(&runtime).is_empty(), "at {minutes} minutes");
    }
    // Fifteen minutes, plus Radarr's five.
    clock.set(start + Duration::minutes(20));
    runtime.tick_scheduler().await.unwrap();
    let pushed = backlog_pushed(&runtime);
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].trigger, CommandTrigger::Scheduled);
    // The task is listed as the UIs name it, and posted back by that name.
    assert_eq!(
        CommandBody::parse_for(
            Personality::Radarr,
            "BacklogSearch",
            &json!({"name": "BacklogSearch"})
        ),
        Some(CommandBody::BacklogSearch)
    );
    assert!(CommandBody::parse_for(Personality::Prowlarr, "BacklogSearch", &json!({})).is_none());
}

// --- Sonarr

const SONARR_NOW: &str = "2025-04-13T12:00:00Z";

#[tokio::test]
async fn a_sonarr_run_searches_a_season_once_for_all_its_missing_episodes() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(SONARR_NOW);
    let now = clock.now();
    let db = Db::open_in_memory().unwrap();
    unarr_import::sonarr::import(&fixtures_dir().join("sonarr/sonarr.db"), &db).expect("import fixture");
    let url = mock.url();
    let now_text = unarr_core::time::format_utc(now - Duration::days(1));
    let (a, b, c) = db
        .call(move |conn| {
            conn.execute(
                "DELETE FROM providers WHERE kind IN ('indexer', 'downloadClient')",
                [],
            )?;
            store::providers::insert_provider(conn, &indexer(20, "Newznab", &format!("{url}/newznab")))?;
            store::providers::insert_provider(conn, &indexer(21, "Torznab", &format!("{url}/torznab")))?;
            // Two aired episodes of one season without a file, and one of
            // another series; nothing else wanted.
            let rows: Vec<(i64, i64, i64)> = {
                let mut stmt = conn.prepare(
                    "SELECT id, series_id, season_number FROM episodes
                      WHERE episode_file_id = 0 AND season_number >= 1 AND air_date_utc < ?1
                      ORDER BY series_id, season_number, episode_number",
                )?;
                let rows = stmt.query_map([&now_text], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<Result<_, _>>()?
            };
            let (a, b) = rows
                .windows(2)
                .find(|w| (w[0].1, w[0].2) == (w[1].1, w[1].2))
                .map(|w| (w[0], w[1]))
                .expect("a season with two missing episodes");
            let c = *rows.iter().find(|r| r.1 != a.1).expect("another series");
            conn.execute("UPDATE episodes SET monitored = 0, last_search_time = NULL", [])?;
            conn.execute("UPDATE series SET monitored = 1", [])?;
            for (id, _, _) in [a, b, c] {
                conn.execute("UPDATE episodes SET monitored = 1 WHERE id = ?1", [id])?;
            }
            store::episodes::set_last_search_time(conn, &[c.0], now - Duration::days(30))?;
            Ok((a.0, b.0, c.0))
        })
        .await
        .unwrap();
    turn_on();
    unarr_core::indexers::shared().set_rate_limit(std::time::Duration::ZERO);
    let downloads = Arc::new(unarr_core::downloads::Downloads::new(
        db.clone(),
        DownloadClientService::new(db.clone()),
    ));
    let runtime = Runtime::new(db.clone(), downloads, clock.source(), Default::default())
        .await
        .unwrap();
    let (missing, cutoff) = db
        .call(move |conn| backlog::sonarr_items(conn, now, &HashSet::new()))
        .await
        .unwrap();
    assert_eq!(missing.iter().map(|i| i.id).collect::<Vec<_>>(), vec![a, b, c]);
    assert!(cutoff.is_empty());

    // One search per run for Sonarr: the season with both episodes, never
    // searched, before the other series' one, searched a month ago.
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Manual).await;
    assert_eq!(model.status, CommandStatus::Completed, "{:?}", model.exception);
    let message = model.message.unwrap();
    assert!(message.starts_with("Backlog search: 1 searched"), "{message}");
    assert!(
        message.ends_with("Stopped: the count for the run was reached; 1 more due."),
        "{message}"
    );
    let stamps = db
        .call(move |conn| store::episodes::list_episodes_by_ids(conn, &[a, b, c]))
        .await
        .unwrap();
    let at_of = |id: i64| stamps.iter().find(|e| e.id == id).unwrap().last_search_time;
    assert_eq!(at_of(a), Some(now));
    assert_eq!(at_of(b), Some(now));
    assert_eq!(at_of(c), Some(now - Duration::days(30)));
    // One season search per indexer, not one per episode.
    let searches = mock
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/api") && r.query.get("t").map(String::as_str) == Some("tvsearch"))
        .filter(|r| r.query.contains_key("ep"))
        .count();
    assert_eq!(searches, 0, "{:?}", mock.requests());

    // Next run: the other series.
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Scheduled).await;
    assert!(model
        .message
        .as_deref()
        .unwrap()
        .starts_with("Backlog search: 1 searched"));
    let stamps = db
        .call(move |conn| store::episodes::list_episodes_by_ids(conn, &[c]))
        .await
        .unwrap();
    assert_eq!(stamps[0].last_search_time, Some(now));
}

// --- Lidarr

const LIDARR_NOW: &str = "2026-11-11T17:00:00Z";

#[tokio::test]
async fn a_lidarr_run_searches_released_albums_and_leaves_the_unreleased_out_of_both_lists() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let clock = Clock::at(LIDARR_NOW);
    let now = clock.now();
    let db = Db::open_in_memory_for(Personality::Lidarr).unwrap();
    unarr_import::lidarr::import(&fixtures_dir().join("lidarr/lidarr.db"), &db).expect("import fixture");
    let url = mock.url();
    db.call(move |conn| {
        conn.execute(
            "DELETE FROM providers WHERE kind IN ('indexer', 'downloadClient')",
            [],
        )?;
        store::providers::insert_provider(conn, &indexer(30, "Newznab", &format!("{url}/music/empty")))?;
        conn.execute("UPDATE albums SET last_search_time = NULL", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let (missing, cutoff) = db
        .call(move |conn| backlog::lidarr_items(conn, now, &HashSet::new()))
        .await
        .unwrap();
    assert!(missing.len() >= 2, "{missing:?}");
    // An album with files below the cutoff, released next year: in the
    // cutoff list only once it is out, as the missing list already does.
    let first_missing = missing[0].id;
    let album = cutoff.first().map(|i| i.id).expect("an album below the cutoff");
    db.call(move |conn| {
        conn.execute(
            "UPDATE albums SET release_date = '2027-03-01 00:00:00Z' WHERE id = ?1",
            [album],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (_, later) = db
        .call(move |conn| backlog::lidarr_items(conn, now, &HashSet::new()))
        .await
        .unwrap();
    assert!(later.iter().all(|i| i.id != album), "{later:?}");
    // The queue's albums are left out.
    let excluded: HashSet<i64> = [first_missing].into();
    let (without, _) = db
        .call(move |conn| backlog::lidarr_items(conn, now, &excluded))
        .await
        .unwrap();
    assert!(without.iter().all(|i| i.id != first_missing));

    turn_on();
    let http = unarr_core::http::build(std::time::Duration::from_secs(10));
    let indexers: &'static IndexerClient = Box::leak(Box::new(IndexerClient::for_personality(
        http.clone(),
        Personality::Lidarr,
    )));
    indexers.set_rate_limit(std::time::Duration::ZERO);
    let downloads = Arc::new(MusicDownloads::new(
        db.clone(),
        DownloadClientService::with_client(db.clone(), http, LIDARR),
    ));
    let service = IndexerService::with_client(db.clone(), indexers);
    let side = MusicSide {
        downloads: downloads.clone(),
        search: MusicSearchService::new(db.clone(), service.clone()).with_queue(downloads.queue_source()),
        indexers: service,
        http: None,
        notification_http: None,
    };
    let runtime = Runtime::new_lidarr(db.clone(), side, clock.source(), Default::default())
        .await
        .unwrap();
    let model = run(&runtime, CommandBody::BacklogSearch, CommandTrigger::Manual).await;
    assert_eq!(model.status, CommandStatus::Completed, "{:?}", model.exception);
    let message = model.message.unwrap();
    assert!(message.starts_with("Backlog search: 2 searched"), "{message}");
    // The two searched first are the first two of the missing list, all
    // never searched, now stamped.
    let ids = [missing[0].id, missing[1].id];
    let albums = db
        .call(move |conn| unarr_core::music::store::albums_by_ids(conn, &ids))
        .await
        .unwrap();
    assert_eq!(albums.len(), 2);
    for album in albums {
        assert!(album.last_search_time.is_some(), "{} not stamped", album.title);
    }
}
