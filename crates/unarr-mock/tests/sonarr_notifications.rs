//! Sonarr's notifications where they part from the shared paths (#186):
//! Manual Interaction Required for a download without a series, Plex on
//! Series Add, and the Plex test of a server that cannot be reached.

use chrono::{DateTime, TimeZone, Utc};
use serde_json::json;
use unarr_core::decision::RemoteEpisode;
use unarr_core::downloadclients::{ClientKind, DownloadClientItem, ItemClientInfo};
use unarr_core::downloads::{TrackedDownload, TrackedDownloadState, TrackedDownloadStatus};
use unarr_core::mediafiles::events::{ImportEvent, ManualInteractionRequired};
use unarr_core::metadata::Upstreams;
use unarr_core::model::{Protocol, Provider, ProviderKind};
use unarr_core::notifications::{Identity, Notifier, TestOutcome};
use unarr_core::Db;
use unarr_mock::clients::PLEX_TOKEN;
use unarr_mock::{fixtures_dir, Mock};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap()
}

fn notification(id: i64, implementation: &str, settings: serde_json::Value, tags: Vec<i64>) -> Provider {
    Provider {
        kind: ProviderKind::Notification,
        id,
        name: format!("{implementation} {id}"),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings,
        tags,
        attributes: json!({"onManualInteractionRequired": true, "onSeriesAdd": true}),
    }
}

fn store(db: &Db, provider: Provider) {
    db.call_blocking(move |conn| unarr_core::store::providers::insert_provider(conn, &provider))
        .unwrap();
}

fn escalation(db: &Db, id: i64) -> i64 {
    db.call_blocking(move |conn| {
        unarr_core::store::provider_status::provider_status(conn, ProviderKind::Notification, id)
    })
    .unwrap()
    .escalation_level
}

/// A completed download whose release parsed but names no series in the
/// library: `message.Episode` is there, `message.Episode.Series` is null.
fn blocked_without_series() -> ImportEvent {
    let mut item = DownloadClientItem::new(
        ItemClientInfo {
            protocol: Protocol::Usenet,
            kind: ClientKind::Sabnzbd,
            id: 1,
            name: "SABnzbd".into(),
            remove_completed_downloads: true,
            has_post_import_category: false,
        },
        "SABnzbd_nzo_unknown",
        "Unknown.Show.S01E01.1080p.WEB.H264-GROUP",
    );
    item.total_size = 1_395_864_371;
    let release = unarr_core::indexers::rss::ReleaseInfo {
        title: item.title.clone(),
        ..Default::default()
    };
    let mut remote = RemoteEpisode::new(release);
    remote.parsed = unarr_core::parser::parse_title(&item.title);
    let mut tracked = TrackedDownload {
        download_client: 1,
        item,
        import_item: None,
        state: TrackedDownloadState::ImportBlocked,
        status: TrackedDownloadStatus::Ok,
        remote: Some(remote),
        status_messages: Vec::new(),
        protocol: Protocol::Usenet,
        indexer: None,
        added: None,
        is_trackable: true,
        has_notified_manual_interaction_required: true,
    };
    tracked.warn("Unknown Series");
    ImportEvent::ManualInteractionRequired(Box::new(ManualInteractionRequired {
        tracked,
        release: None,
    }))
}

/// `NotificationService.Handle(ManualInteractionRequiredEvent)` with no
/// series: the connections without tags send it (Discord's embed with no
/// title, URL or links; the webhook's payload without `series`); one with
/// tags throws in `ShouldHandleSeries` and records a failure.
#[tokio::test]
async fn manual_interaction_without_a_series_goes_to_untagged_connections() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let db = Db::open_in_memory().unwrap();
    let discord = json!({"webHookUrl": format!("{}/discord/api/webhooks/100/fixturetoken", mock.url()), "manualInteractionFields": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]});
    store(&db, notification(1, "Discord", discord.clone(), Vec::new()));
    store(
        &db,
        notification(
            2,
            "Webhook",
            json!({"url": format!("{}/webhook", mock.url()), "method": 1}),
            Vec::new(),
        ),
    );
    store(&db, notification(3, "Discord", discord, vec![1]));
    let notifier = Notifier::new(db.clone(), Identity::default(), now());

    notifier
        .on_import_events(&[blocked_without_series()], now())
        .await;

    let sent: Vec<serde_json::Value> = mock
        .requests()
        .iter()
        .filter(|r| r.path.starts_with("/discord/") || r.path == "/webhook")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let embed = &sent.iter().find(|b| b.get("embeds").is_some()).unwrap()["embeds"][0];
    assert_eq!(embed["description"], "Manual interaction needed");
    for absent in ["title", "url"] {
        assert!(embed.get(absent).is_none_or(|v| v.is_null()), "{embed}");
    }
    let names: Vec<&str> = embed["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"Links"), "{names:?}");
    assert!(names.contains(&"Download"), "{names:?}");
    let webhook = sent.iter().find(|b| b.get("eventType").is_some()).unwrap();
    assert_eq!(webhook["eventType"], "ManualInteractionRequired");
    assert!(webhook.get("series").is_none_or(|v| v.is_null()), "{webhook}");
    assert_eq!(webhook["downloadId"], "SABnzbd_nzo_unknown");

    assert_eq!((escalation(&db, 1), escalation(&db, 2)), (0, 0));
    assert_eq!(escalation(&db, 3), 1);
}

/// `PlexServer.OnSeriesAdd` -> `UpdateIfEnabled`: plex.tv pinged, the
/// series queued, its section refreshed when the queue is processed.
#[tokio::test]
async fn plex_is_updated_on_series_add() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let db = Db::open_in_memory().unwrap();
    let settings =
        json!({"host": "127.0.0.1", "port": mock.port(), "authToken": PLEX_TOKEN, "updateLibrary": true});
    store(&db, notification(1, "PlexServer", settings, Vec::new()));
    let notifier = Notifier::new(db, Identity::default(), now());
    notifier.set_upstreams(Upstreams::mock(&mock.url()));
    let series = unarr_core::decision::testing::series(1, "The Pitt", 1);

    notifier.on_series_add(&series, now()).await;
    let paths = || mock.requests().into_iter().map(|r| r.path).collect::<Vec<_>>();
    assert_eq!(paths(), ["/plex.tv/api/v2/ping"]);
    notifier.process_queue(now()).await;
    assert!(paths().iter().any(|p| p == "/library/sections"), "{:?}", paths());
}

/// `PlexServerService.Test` of a server that refuses the connection: the
/// `HttpRequestException` is no `PlexException`, so the test says "Unable
/// to connect to Plex Media Server" with the .NET message as detail.
#[tokio::test]
async fn plex_test_of_an_unreachable_server() {
    let mock = Mock::start(fixtures_dir(), 0).await.unwrap();
    let db = Db::open_in_memory().unwrap();
    let notifier = Notifier::new(db, Identity::default(), now());
    notifier.set_upstreams(Upstreams::mock(&mock.url()));
    let def = unarr_core::notifications::NotificationDefinition::from_provider(&notification(
        1,
        "PlexServer",
        json!({"host": "127.0.0.1", "port": 1, "authToken": PLEX_TOKEN}),
        Vec::new(),
    ));
    let TestOutcome::Failures(failures) = notifier.test(&def, now()).await else {
        panic!("not a validation failure");
    };
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].property_name, "Host");
    assert_eq!(
        failures[0].error_message,
        "Unable to connect to Plex Media Server"
    );
    assert_eq!(
        failures[0].detailed_description.as_deref(),
        Some("Connection refused (127.0.0.1:1)")
    );
}
