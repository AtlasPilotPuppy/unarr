//! Prowlarr's health and clean-up commands: an indexer that failed is
//! reported as the original reports it, with Prowlarr's wiki; the other
//! applications' checks stay out; the history clean-up keeps the
//! configured days.

use std::sync::Arc;

use chrono::{Duration, TimeZone, Utc};
use serde_json::json;
use unarr_core::commands::executor::{Clock, Runtime};
use unarr_core::health::CheckSet;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::service::Service;
use unarr_core::store;
use unarr_core::{Db, Personality};

fn indexer(id: i64, name: &str) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: name.into(),
        implementation: "Newznab".into(),
        config_contract: "NewznabSettings".into(),
        settings: json!({"baseUrl": "http://newznab.invalid", "apiPath": "/api", "apiKey": "key"}),
        tags: Vec::new(),
        attributes: json!({"enable": true, "priority": 25, "redirect": true, "appProfileId": 1, "downloadClientId": 0}),
    }
}

#[tokio::test]
async fn a_failing_indexer_is_reported_with_prowlarrs_wiki() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    db.call(|c| {
        store::providers::insert_provider(c, &indexer(1, "NZBgeek"))?;
        store::providers::insert_provider(c, &indexer(2, "NZBFinder"))?;
        Ok(())
    })
    .await
    .unwrap();
    let clock: Clock = Arc::new(move || now);
    let runtime = Runtime::new_prowlarr(db.clone(), None, None, clock, Default::default())
        .await
        .unwrap();
    let service = Service::new(db.clone(), reqwest::Client::new(), reqwest::Client::new());
    service.record_failure(1, Duration::zero(), now).await;
    runtime.check_health(CheckSet::All).await;
    let health = runtime.health();
    let status = health
        .iter()
        .find(|h| h.source == "IndexerStatusCheck")
        .expect("the indexer's failure reported");
    assert_eq!(status.message, "Indexers unavailable due to failures: NZBgeek");
    assert_eq!(
        status.wiki_url,
        "https://wiki.servarr.com/prowlarr/system#indexers-are-unavailable-due-to-failures"
    );
    // Only Prowlarr's checks run: no RSS or root folder ones of Sonarr.
    for check in &health {
        assert!(
            matches!(
                check.source,
                "IndexerStatusCheck"
                    | "IndexerLongTermStatusCheck"
                    | "IndexerDownloadClientCheck"
                    | "DownloadClientStatusCheck"
                    | "NotificationStatusCheck"
            ),
            "{} is not Prowlarr's",
            check.source
        );
    }
    // Every enabled indexer failing: all unavailable, an error.
    service.record_failure(2, Duration::zero(), now).await;
    runtime.check_health(CheckSet::Statuses).await;
    let health = runtime.health();
    let status = health.iter().find(|h| h.source == "IndexerStatusCheck").unwrap();
    assert_eq!(status.message, "All indexers are unavailable due to failures");
}

#[test]
fn the_history_clean_up_keeps_the_configured_days() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    db.call_blocking(move |c| {
        for (days, id) in [(40, 1), (20, 2), (1, 3)] {
            store::prowlarr::append_history(
                c,
                &store::prowlarr::HistoryRow {
                    id,
                    indexer_id: 1,
                    date: store::prowlarr::history_date(now - Duration::days(days)),
                    data: Default::default(),
                    event_type: Some(2),
                    download_id: None,
                    successful: true,
                },
            )?;
        }
        assert_eq!(unarr_core::prowlarr::housekeeping::clean_up_history(c, now)?, 1);
        store::config::set_config(c, "HistoryCleanupDays", "7")?;
        assert_eq!(unarr_core::prowlarr::housekeeping::clean_up_history(c, now)?, 1);
        store::config::set_config(c, "HistoryCleanupDays", "0")?;
        assert_eq!(unarr_core::prowlarr::housekeeping::clean_up_history(c, now)?, 0);
        Ok(())
    })
    .unwrap();
}

/// `ClearExpiredCache`, every five minutes: the scheduler pushes it once
/// its interval passed, it runs, and its last run moves, as the
/// original's does.
#[tokio::test]
async fn the_cache_clean_up_runs_every_five_minutes() {
    const TASK: &str = "NzbDrone.Core.Caching.ClearExpiredCacheCommand";
    let start = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let now = Arc::new(std::sync::Mutex::new(start));
    let at = now.clone();
    let clock: Clock = Arc::new(move || *at.lock().unwrap());
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let runtime = Runtime::new_prowlarr(db.clone(), None, None, clock, Default::default())
        .await
        .unwrap();
    runtime.set_prowlarr_service(Service::shared(
        db.clone(),
        reqwest::Client::new(),
        reqwest::Client::new(),
    ));
    let task = || async {
        db.call(|c| store::providers::list_scheduled_tasks(c))
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.type_name == TASK)
            .expect("the task")
    };
    assert_eq!(task().await.interval_minutes, 5);
    // Registered at the start: not due before five minutes.
    assert_eq!(runtime.tick_scheduler().await.unwrap(), 0);
    let later = start + Duration::minutes(5) + Duration::seconds(30);
    *now.lock().unwrap() = later;
    // With the messaging clean-up, the other five-minute task.
    assert_eq!(runtime.tick_scheduler().await.unwrap(), 2);
    let clear = runtime
        .queue()
        .all()
        .into_iter()
        .find(|c| c.body == unarr_core::commands::CommandBody::ClearExpiredCache)
        .expect("the task pushed");
    assert!(!clear.send_updates_to_client);
    while let Some(c) = runtime.queue().try_start(later) {
        runtime.execute(c).await;
    }
    assert_eq!(task().await.last_execution, Some(later));
    assert_eq!(runtime.tick_scheduler().await.unwrap(), 0);
}

/// What the local server was asked: path, user agent, body.
type Asked = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;

/// A local server for the Servarr services and the connections: `/time`
/// answers `time`, `/fail` a 500, anything else 200; every request is
/// kept.
async fn server(time: chrono::DateTime<Utc>) -> (String, Asked) {
    let asked: Asked = Default::default();
    let kept = asked.clone();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let kept = kept.clone();
        async move {
            let path = req.uri().path().to_string();
            let agent = req
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
            kept.lock()
                .unwrap()
                .push((path.clone(), agent, String::from_utf8_lossy(&body).into_owned()));
            match path.as_str() {
                "/prowlarr.servarr.com/v1/time" => (
                    axum::http::StatusCode::OK,
                    json!({"dateTimeUtc": time.to_rfc3339()}).to_string(),
                ),
                "/fail" => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, String::new()),
                _ => (axum::http::StatusCode::OK, String::new()),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, asked)
}

/// The user agent that tells Prowlarr's own client from the others.
const OWN_AGENT: &str = "Prowlarr-own-client-test";

/// A client of Prowlarr's own, told by its user agent. The process-wide
/// one is built first: it installs the TLS provider every client needs.
fn own_client() -> reqwest::Client {
    let _ = unarr_core::http::shared();
    reqwest::Client::builder().user_agent(OWN_AGENT).build().unwrap()
}

fn provider(
    kind: ProviderKind,
    id: i64,
    name: &str,
    implementation: &str,
    settings: serde_json::Value,
    attributes: serde_json::Value,
) -> Provider {
    Provider {
        kind,
        id,
        name: name.into(),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings,
        tags: Vec::new(),
        attributes,
    }
}

fn failing_since(
    since: chrono::DateTime<Utc>,
    now: chrono::DateTime<Utc>,
) -> store::provider_status::ProviderStatus {
    store::provider_status::ProviderStatus {
        initial_failure: Some(since),
        most_recent_failure: Some(since),
        escalation_level: 1,
        disabled_till: Some(now + Duration::hours(1)),
        last_rss_sync_release_info: None,
    }
}

/// Prowlarr 3.1's checks Unarr lacked: the applications' back-off, recent
/// and long, the VIP benefits ending and ended, the proxies in use that
/// fail their test, the system clock against the services'. Each reads as
/// the original's (`HealthCheck/Checks`, `en.json`).
#[tokio::test]
async fn the_originals_other_checks_report_as_it_does() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let (base, _) = server(Utc::now() - Duration::days(2)).await;
    // A port nothing listens on, for the proxy.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    db.call(move |c| {
        let soon = (now + Duration::days(3)).format("%Y-%m-%d").to_string();
        for (id, name, vip, enable) in [
            (1, "NZBgeek", soon.as_str(), true),
            (2, "NZBFinder", "2026-01-01", true),
            // Not enabled: not reported.
            (3, "DrunkenSlug", "2026-01-01", false),
        ] {
            let mut p = indexer(id, name);
            p.settings["vipExpiration"] = json!(vip);
            p.attributes["enable"] = json!(enable);
            store::providers::insert_provider(c, &p)?;
        }
        for (id, name, level) in [
            (1, "Sonarr", "fullSync"),
            (2, "Radarr", "addOnly"),
            (3, "Lidarr", "disabled"),
        ] {
            store::providers::insert_provider(
                c,
                &provider(
                    ProviderKind::Application,
                    id,
                    name,
                    name,
                    json!({"baseUrl": "http://app.invalid", "apiKey": "key", "prowlarrUrl": "http://p"}),
                    json!({"syncLevel": level}),
                ),
            )?;
        }
        let status = store::provider_status::upsert_provider_status;
        status(
            c,
            ProviderKind::Application,
            1,
            &failing_since(now - Duration::hours(1), now),
        )?;
        status(
            c,
            ProviderKind::Application,
            2,
            &failing_since(now - Duration::hours(7), now),
        )?;
        // Without a sync level it is not counted.
        status(
            c,
            ProviderKind::Application,
            3,
            &failing_since(now - Duration::hours(1), now),
        )?;
        let mut squid = provider(
            ProviderKind::IndexerProxy,
            1,
            "Squid",
            "Http",
            json!({"host": "127.0.0.1", "port": closed, "username": "", "password": ""}),
            json!({}),
        );
        squid.tags = vec![1];
        store::providers::insert_provider(c, &squid)?;
        // No tag: not in use, not tested.
        let mut idle = squid.clone();
        idle.id = 2;
        idle.name = "Idle".into();
        idle.tags = Vec::new();
        store::providers::insert_provider(c, &idle)?;
        Ok(())
    })
    .await
    .unwrap();
    let clock: Clock = Arc::new(move || now);
    let runtime = Runtime::new_prowlarr(db.clone(), None, None, clock, Default::default())
        .await
        .unwrap();
    runtime.set_upstreams(unarr_core::metadata::Upstreams::mock(&base));
    runtime.set_prowlarr_service(Service::shared(
        db.clone(),
        reqwest::Client::new(),
        reqwest::Client::new(),
    ));
    runtime.check_health(CheckSet::All).await;
    let health = runtime.health();
    let verdict = |source: &str| {
        health
            .iter()
            .find(|h| h.source == source)
            .unwrap_or_else(|| panic!("{source} in {health:#?}"))
            .clone()
    };
    use unarr_core::health::HealthType::{Error, Warning};
    let wiki = |fragment: &str| format!("https://wiki.servarr.com/prowlarr/system#{fragment}");
    for (source, kind, message, fragment) in [
        (
            "ApplicationStatusCheck",
            Warning,
            "Applications unavailable due to failures: Sonarr",
            "applications-are-unavailable-due-to-failures",
        ),
        (
            "ApplicationLongTermStatusCheck",
            Warning,
            "Applications unavailable due to failures for more than 6 hours: Radarr",
            "applications-are-unavailable-due-to-failures",
        ),
        (
            "IndexerVIPCheck",
            Warning,
            "Indexer VIP benefits expiring soon: NZBgeek",
            "indexer-vip-expiring",
        ),
        (
            "IndexerVIPExpiredCheck",
            Error,
            "Indexer VIP benefits have expired: NZBFinder",
            "indexer-vip-expired",
        ),
        (
            "IndexerProxyStatusCheck",
            Error,
            "All indexer proxies are unavailable due to failures",
            "indexer-proxies-are-unavailable-due-to-failures",
        ),
        (
            "SystemTimeCheck",
            Error,
            "System time is off by more than 1 day. Scheduled tasks may not run correctly until the time is corrected",
            "system-time-off",
        ),
    ] {
        let v = verdict(source);
        assert_eq!((v.kind, v.message.as_str()), (kind, message), "{source}");
        assert_eq!(v.wiki_url, wiki(fragment), "{source}");
    }
    assert!(!health.iter().any(|h| h.source == "IndexerCheck"));

    // Every application with a sync level failing: all unavailable.
    db.call(move |c| {
        store::provider_status::upsert_provider_status(
            c,
            ProviderKind::Application,
            2,
            &failing_since(now - Duration::hours(2), now),
        )
    })
    .await
    .unwrap();
    // A change of status runs the status checks.
    runtime.check_health(CheckSet::Statuses).await;
    let health = runtime.health();
    let status = health
        .iter()
        .find(|h| h.source == "ApplicationStatusCheck")
        .unwrap();
    assert_eq!(
        (status.kind, status.message.as_str()),
        (Error, "All applications are unavailable due to failures")
    );
    assert!(!health
        .iter()
        .any(|h| h.source == "ApplicationLongTermStatusCheck"));
}

/// `IndexerCheck`: no indexer enabled is an error, with the fragment made
/// from the message; the Health Issue goes out on Prowlarr's own client,
/// with its user agent, once the start's grace period is over.
#[tokio::test]
async fn no_indexer_enabled_is_sent_as_a_health_issue_on_prowlarrs_client() {
    let start = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let (base, asked) = server(Utc::now()).await;
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let hook = format!("{base}/hook");
    db.call(move |c| {
        store::providers::insert_provider(
            c,
            &provider(
                ProviderKind::Notification,
                1,
                "Hook",
                "Webhook",
                json!({"url": hook, "method": 1}),
                json!({"onHealthIssue": true, "includeHealthWarnings": true}),
            ),
        )
    })
    .await
    .unwrap();
    let now = Arc::new(std::sync::Mutex::new(start));
    let at = now.clone();
    let clock: Clock = Arc::new(move || *at.lock().unwrap());
    let client = own_client();
    let runtime = Runtime::new_prowlarr(db.clone(), Some(client), None, clock, Default::default())
        .await
        .unwrap();
    runtime.set_upstreams(unarr_core::metadata::Upstreams::mock(&base));
    runtime.check_health(CheckSet::All).await;
    let check = runtime
        .health()
        .into_iter()
        .find(|h| h.source == "IndexerCheck")
        .expect("no indexer reported");
    assert_eq!(
        check.message,
        "No indexers enabled, Prowlarr will not return search results"
    );
    assert_eq!(
        check.wiki_url,
        "https://wiki.servarr.com/prowlarr/system#no-indexers-enabled-prowlarr-will-not-return-search-results"
    );
    // Within the grace period nothing is sent.
    assert!(!asked.lock().unwrap().iter().any(|(p, _, _)| p == "/hook"));
    // Past it, the first command run sends what stands.
    let later = start + Duration::minutes(16);
    *now.lock().unwrap() = later;
    runtime.tick_scheduler().await.unwrap();
    if let Some(c) = runtime.queue().try_start(later) {
        runtime.execute(c).await;
    }
    let sent: Vec<(String, String, String)> = asked
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _, _)| p == "/hook")
        .cloned()
        .collect();
    let issue = sent
        .iter()
        .find(|(_, _, body)| body.contains("No indexers enabled"))
        .unwrap_or_else(|| panic!("no Health Issue in {sent:?}"));
    assert_eq!(issue.1, OWN_AGENT);
    let body: serde_json::Value = serde_json::from_str(&issue.2).unwrap();
    assert_eq!(body["eventType"], "Health");
    assert_eq!(body["level"], "error");
    assert_eq!(body["type"], "IndexerCheck");
}

/// What the lines traced go to, read back by the test.
#[derive(Clone, Default)]
struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A grab the connection cannot be told of is logged at Error, as the
/// original's `Handle(IndexerDownloadEvent)` logs it, and counts as the
/// connection's failure; it goes out on Prowlarr's client.
#[tokio::test]
async fn a_failed_grab_notification_is_logged_as_an_error() {
    use unarr_core::prowlarr::notifications::{GrabEvent, GrabTrigger};
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let (base, asked) = server(Utc::now()).await;
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    let url = format!("{base}/fail");
    db.call(move |c| {
        store::providers::insert_provider(
            c,
            &provider(
                ProviderKind::Notification,
                1,
                "Hook",
                "Webhook",
                json!({"url": url, "method": 1}),
                json!({"onGrab": true}),
            ),
        )
    })
    .await
    .unwrap();
    let clock: Clock = Arc::new(move || now);
    let client = own_client();
    let runtime = Runtime::new_prowlarr(db.clone(), Some(client), None, clock, Default::default())
        .await
        .unwrap();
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
        indexer: "NZBgeek".into(),
        size: Some(1024),
        categories: Vec::new(),
        genres: Vec::new(),
        flags: Vec::new(),
        publish_date: None,
    };
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    {
        let _guard = tracing::subscriber::set_default(subscriber);
        // A callsite whose interest another test cached meanwhile is asked again.
        tracing::callsite::rebuild_interest_cache();
        runtime.notifier().on_prowlarr_grab(&grab, now).await;
    }
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    let line = text
        .lines()
        .find(|l| l.contains("unable to send OnGrab notification"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains("ERROR"), "{line}");
    assert!(line.contains("notification=Hook"), "{line}");
    let sent = asked.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, OWN_AGENT);
    let status = db
        .call(|c| store::provider_status::provider_status(c, ProviderKind::Notification, 1))
        .await
        .unwrap();
    assert!(status.initial_failure.is_some());
}
