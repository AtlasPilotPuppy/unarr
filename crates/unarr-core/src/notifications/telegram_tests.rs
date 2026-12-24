//! Telegram against what `Telegram.cs` and `TelegramProxy.cs` of the
//! pinned versions send for the same events, in the four applications.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::custom_script_tests::{episodes, file, quality, remote, series, tracked};
use super::far_end::{connection, escalation, notifier, notifier_over, now, FarEnd};
use super::{telegram, *};
use crate::health::HealthType;
use crate::mediafiles::events::{
    DownloadCompleted, EpisodeFileDeleted, EpisodeImported, ManualInteractionRequired,
};
use crate::mediafiles::local::LocalEpisode;
use crate::movies::notifications::custom_script_tests as movies;
use crate::movies::notifications::MovieNotifier;
use crate::music::custom_script::tests as music;
use crate::music::notifications::{DownloadFailedInfo, MusicNotifier};
use crate::prowlarr::notifications::{GrabEvent, GrabTrigger};
use crate::Personality;

fn settings(more: Value) -> Value {
    let mut settings = json!({
        "botToken": "1234567:not_a-Token", "chatId": "-100200300", "topicId": null, "sendSilently": false,
        "includeAppNameInTitle": false, "includeInstanceNameInTitle": false, "metadataLinks": [],
    });
    for (key, value) in more.as_object().unwrap() {
        settings[key] = value.clone();
    }
    settings
}

fn check() -> HealthCheck {
    HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing root folder: /data/tv".into(),
        wiki_url: String::new(),
    }
}

async fn telegram() -> FarEnd {
    FarEnd::new(|_| (200, r#"{"ok":true,"result":{}}"#.into())).await
}

/// The texts the far end received.
fn texts(far_end: &FarEnd) -> Vec<String> {
    far_end.requests().iter().map(|r| r.form("text")).collect()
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

/// `HttpUtility.HtmlEncode`, as .NET gave them.
#[test]
fn html_is_encoded_as_dotnet_does() {
    for (text, encoded) in [
        ("a<b>&\"'c", "a&lt;b&gt;&amp;&quot;&#39;c"),
        (
            "é ñ ÿ \u{a0} \u{9f} € 日本 – …",
            "&#233; &#241; &#255; &#160; \u{9f} € 日本 – …",
        ),
        ("😀 𝕏", "&#128512; &#120143;"),
        ("\u{7f}\u{80}\u{ff}\u{100}", "\u{7f}\u{80}&#255;\u{100}"),
        ("a/b`=", "a/b`="),
    ] {
        assert_eq!(telegram::html_encode(text), encoded);
    }
}

#[tokio::test]
async fn the_request_is_the_originals_form() {
    let far_end = telegram().await;
    let chosen = settings(json!({
        "topicId": 7, "sendSilently": true, "includeAppNameInTitle": true,
        "includeInstanceNameInTitle": true, "metadataLinks": [1, 0],
    }));
    let n = notifier(
        "Sonarr",
        &far_end,
        connection("Telegram", chosen, &["onSeriesAdd"]),
    );
    let mut one = series();
    one.title = "Tom & Jerry+".into();
    n.on_series_add(&one, now()).await;
    let requests = far_end.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].line,
        "POST /api.telegram.org/bot1234567:not_a-Token/sendmessage"
    );
    assert_eq!(
        requests[0].header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        requests[0].body,
        "chat_id=-100200300&parse_mode=HTML&text=%3Cb%3ESonarr%20-%20Series%20Added%20-%20Sonarr%204K%3C%2Fb%3E%0A\
         Tom%20%26amp%3B%20Jerry%2B%0A\
         %3Ca%20href%3D%22http%3A%2F%2Fwww.thetvdb.com%2F%3Ftab%3Dseries%26id%3D1007%22%3ETVDb%3C%2Fa%3E%0A\
         %3Ca%20href%3D%22https%3A%2F%2Fwww.imdb.com%2Ftitle%2Ftt0303461%22%3EIMDb%3C%2Fa%3E%0A\
         &disable_notification=True&message_thread_id=7"
    );
    // What is not set is sent too, empty or `False`.
    let plain = connection("Telegram", settings(json!({})), &["onSeriesAdd"]);
    notifier("Sonarr", &far_end, plain)
        .on_series_add(&one, now())
        .await;
    let body = &far_end.requests()[0].body;
    assert!(
        body.ends_with("&disable_notification=False&message_thread_id="),
        "{body}"
    );
}

/// The links in the order they were chosen, without those the series or
/// the movie has no id for.
#[tokio::test]
async fn links_are_the_originals() {
    let far_end = telegram().await;
    let all = connection(
        "Telegram",
        settings(json!({"metadataLinks": [3, 2, 1, 0]})),
        &["onSeriesAdd"],
    );
    let n = notifier("Sonarr", &far_end, all);
    n.on_series_add(&series(), now()).await;
    let mut bare = series();
    (bare.tvdb_id, bare.tv_maze_id, bare.imdb_id) = (0, 0, Some(" ".into()));
    n.on_series_add(&bare, now()).await;
    assert_eq!(
        texts(&far_end),
        [
            "<b>Series Added</b>\nFirefly\n\
             <a href=\"http://trakt.tv/search/tvdb/1007?id_type=show\">Trakt</a>\n\
             <a href=\"http://www.tvmaze.com/shows/180/_\">TVMaze</a>\n\
             <a href=\"http://www.thetvdb.com/?tab=series&id=1007\">TVDb</a>\n\
             <a href=\"https://www.imdb.com/title/tt0303461\">IMDb</a>\n",
            "<b>Series Added</b>\nFirefly\n",
        ]
    );

    let all = connection(
        "Telegram",
        settings(json!({"metadataLinks": [0, 1, 2]})),
        &["onMovieAdded"],
    );
    let n = MovieNotifier::new(Arc::new(notifier("Radarr", &far_end, all)));
    let mut bare = movies::movie();
    (bare.metadata.tmdb_id, bare.metadata.imdb_id) = (0, None);
    n.on_movies_added(&[movies::movie(), bare], now()).await;
    assert_eq!(
        texts(&far_end),
        [
            "<b>Movie Added</b>\nSerenity added to library\n\
             <a href=\"https://www.themoviedb.org/movie/16320\">TMDb</a>\n\
             <a href=\"https://www.imdb.com/title/tt0379786\">IMDb</a>\n\
             <a href=\"https://trakt.tv/movies/tt0379786\">Trakt</a>\n",
            "<b>Movie Added</b>\nSerenity added to library\n",
        ]
    );
}

fn grab_client(personality: Personality) -> DownloadClientDefinition {
    let sab = Provider {
        kind: ProviderKind::DownloadClient,
        ..connection("Sabnzbd", json!({"host": "sab.test", "port": 8080}), &[])
    };
    DownloadClientDefinition::from_provider(crate::downloadclients::App::of(personality), &sab).unwrap()
}

#[tokio::test]
async fn sonarrs_events_read_as_the_originals() {
    let far_end = telegram().await;
    let n = notifier(
        "Sonarr",
        &far_end,
        connection("Telegram", settings(json!({"metadataLinks": [0]})), FLAGS),
    );
    const LINK: &str = "<a href=\"https://www.imdb.com/title/tt0303461\">IMDb</a>\n";
    let anime = series();
    let mut standard = series();
    standard.series_type = SeriesType::Standard;
    let mut daily = series();
    daily.series_type = SeriesType::Daily;
    let first = vec![episodes().remove(0)];

    let mut grabbed = remote("Firefly.S01E01E02.PROPER.1080p.WEB-DL.x264-GROUP");
    grabbed.series = Some(Arc::new(standard.clone()));
    grabbed.episodes = episodes().into();
    n.on_grab(&grabbed, &grab_client(Personality::Sonarr), None, now())
        .await;
    assert_eq!(
        texts(&far_end),
        [format!(
            "<b>Episode Grabbed</b>\nFirefly - 1x01x02 - The Train Job + Bushwhacked, part 2 [WEBDL-1080p Proper]\n{LINK}"
        )]
    );

    // The file is a second version: `v2` for an anime.
    let imported = |series: &Series, episodes: &[Episode]| {
        ImportEvent::EpisodeImported(Box::new(EpisodeImported {
            local: LocalEpisode {
                series: Some(series.clone()),
                episodes: episodes.to_vec(),
                ..LocalEpisode::default()
            },
            file: file(None),
            old_files: Vec::new(),
            new_download: true,
            client: None,
            download_id: None,
        }))
    };
    let events = [imported(&anime, &episodes()), imported(&daily, &first)];
    n.on_import_events(&events, now()).await;
    assert_eq!(
        texts(&far_end),
        [
            format!("<b>Episode Downloaded</b>\nFirefly - 1x01x02 - The Train Job + Bushwhacked, part 2 [WEBDL-1080p v2]\n{LINK}"),
            format!("<b>Episode Downloaded</b>\nFirefly - 2002-09-20 - The Train Job [WEBDL-1080p Proper]\n{LINK}"),
        ]
    );

    // A whole season is named by its number; Telegram's title is that of a
    // download.
    let completed = |title: &str, episodes: Vec<Episode>| {
        let mut remote = remote(title);
        remote.series = Some(Arc::new(standard.clone()));
        remote.episodes = episodes.into();
        ImportEvent::DownloadCompleted(Box::new(DownloadCompleted {
            tracked: TrackedDownload {
                remote: Some(remote),
                ..tracked()
            },
            series_id: 7,
            files: vec![file(None)],
            release: None,
        }))
    };
    let events = [
        completed("Firefly.S01.1080p.WEB-DL.x264-GROUP", episodes()),
        completed("Firefly.S01E01.1080p.WEB-DL.x264-GROUP", first),
    ];
    n.on_import_events(&events, now()).await;
    assert_eq!(
        texts(&far_end),
        [
            format!("<b>Episode Downloaded</b>\nFirefly - Season 1 [WEBDL-1080p]\n{LINK}"),
            format!("<b>Episode Downloaded</b>\nFirefly - 1x01 - The Train Job [WEBDL-1080p]\n{LINK}"),
        ]
    );

    let mut waiting = remote("Firefly.S01E01E02.1080p.WEB-DL.x264-GROUP");
    waiting.series = Some(Arc::new(standard.clone()));
    waiting.episodes = episodes().into();
    let waits = |remote: Option<RemoteEpisode>| {
        ImportEvent::ManualInteractionRequired(Box::new(ManualInteractionRequired {
            tracked: TrackedDownload { remote, ..tracked() },
            release: None,
        }))
    };
    let title = tracked().item.title;
    let events = [
        ImportEvent::EpisodeFileDeleted(Box::new(EpisodeFileDeleted {
            series: standard.clone(),
            episodes: episodes(),
            file: file(None),
            reason: DeleteReason::Manual,
        })),
        waits(Some(waiting)),
        waits(Some(remote("Unknown.S01E01.1080p.WEB-DL-GROUP"))),
    ];
    n.on_import_events(&events, now()).await;
    n.on_series_delete(std::slice::from_ref(&standard), true, now())
        .await;
    n.on_series_delete(&[standard], false, now()).await;
    n.on_health_issue(&check(), now()).await;
    n.on_health_restored(&check(), now()).await;
    let update = ApplicationUpdateMessage::new("Sonarr", "0.1.0", "0.2.0");
    n.on_application_update(&update, now()).await;
    assert_eq!(
        texts(&far_end),
        [
            format!("<b>Episode Deleted</b>\nFirefly - 1x01x02 - The Train Job + Bushwhacked, part 2 [WEBDL-1080p Proper]\n{LINK}"),
            format!("<b>Manual Interaction</b>\nFirefly - 1x01x02 - The Train Job + Bushwhacked, part 2 [WEBDL-1080p]\n{LINK}"),
            format!("<b>Manual Interaction</b>\n{title}\n"),
            format!("<b>Series Deleted</b>\nFirefly - Series removed and all files were deleted\n{LINK}"),
            format!("<b>Series Deleted</b>\nFirefly - Series removed, files were not deleted\n{LINK}"),
            "<b>Health Check Failure</b>\nMissing root folder: /data/tv\n".into(),
            "<b>Health Check Restored</b>\nThe following issue is now resolved: Missing root folder: /data/tv\n".into(),
            "<b>Application Updated</b>\nSonarr updated from 0.1.0 to 0.2.0\n".into(),
        ]
    );
    assert_eq!(escalation(&n).await, 0);
}

#[tokio::test]
async fn radarrs_events_read_as_the_originals() {
    use crate::movies::decision::testing::{release as release_info, remote};
    use crate::movies::import::events::{MovieFileDeleted, MovieFileRenamed};
    use crate::movies::import::events::{MovieImportEvent, MovieImported, MovieManualInteractionRequired};
    use crate::movies::import::local::{DeletedMovieFile, LocalMovie};

    let far_end = telegram().await;
    let connection = connection(
        "Telegram",
        settings(json!({"metadataLinks": [1]})),
        crate::movies::notifications::FLAGS,
    );
    let n = MovieNotifier::new(Arc::new(notifier("Radarr", &far_end, connection)));
    const LINK: &str = "<a href=\"https://www.imdb.com/title/tt0379786\">IMDb</a>\n";
    const PAGE: &str = "https://www.imdb.com/title/tt0379786/";
    let movie = movies::movie();
    let grabbed = remote(
        release_info("Serenity.2005.1080p.BluRay.x264-GROUP", now()),
        &movie,
        quality(7, 1),
    );
    n.on_grab(&grabbed, &grab_client(Personality::Radarr), None, now())
        .await;
    let imported = |old_files: Vec<DeletedMovieFile>| {
        MovieImportEvent::Imported(Box::new(MovieImported {
            local: LocalMovie {
                movie: Some(movie.clone()),
                ..LocalMovie::default()
            },
            file: movies::file(None),
            old_files,
            new_download: true,
            client: None,
            download_id: None,
        }))
    };
    let renamed: Vec<MovieFileRenamed> = vec![movies::renamed(&movie, movies::file(None), "a.mkv")];
    let mut unknown = grabbed.clone();
    unknown.movie = None;
    let waits = |remote| {
        MovieImportEvent::ManualInteractionRequired(Box::new(MovieManualInteractionRequired {
            tracked: movies::tracked(Some(remote)),
            release: None,
        }))
    };
    let events = [
        imported(Vec::new()),
        imported(vec![DeletedMovieFile {
            file: movies::file(None),
            recycle_bin_path: None,
        }]),
        // A rename is told to nobody here.
        MovieImportEvent::MovieRenamed {
            movie_id: movie.id,
            renamed,
        },
        MovieImportEvent::FileDeleted(Box::new(MovieFileDeleted {
            file: movies::file(None),
            movie: movie.clone(),
            reason: DeleteReason::Upgrade,
        })),
        waits(grabbed),
        waits(unknown),
    ];
    n.on_import_events(&events, now()).await;
    let movies = [movie];
    n.on_movies_added(&movies, now()).await;
    n.on_movies_deleted(&movies, &HashMap::new(), true, now()).await;
    n.on_movies_deleted(&movies, &HashMap::new(), false, now()).await;
    n.on_health_issue(&check(), now()).await;
    n.on_health_restored(&check(), now()).await;
    let update = ApplicationUpdateMessage::new("Radarr", "0.1.0", "0.2.0");
    n.on_application_update(&update, now()).await;
    assert_eq!(
        texts(&far_end),
        [
            format!("<b>Movie Grabbed</b>\nSerenity (2005) [Bluray-1080p] {PAGE}\n{LINK}"),
            format!("<b>Movie Downloaded</b>\nSerenity (2005) [Bluray-1080p Proper] {PAGE}\n{LINK}"),
            format!("<b>Movie Upgraded</b>\nSerenity (2005) [Bluray-1080p Proper] {PAGE}\n{LINK}"),
            format!("<b>Movie File Deleted</b>\nSerenity (2005) [Bluray-1080p Proper] {PAGE}\n{LINK}"),
            format!("<b>Manual Interaction</b>\nSerenity (2005) [Bluray-1080p] {PAGE}\n"),
            "<b>Manual Interaction</b>\nSerenity.2005.1080p-GROUP\n".into(),
            format!("<b>Movie Added</b>\nSerenity added to library\n{LINK}"),
            format!("<b>Movie Deleted</b>\nSerenity - Movie removed and all files were deleted\n{LINK}"),
            format!("<b>Movie Deleted</b>\nSerenity - Movie removed, files were not deleted\n{LINK}"),
            "<b>Health Check Failure</b>\nMissing root folder: /data/tv\n".into(),
            "<b>Health Check Restored</b>\nThe following issue is now resolved: Missing root folder: /data/tv\n".into(),
            "<b>Application Updated</b>\nRadarr updated from 0.1.0 to 0.2.0\n".into(),
        ]
    );
}

/// Lidarr's and Prowlarr's messages end with the text, and know neither
/// links nor the instance's name.
#[tokio::test]
async fn lidarrs_events_read_as_the_originals() {
    use crate::music::import::events::{ImportIncomplete, MusicImportEvent};

    let far_end = telegram().await;
    let connection = connection(
        "Telegram",
        settings(json!({"includeAppNameInTitle": true})),
        crate::music::notifications::FLAGS,
    );
    let db = music::library_with(vec![connection]);
    let base = Arc::new(notifier_over(db.clone(), "Lidarr", &far_end));
    let n = MusicNotifier::new(base.clone());
    let artist = music::artist();
    let remote = music::remote("Artist-Album-PROPER-CD-FLAC-2009-GROUP", vec![music::album()]);
    n.on_grab(&music::grab_info(&remote, None), now()).await;
    let events = [
        MusicImportEvent::AlbumImported(Box::new(music::import(
            vec![music::file(31, "/music/a.flac"), music::file(32, "/music/b.flac")],
            vec![],
            false,
        ))),
        MusicImportEvent::AlbumImportIncomplete(Box::new(ImportIncomplete {
            artist_id: 7,
            album_ids: vec![11],
            item: tracked().item,
            status_messages: Vec::new(),
            release_title: "Artist-Album".into(),
            quality: quality(6, 1),
            release_group: None,
            indexer: None,
        })),
        MusicImportEvent::ArtistRenamed {
            artist_id: 7,
            renamed: vec![(music::file(31, "/music/b.flac"), "/music/a.flac".into())],
        },
        MusicImportEvent::TrackFileRetagged(Box::new(music::retagged(false, Vec::new()))),
    ];
    let downloads = crate::music::downloads::MusicDownloads::new(
        db.clone(),
        crate::downloadclients::DownloadClientService::new(db),
    );
    n.on_import_events(&events, &downloads, now()).await;
    let failed = DownloadFailedInfo {
        artist_id: Some(7),
        download_id: None,
        download_client: None,
        quality: quality(6, 1),
        source_title: "Artist-Album".into(),
        message: "Failed download detected".into(),
    };
    n.on_download_failure(&failed, now()).await;
    n.on_artist_add(7, now()).await;
    n.on_artist_delete(&artist, true, now()).await;
    n.on_album_delete(&music::album(), &artist, false, now()).await;
    base.on_health_issue(&check(), now()).await;
    base.on_health_restored(&check(), now()).await;
    let title = tracked().item.title;
    assert_eq!(
        texts(&far_end),
        [
            "<b>Lidarr - Album Grabbed</b>\nArtist - Album - [FLAC Proper]".to_string(),
            "<b>Lidarr - Album Downloaded</b>\nArtist - Album (2 Tracks Imported)".into(),
            format!("<b>Lidarr - Import Failed</b>\nLidarr failed to Import all tracks for {title}"),
            "<b>Lidarr - Download Failed</b>\nFailed download detected".into(),
            "<b>Lidarr - Artist Added</b>\nArtist".into(),
            "<b>Lidarr - Artist Deleted</b>\nFranz Ferdinand - Artist removed and all files were deleted".into(),
            "<b>Lidarr - Album Deleted</b>\nTonight: Franz Ferdinand - Album removed, files were not deleted".into(),
            "<b>Lidarr - Health Check Failure</b>\nMissing root folder: /data/tv".into(),
            "<b>Lidarr - Health Check Restored</b>\nThe following issue is now resolved: Missing root folder: /data/tv".into(),
        ]
    );
}

#[tokio::test]
async fn prowlarrs_events_read_as_the_originals() {
    let far_end = telegram().await;
    let n = notifier(
        "Prowlarr",
        &far_end,
        connection("Telegram", settings(json!({})), &["onGrab", "onHealthIssue"]),
    );
    let grab = GrabEvent {
        indexer_id: 1,
        indexer_tags: Vec::new(),
        successful: true,
        source: "Sonarr".into(),
        host: "sonarr".into(),
        redirect: false,
        trigger: GrabTrigger::Api,
        download_client: None,
        download_client_type: None,
        download_id: None,
        title: "Show.S01E01.1080p".into(),
        indexer: "Indexer".into(),
        size: None,
        categories: Vec::new(),
        genres: Vec::new(),
        flags: Vec::new(),
        publish_date: None,
    };
    n.on_prowlarr_grab(&grab, now()).await;
    n.on_health_issue(&check(), now()).await;
    assert_eq!(
        texts(&far_end),
        [
            "<b>Release Grabbed</b>\nShow.S01E01.1080p grabbed by Sonarr from Indexer",
            "<b>Health Check Failure</b>\nMissing root folder: /data/tv",
        ]
    );
}

/// A refusal counts against the connection, as any failed send does.
#[tokio::test]
async fn a_refused_message_is_a_failure() {
    let far_end = FarEnd::new(|_| (400, r#"{"ok":false,"description":"Bad Request: x"}"#.into())).await;
    let n = notifier(
        "Sonarr",
        &far_end,
        connection("Telegram", settings(json!({})), &["onSeriesAdd"]),
    );
    n.on_series_add(&series(), now()).await;
    assert_eq!(escalation(&n).await, 1);
    let e = telegram::send(&n, &settings(json!({})), "T", "m")
        .await
        .unwrap_err();
    assert!(
        e.starts_with("HTTP request failed: [400:BadRequest] [POST] at [") && e.ends_with(": Bad Request: x"),
        "{e}"
    );
}

#[tokio::test]
async fn the_test_blames_the_setting_the_original_blames() {
    let refusal = |code: u16, description: &str| {
        let body = json!({"ok": false, "error_code": code, "description": description}).to_string();
        move |_: &str| (code, body.clone())
    };
    for (app, body, site) in [
        (
            "Sonarr",
            "This is a test message from Sonarr\n<a href=\"https://sonarr.tv\">Sonarr.tv</a>\n",
            "Sonarr - Test Notification - Sonarr 4K",
        ),
        (
            "Radarr",
            "This is a test message from Radarr\n<a href=\"https://radarr.video\">Radarr.video</a>\n",
            "Radarr - Test Notification - Radarr 4K",
        ),
        (
            "Lidarr",
            "This is a test message from Lidarr",
            "Lidarr - Test Notification",
        ),
        (
            "Prowlarr",
            "This is a test message from Prowlarr",
            "Prowlarr - Test Notification",
        ),
    ] {
        let localized = matches!(app, "Sonarr" | "Radarr");
        let named = settings(json!({"includeAppNameInTitle": true, "includeInstanceNameInTitle": localized}));
        let send = |far_end: &FarEnd| {
            let n = notifier(app, far_end, connection("Telegram", named.clone(), &[]));
            let named = named.clone();
            async move { telegram::test(&n, &named).await }
        };
        let far_end = telegram().await;
        assert!(failures(send(&far_end).await).is_empty());
        assert_eq!(texts(&far_end), [format!("<b>{site}</b>\n{body}")]);

        for (description, property) in [
            ("Bad Request: chat not found", "ChatId"),
            (
                "Bad Request: group chat was upgraded to a supergroup chat",
                "ChatId",
            ),
            ("Bad Request: message thread not found", "TopicId"),
            ("Bad Request: message text is empty", "BotToken"),
        ] {
            let far_end = FarEnd::new(refusal(400, description)).await;
            let message = if localized {
                format!("Unable to connect: {description}")
            } else {
                description.to_string()
            };
            assert_eq!(
                failures(send(&far_end).await),
                [(property.to_string(), message)],
                "{app}"
            );
        }

        let far_end = FarEnd::new(refusal(401, "Unauthorized")).await;
        let message = if localized {
            format!(
                "Unable to connect: HTTP request failed: [401:Unauthorized] [POST] at \
                 [{}/api.telegram.org/bot1234567:not_a-Token/sendmessage]",
                far_end.url
            )
        } else {
            "Unable to send test message".into()
        };
        assert_eq!(
            failures(send(&far_end).await),
            [("BotToken".to_string(), message)],
            "{app}"
        );

        // An answer that is not Telegram's cannot be read.
        let far_end = FarEnd::new(|_| (400, "<html>".into())).await;
        assert!(matches!(send(&far_end).await, TestOutcome::Error(_)), "{app}");
    }
}

#[test]
fn the_settings_are_checked_by_the_originals_rules() {
    let rules = |personality, more: Value| -> Vec<(String, String)> {
        telegram::Settings::from_value(&settings(more))
            .validate(personality)
            .into_iter()
            .map(|f| (f.property_name, f.error_message))
            .collect()
    };
    let failure = |property: &str, message: &str| (property.to_string(), message.to_string());
    let sonarr = Personality::Sonarr;
    assert!(rules(sonarr, json!({"topicId": 2, "metadataLinks": [0, 1, 2, 3]})).is_empty());
    assert_eq!(
        rules(
            sonarr,
            json!({"botToken": "", "chatId": " ", "topicId": 1, "metadataLinks": [4, 0, -1]})
        ),
        [
            failure("BotToken", "'Bot Token' must not be empty."),
            failure("ChatId", "'Chat Id' must not be empty."),
            failure("TopicId", "Topic ID must be greater than 1 or empty"),
            failure("MetadataLinks", "MetadataLink is not valid: 4"),
            failure("MetadataLinks", "MetadataLink is not valid: -1"),
        ]
    );
    // Radarr has three sites.
    assert_eq!(
        rules(Personality::Radarr, json!({"metadataLinks": [2, 3]})),
        [failure("MetadataLinks", "MetadataLink is not valid: 3")]
    );
}
