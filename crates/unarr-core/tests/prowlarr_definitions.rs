//! Prowlarr's definitions over time: the daily update lays the Servarr
//! server's package over the `Definitions` folder (decision 7, the server
//! as the original uses it), and the health checks name the Cardigann
//! indexers whose definition is gone or moved to C#.

use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use serde_json::json;
use unarr_core::commands::executor::{Clock, Runtime};
use unarr_core::commands::DefinitionHooks;
use unarr_core::health::CheckSet;
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::store;
use unarr_core::{Db, Personality};

fn cardigann(id: i64, name: &str, file: &str) -> Provider {
    Provider {
        kind: ProviderKind::Indexer,
        id,
        name: name.into(),
        implementation: "Cardigann".into(),
        config_contract: "CardigannSettings".into(),
        settings: json!({"definitionFile": file, "extraFieldData": {}}),
        tags: Vec::new(),
        attributes: json!({"enable": true, "priority": 25, "redirect": false, "appProfileId": 1, "downloadClientId": 0}),
    }
}

fn package() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut buf);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("unarrtest.yml", options).unwrap();
        zip.write_all(b"id: unarrtest\nname: Unarr Test\n").unwrap();
        zip.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn the_update_fills_the_folder_and_the_checks_follow_it() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    db.call(|c| {
        store::providers::insert_provider(c, &cardigann(1, "LimeTorrents", "limetorrents"))?;
        store::providers::insert_provider(c, &cardigann(2, "Unarr Test", "unarrtest"))?;
        store::providers::insert_provider(c, &cardigann(3, "HDBits (yml)", "hdbits"))?;
        // A native indexer the original marks obsolete.
        let mut rarbg = cardigann(4, "Rarbg", "");
        rarbg.implementation = "Rarbg".into();
        rarbg.config_contract = "RarbgSettings".into();
        store::providers::insert_provider(c, &rarbg)?;
        Ok(())
    })
    .await
    .unwrap();
    // The Servarr server, played by a local one.
    let zip = package();
    let app = axum::Router::new().route(
        "/indexers.prowlarr.com/master/12/package.zip",
        axum::routing::get(move || {
            let zip = zip.clone();
            async move { zip }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = std::env::temp_dir().join(format!("unarr-definitions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let clock: Clock = Arc::new(move || now);
    let runtime = Runtime::new_prowlarr(db.clone(), None, None, clock, Default::default())
        .await
        .unwrap();
    runtime.set_upstreams(unarr_core::metadata::Upstreams::mock(&base));
    let updates = Arc::new(AtomicUsize::new(0));
    let seen = updates.clone();
    runtime.set_definition_hooks(DefinitionHooks {
        dir: dir.clone(),
        http: reqwest::Client::new(),
        updated: Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
    });

    // Before the update: the test definition is nowhere.
    runtime.check_health(CheckSet::All).await;
    let health = runtime.health();
    let missing = health
        .iter()
        .find(|h| h.source == "IndexerNoDefinitionCheck")
        .expect("the missing definition reported");
    assert_eq!(
        missing.message,
        "Indexers have no definition and will not work: Unarr Test, HDBits (yml). Please remove and (or) re-add to Prowlarr."
    );
    assert_eq!(
        missing.wiki_url,
        "https://wiki.servarr.com/prowlarr/system#indexers-have-no-definition"
    );
    let outdated = health
        .iter()
        .find(|h| h.source == "OutdatedDefinitionCheck")
        .expect("the blocklisted definition reported");
    assert_eq!(
        outdated.message,
        "Indexers are obsolete or have been updated: HDBits (yml), Rarbg. Please remove and (or) re-add to Prowlarr"
    );

    // The daily task, as the scheduler runs it.
    runtime.update_definitions().await;
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    assert!(dir.join("unarrtest.yml").is_file());
    runtime.check_health(CheckSet::All).await;
    let health = runtime.health();
    let missing = health
        .iter()
        .find(|h| h.source == "IndexerNoDefinitionCheck")
        .unwrap();
    assert_eq!(
        missing.message,
        "Indexers have no definition and will not work: HDBits (yml). Please remove and (or) re-add to Prowlarr.",
        "the definition the update brought is found"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_failed_update_leaves_the_folder_and_the_parsed_definitions_alone() {
    let now = Utc.with_ymd_and_hms(2026, 12, 2, 18, 0, 0).unwrap();
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    // The server answers 500 first, then half a package.
    let calls = Arc::new(AtomicUsize::new(0));
    let served = calls.clone();
    let zip = package();
    let app = axum::Router::new().route(
        "/indexers.prowlarr.com/master/12/package.zip",
        axum::routing::get(move || {
            let n = served.fetch_add(1, Ordering::SeqCst);
            let half = zip[..zip.len() / 2].to_vec();
            async move {
                if n == 0 {
                    (axum::http::StatusCode::INTERNAL_SERVER_ERROR, Vec::new())
                } else {
                    (axum::http::StatusCode::OK, half)
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = std::env::temp_dir().join(format!("unarr-definitions-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("unarrtest.yml"), "id: unarrtest\nname: Before\n").unwrap();
    let clock: Clock = Arc::new(move || now);
    let runtime = Runtime::new_prowlarr(db.clone(), None, None, clock, Default::default())
        .await
        .unwrap();
    runtime.set_upstreams(unarr_core::metadata::Upstreams::mock(&base));
    let updates = Arc::new(AtomicUsize::new(0));
    let seen = updates.clone();
    runtime.set_definition_hooks(DefinitionHooks {
        dir: dir.clone(),
        http: reqwest::Client::new(),
        updated: Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }),
    });
    for _ in 0..2 {
        runtime.update_definitions().await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2, "both asked the server");
    assert_eq!(updates.load(Ordering::SeqCst), 0, "neither counts as an update");
    assert_eq!(
        std::fs::read_to_string(dir.join("unarrtest.yml")).unwrap(),
        "id: unarrtest\nname: Before\n"
    );
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "no partial file left"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
