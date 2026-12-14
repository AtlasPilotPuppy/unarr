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
    let runtime = Runtime::new_prowlarr(db.clone(), clock, Default::default())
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
    let runtime = Runtime::new_prowlarr(db.clone(), clock, Default::default())
        .await
        .unwrap();
    runtime.set_prowlarr_service(Arc::new(Service::new(
        db.clone(),
        reqwest::Client::new(),
        reqwest::Client::new(),
    )));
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
