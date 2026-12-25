//! Emby and Jellyfin against what `MediaBrowserService.cs` and
//! `MediaBrowserProxy.cs` of the pinned versions send for the same events.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::custom_script_tests::{episodes, file, series};
use super::far_end::{connection, escalation, notifier, notifier_over, now, FarEnd};
use super::{media_browser, *};
use crate::health::HealthType;
use crate::mediafiles::events::{EpisodeFileDeleted, EpisodeFileRenamed, EpisodeImported};
use crate::mediafiles::local::LocalEpisode;
use crate::movies::notifications::custom_script_tests as movies;
use crate::movies::notifications::MovieNotifier;
use crate::music::custom_script::tests as music;
use crate::music::notifications::MusicNotifier;
use crate::Personality;

fn settings(far_end: &FarEnd, more: Value) -> Value {
    let mut settings = json!({
        "host": "127.0.0.1", "port": far_end.port, "useSsl": false, "urlBase": "", "apiKey": "key",
        "notify": false, "updateLibrary": true, "mapFrom": "", "mapTo": "",
    });
    for (key, value) in more.as_object().unwrap() {
        settings[key] = value.clone();
    }
    settings
}

/// A server with these items, that takes everything else.
async fn server(items: Value) -> FarEnd {
    let items = json!({"Items": items, "TotalRecordCount": 1}).to_string();
    FarEnd::new(move |line| {
        if line.starts_with("GET ") {
            (200, items.clone())
        } else {
            (204, String::new())
        }
    })
    .await
}

/// The updates sent, `path` and `updateType` of each.
fn updates(far_end: &FarEnd) -> Vec<(String, Value)> {
    far_end
        .requests()
        .iter()
        .filter(|r| r.line == "POST /Library/Media/Updated")
        .map(|r| {
            let body: Value = serde_json::from_str(&r.body).unwrap();
            let update = &body["updates"][0];
            (
                update["path"].as_str().unwrap().to_string(),
                update["updateType"].clone(),
            )
        })
        .collect()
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

fn check() -> HealthCheck {
    HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing root folder: /music".into(),
        wiki_url: String::new(),
    }
}

fn imported() -> ImportEvent {
    ImportEvent::EpisodeImported(Box::new(EpisodeImported {
        local: LocalEpisode {
            series: Some(series()),
            episodes: episodes(),
            ..LocalEpisode::default()
        },
        file: file(None),
        old_files: Vec::new(),
        new_download: true,
        client: None,
        download_id: None,
    }))
}

fn deleted() -> ImportEvent {
    ImportEvent::EpisodeFileDeleted(Box::new(EpisodeFileDeleted {
        series: series(),
        episodes: episodes(),
        file: file(None),
        reason: DeleteReason::Manual,
    }))
}

#[tokio::test]
async fn an_import_updates_the_paths_the_server_has() {
    let far_end = server(json!([
        {"Name": "Another", "Path": "/media/another", "ProviderIds": {"Tvdb": "1007"}},
        {"Name": "Firefly", "Path": "/media/by-name", "ProviderIds": {"Tvdb": "9"}},
        {"Name": "Twice", "Path": "/media/another", "ProviderIds": {"Imdb": "tt0303461"}},
        {"Name": "Odd", "Path": "/media/odd", "ProviderIds": {"Tvdb": "abc", "TvMaze": "180"}},
    ]))
    .await;
    let n = notifier(
        "Sonarr",
        &far_end,
        connection("MediaBrowser", settings(&far_end, json!({})), FLAGS),
    );
    n.on_import_events(&[imported()], now()).await;
    // Nothing until the queue is processed.
    assert!(far_end.requests().is_empty());
    n.process_queue(now()).await;
    let requests = far_end.requests();
    let lines: Vec<&str> = requests.iter().map(|r| r.line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "GET /Items?recursive=true&includeItemTypes=Series&fields=Path%2CProviderIds&years=2002",
            "POST /Library/Media/Updated",
            "POST /Library/Media/Updated",
            "POST /Library/Media/Updated",
        ]
    );
    for r in &requests {
        assert_eq!(r.header("x-mediabrowser-token"), Some("key"));
        assert_eq!(r.header("authorization"), Some("MediaBrowser Token=\"key\""));
    }
    assert_eq!(requests[1].header("content-type"), Some("application/json"));
    assert_eq!(
        requests[1].body,
        "{\n  \"updates\": [\n    {\n      \"path\": \"/media/another\",\n      \"updateType\": \"Created\"\n    }\n  ]\n}"
    );
    let path =
        |i: usize| serde_json::from_str::<Value>(&requests[i].body).unwrap()["updates"][0]["path"].clone();
    // The server's by id, each once, then the series' own; none by name.
    assert_eq!([path(2), path(3)], ["/media/odd", "/data/tv/Firefly"]);
    // What was sent is off the queue.
    n.process_queue(now()).await;
    assert!(far_end.requests().is_empty());
    assert_eq!(escalation(&n).await, 0);
}

#[tokio::test]
async fn a_path_is_found_by_name_and_mapped() {
    let far_end = server(json!([
        {"Name": "Firefly", "Path": "/media/by-name", "ProviderIds": {}},
        {"Name": "firefly", "Path": "/media/other-case"},
    ]))
    .await;
    let mapped = settings(
        &far_end,
        json!({"mapFrom": "/data/tv/", "mapTo": "/shared/shows"}),
    );
    let n = notifier("Sonarr", &far_end, connection("MediaBrowser", mapped, FLAGS));
    n.on_import_events(&[imported()], now()).await;
    n.process_queue(now()).await;
    assert_eq!(
        updates(&far_end),
        [
            ("/media/by-name".to_string(), json!("Created")),
            ("/shared/shows/Firefly".to_string(), json!("Created")),
        ]
    );
}

/// An item waits once; the kind of its update is named when there is one.
#[tokio::test]
async fn updates_of_one_series_are_merged() {
    let far_end = server(json!([])).await;
    let n = notifier(
        "Sonarr",
        &far_end,
        connection("MediaBrowser", settings(&far_end, json!({})), FLAGS),
    );
    n.on_import_events(&[imported(), imported()], now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), [("/data/tv/Firefly".into(), json!("Created"))]);
    n.on_import_events(&[imported(), deleted()], now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), [("/data/tv/Firefly".into(), Value::Null)]);

    let renamed = ImportEvent::SeriesRenamed {
        series_id: 7,
        renamed: vec![EpisodeFileRenamed {
            series: series(),
            file: file(None),
            episodes: episodes(),
            original_path: "/data/tv/Firefly/a.mkv".into(),
        }],
    };
    n.on_import_events(&[renamed], now()).await;
    n.process_queue(now()).await;
    assert_eq!(
        updates(&far_end),
        [("/data/tv/Firefly".into(), json!("Modified"))]
    );
    // Whether the files went or not.
    n.on_series_delete(&[series()], false, now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), [("/data/tv/Firefly".into(), json!("Deleted"))]);
    n.on_series_add(&series(), now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), [("/data/tv/Firefly".into(), json!("Created"))]);
}

#[tokio::test]
async fn messages_go_to_the_administrators() {
    let far_end = server(json!([])).await;
    let messages = settings(
        &far_end,
        json!({"notify": true, "updateLibrary": false, "urlBase": "/emby"}),
    );
    let n = notifier("Sonarr", &far_end, connection("MediaBrowser", messages, FLAGS));
    n.on_import_events(&[imported(), deleted()], now()).await;
    n.on_series_delete(&[series()], false, now()).await;
    n.on_health_issue(&check(), now()).await;
    n.process_queue(now()).await;
    let requests = far_end.requests();
    assert!(requests
        .iter()
        .all(|r| r.line == "POST /emby/Notifications/Admin"));
    assert_eq!(
        requests[0].body,
        "{\n  \"name\": \"Sonarr - Episode Downloaded\",\n  \
         \"description\": \"Firefly - 1x01x02 - The Train Job + Bushwhacked, part 2 [WEBDL-1080p v2]\",\n  \
         \"imageUrl\": \"https://raw.github.com/Sonarr/Sonarr/develop/Logo/64.png\"\n}"
    );
    let names: Vec<Value> = requests
        .iter()
        .map(|r| serde_json::from_str::<Value>(&r.body).unwrap()["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            "Sonarr - Episode Downloaded",
            "Sonarr - Episode Deleted",
            "Sonarr - Series Deleted",
            "Sonarr - Health Check Failure",
        ]
    );
}

/// A server that refuses the message fails the connection, and the update
/// is not queued; one that refuses the update only leaves a warning.
#[tokio::test]
async fn a_refused_message_leaves_the_update_out() {
    let far_end = FarEnd::new(|_| (404, String::new())).await;
    let both = settings(&far_end, json!({"notify": true}));
    let n = notifier("Sonarr", &far_end, connection("MediaBrowser", both, FLAGS));
    n.on_import_events(&[imported()], now()).await;
    assert_eq!(escalation(&n).await, 1);
    assert_eq!(far_end.requests().len(), 1);
    n.process_queue(now()).await;
    assert!(far_end.requests().is_empty());

    let update = connection("MediaBrowser", settings(&far_end, json!({})), FLAGS);
    let n = notifier("Sonarr", &far_end, update);
    n.on_import_events(&[imported()], now()).await;
    n.process_queue(now()).await;
    assert_eq!(far_end.requests().len(), 1);
    assert_eq!(escalation(&n).await, 0);
}

#[tokio::test]
async fn radarrs_events_update_the_movie() {
    use crate::movies::import::events::{MovieFileDeleted, MovieImportEvent, MovieImported};
    use crate::movies::import::local::LocalMovie;

    let far_end = server(json!([
        {"Name": "x", "Path": "/media/x", "ProviderIds": {"Tmdb": "16320"}},
    ]))
    .await;
    let connection = connection(
        "MediaBrowser",
        settings(&far_end, json!({})),
        crate::movies::notifications::FLAGS,
    );
    let n = MovieNotifier::new(Arc::new(notifier("Radarr", &far_end, connection)));
    let movie = movies::movie();
    let own = "/data/movies/Serenity (2005)";
    let imported = MovieImportEvent::Imported(Box::new(MovieImported {
        local: LocalMovie {
            movie: Some(movie.clone()),
            ..LocalMovie::default()
        },
        file: movies::file(None),
        old_files: Vec::new(),
        new_download: true,
        client: None,
        download_id: None,
    }));
    n.on_import_events(&[imported], now()).await;
    n.process_queue(now()).await;
    let requests = far_end.requests();
    assert_eq!(
        requests[0].line,
        "GET /Items?recursive=true&includeItemTypes=Movie&fields=Path%2CProviderIds&years=2005"
    );
    assert_eq!(requests.len(), 3);

    let both = |update: Value| {
        [
            ("/media/x".to_string(), update.clone()),
            (own.to_string(), update),
        ]
    };
    let renamed = MovieImportEvent::MovieRenamed {
        movie_id: movie.id,
        renamed: vec![movies::renamed(&movie, movies::file(None), "a.mkv")],
    };
    n.on_import_events(&[renamed], now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), both(json!("Modified")));

    let deleted = MovieImportEvent::FileDeleted(Box::new(MovieFileDeleted {
        file: movies::file(None),
        movie: movie.clone(),
        reason: DeleteReason::Manual,
    }));
    n.on_import_events(&[deleted], now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), both(json!("Deleted")));

    let movies = [movie];
    n.on_movies_added(&movies, now()).await;
    n.on_movies_deleted(&movies, &HashMap::new(), false, now()).await;
    n.process_queue(now()).await;
    assert!(far_end.requests().is_empty());
    n.on_movies_deleted(&movies, &HashMap::new(), true, now()).await;
    n.process_queue(now()).await;
    assert_eq!(updates(&far_end), both(json!("Deleted")));
}

/// Lidarr's own: under `/mediabrowser`, at once, for each media folder and
/// with the word `music` where a path should be.
#[tokio::test]
async fn lidarrs_events_update_every_folder() {
    use crate::music::import::events::MusicImportEvent;

    let far_end = server(json!([{"Name": "Music"}, {"Name": "Movies"}])).await;
    let connection = connection(
        "MediaBrowser",
        settings(&far_end, json!({"notify": true})),
        crate::music::notifications::FLAGS,
    );
    let db = music::library_with(vec![connection]);
    let base = Arc::new(notifier_over(db.clone(), "Lidarr", &far_end));
    let n = MusicNotifier::new(base.clone());
    let downloads = crate::music::downloads::MusicDownloads::new(
        db.clone(),
        crate::downloadclients::DownloadClientService::new(db),
    );
    let import = MusicImportEvent::AlbumImported(Box::new(music::import(
        vec![music::file(31, "/music/a.flac")],
        vec![],
        false,
    )));
    n.on_import_events(&[import], &downloads, now()).await;
    let requests = far_end.requests();
    let lines: Vec<&str> = requests.iter().map(|r| r.line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "POST /mediabrowser/Notifications/Admin",
            "GET /mediabrowser/Library/MediaFolders",
            "POST /mediabrowser/Library/Media/Updated",
        ]
    );
    assert!(requests.iter().all(|r| r.header("authorization").is_none()));
    let body = |i: usize| serde_json::from_str::<Value>(&requests[i].body).unwrap();
    assert_eq!(
        body(0),
        json!({
            "name": "Lidarr - Album Downloaded",
            "description": "Artist - Album (1 Tracks Imported)",
            "imageUrl": "https://raw.github.com/lidarr/Lidarr/develop/Logo/64.png",
        })
    );
    let one = json!({"path": "music", "updateType": "Created"});
    assert_eq!(body(2), json!({"updates": [one, one]}));

    // A rename has no message; new tags have no update.
    let changes = vec![
        ("Title", Some("Old".to_string()), Some("New".to_string())),
        ("Year", None, Some(" ".to_string())),
    ];
    let events = [
        MusicImportEvent::ArtistRenamed {
            artist_id: 7,
            renamed: vec![(music::file(31, "/music/b.flac"), "/music/a.flac".into())],
        },
        MusicImportEvent::TrackFileRetagged(Box::new(music::retagged(false, changes))),
    ];
    n.on_import_events(&events, &downloads, now()).await;
    let requests = far_end.requests();
    let lines: Vec<&str> = requests.iter().map(|r| r.line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "GET /mediabrowser/Library/MediaFolders",
            "POST /mediabrowser/Library/Media/Updated",
            "POST /mediabrowser/Notifications/Admin",
        ]
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body["name"], "Lidarr - Track File Tags Updated");
    assert_eq!(
        body["description"],
        "/music/a.flac:\nTitle: Old ? New\nYear: <missing> ? <missing>"
    );
    base.on_health_issue(&check(), now()).await;
    assert_eq!(far_end.requests().len(), 1);

    // Without folders, the whole library.
    let empty = server(json!([])).await;
    let quiet = settings(&empty, json!({}));
    media_browser::on_music_event(&base, &quiet, Some(("T", "m")), true)
        .await
        .unwrap();
    let lines: Vec<String> = empty.requests().into_iter().map(|r| r.line).collect();
    assert_eq!(
        lines,
        [
            "GET /mediabrowser/Library/MediaFolders",
            "POST /mediabrowser/Library/Refresh"
        ]
    );
    // An update not asked for is none, unlike in the others.
    let mut unset = quiet;
    unset.as_object_mut().unwrap().remove("updateLibrary");
    media_browser::on_music_event(&base, &unset, None, true)
        .await
        .unwrap();
    assert!(empty.requests().is_empty());
}

#[tokio::test]
async fn the_test_blames_the_setting_the_original_blames() {
    let run = |app: &'static str, notify: bool, status: fn(&str) -> u16| async move {
        let far_end = FarEnd::new(move |line| (status(line), "{}".into())).await;
        let chosen = settings(&far_end, json!({"notify": notify}));
        let n = notifier(app, &far_end, connection("MediaBrowser", chosen.clone(), &[]));
        let outcome = media_browser::test(&n, &chosen).await;
        (outcome, far_end)
    };
    let failure = |property: &str, message: &str| [(property.to_string(), message.to_string())];

    let (outcome, far_end) = run("Radarr", false, |_| 200).await;
    assert!(failures(outcome).is_empty());
    let lines: Vec<String> = far_end.requests().into_iter().map(|r| r.line).collect();
    assert_eq!(lines, ["GET /System/Configuration"]);

    let (outcome, far_end) = run("Radarr", true, |_| 200).await;
    assert!(failures(outcome).is_empty());
    let body: Value = serde_json::from_str(&far_end.requests()[1].body).unwrap();
    assert_eq!(body["name"], "Test from Radarr");
    assert_eq!(
        body["description"],
        "Success! MediaBrowser has been successfully configured!"
    );

    let (outcome, _far_end) = run("Sonarr", true, |_| 401).await;
    assert_eq!(failures(outcome), failure("ApiKey", "API Key is invalid"));
    let (outcome, _far_end) = run(
        "Sonarr",
        true,
        |line| if line.starts_with("GET") { 200 } else { 404 },
    )
    .await;
    assert_eq!(
        failures(outcome),
        failure(
            "Notify",
            "Unable to send notification to Emby. If you're using Jellyfin disable 'Send Notifications'"
        )
    );
    let (outcome, far_end) = run("Sonarr", false, |_| 500).await;
    assert_eq!(
        failures(outcome),
        failure(
            "Host",
            &format!(
                "Unable to send test message: HTTP request failed: [500:InternalServerError] [GET] at \
                 [{}/System/Configuration]",
                far_end.url
            )
        )
    );

    // Lidarr sends the message whatever the setting, and passes an error.
    let (outcome, far_end) = run("Lidarr", false, |_| 500).await;
    assert!(failures(outcome).is_empty());
    let requests = far_end.requests();
    assert_eq!(requests[0].line, "POST /mediabrowser/Notifications/Admin");
    let (outcome, _far_end) = run("Lidarr", false, |_| 401).await;
    assert_eq!(failures(outcome), failure("ApiKey", "API Key is incorrect"));
}

#[test]
fn the_settings_are_checked_by_the_originals_rules() {
    let rules = |v: Value| -> Vec<(String, String)> {
        media_browser::Settings::from_value(&v)
            .validate(Personality::Sonarr)
            .into_iter()
            .map(|f| (f.property_name, f.error_message))
            .collect()
    };
    let properties = |v: Value| -> Vec<String> { rules(v).into_iter().map(|(p, _)| p).collect() };
    assert!(rules(json!({"host": "jellyfin", "apiKey": "k", "mapFrom": "/a", "mapTo": "/b"})).is_empty());
    assert_eq!(
        rules(json!({"host": "jellyfin", "apiKey": ""})),
        [("ApiKey".to_string(), "'Api Key' must not be empty.".to_string())]
    );
    assert_eq!(
        properties(json!({"host": "", "apiKey": "k", "mapTo": "/b"})),
        ["Host", "Host", "MapFrom"]
    );
    assert_eq!(
        properties(json!({"host": "jellyfin", "apiKey": "k", "mapFrom": "/a", "urlBase": "http://jellyfin"})),
        ["MapTo", "UrlBase"]
    );
    // What was never saved has the original's defaults.
    let defaults = media_browser::Settings::from_value(&json!({}));
    assert_eq!(
        (defaults.port, defaults.update_library, defaults.notify),
        (8096, true, false)
    );
}
