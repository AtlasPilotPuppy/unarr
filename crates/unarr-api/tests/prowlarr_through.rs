//! Milestone 5b's exit, end to end: Unarr's Sonarr and Radarr, in this
//! process, search and grab through Unarr's Prowlarr over HTTP, as their
//! indexers point at it (`http://prowlarr:9696/{id}/`, the address the
//! applications' sync wrote and the import keeps; here the alias is the
//! loopback and the port a free one). Prowlarr's indexers are the
//! fixture's, answered by the mock; nothing leaves the machine.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::indexers::request::{SearchCriteria, SearchKind, SearchMode, SeriesIds};
use unarr_core::indexers::{IndexerClient, IndexerDefinition, IndexerKind, NewznabSettings};
use unarr_core::{Db, Personality};

const API_KEY: &str = "0123456789abcdef0123456789abcdef";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/prowlarr")
}

/// Unarr's Prowlarr on the fixture, serving on a free port, its indexers
/// at the mock.
async fn prowlarr(root: &Path, mock: &unarr_mock::Mock) -> (AppState, SocketAddr) {
    let dir = fixture_dir();
    let db = Db::open_in_memory_for(Personality::Prowlarr).expect("in-memory db");
    std::fs::create_dir_all(root).expect("test folder");
    let copy = root.join("prowlarr.db");
    std::fs::copy(dir.join("prowlarr.db"), &copy).expect("fixture copy");
    unarr_import::prowlarr::import(&copy, &db).expect("import fixture");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), Personality::Prowlarr.default_port())
        .expect("config.xml");
    let settings = Settings::from_host_config(host, Personality::Prowlarr);
    let app_data = root.join("appdata");
    std::fs::create_dir_all(app_data.join("logs")).expect("app data");
    let state = AppState::new(
        Personality::Prowlarr,
        db,
        settings,
        RuntimeInfo::detect(app_data),
        LogBuffer::new(),
    );
    state.prowlarr().set_upstream(Some(mock.url()));
    state.prowlarr().set_rate_limit(std::time::Duration::ZERO);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let address = listener.local_addr().expect("address");
    let app = unarr_api::router(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .expect("serve");
    });
    (state, address)
}

/// An indexer of the application pointing at Prowlarr's indexer `id`, as
/// the sync writes it.
fn through(kind: IndexerKind, address: SocketAddr, id: i64, categories: &[i64]) -> IndexerDefinition {
    IndexerDefinition {
        id,
        name: format!("Prowlarr {id}"),
        kind,
        settings: NewznabSettings {
            base_url: format!("http://{address}/{id}/"),
            api_path: "/api".into(),
            api_key: API_KEY.into(),
            categories: categories.to_vec(),
            ..NewznabSettings::default()
        },
        enable_rss: true,
        enable_automatic_search: true,
        enable_interactive_search: true,
        priority: 25,
        download_client_id: 0,
        season_search_maximum_single_episode_age: 0,
        tags: Vec::new(),
    }
}

#[tokio::test]
async fn sonarr_and_radarr_search_and_grab_through_prowlarr() {
    let root = std::env::temp_dir().join(format!("unarr-prowlarr-through-{}", std::process::id()));
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .expect("mock");
    let (state, address) = prowlarr(&root, &mock).await;

    let before = state
        .db()
        .call(|c| Ok(c.query_row("SELECT MAX(id) FROM history", [], |r| r.get::<_, i64>(0))?))
        .await
        .expect("the fixture's history");

    // Sonarr, over its own HTTP client and under its own name.
    let http = unarr_core::http::Clients::new(Personality::Sonarr).client;
    let sonarr = IndexerClient::for_personality(http.clone(), Personality::Sonarr);
    sonarr.set_rate_limit(std::time::Duration::ZERO);
    let nzbgeek = through(IndexerKind::Newznab, address, 1, &[5030, 5040]);
    let rss = sonarr
        .fetch_recent(&nzbgeek, None)
        .await
        .expect("Sonarr's RSS through Prowlarr");
    assert!(!rss.releases.is_empty(), "the RSS brings the indexer's releases");
    let criteria = SearchCriteria {
        series: SeriesIds {
            tvdb_id: 448176,
            ..SeriesIds::default()
        },
        scene_titles: vec!["The Pitt".into()],
        mode: SearchMode::Default,
        kind: SearchKind::SingleEpisode {
            season: 1,
            episode: 1,
        },
    };
    let found = sonarr
        .search(&nzbgeek, &criteria, false)
        .await
        .expect("Sonarr's search through Prowlarr");
    let first = found.first().expect("an episode found");
    assert_eq!(first.title, "The.Pitt.S01E01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX");
    // The link is Prowlarr's, protected; the grab follows it to the NZB.
    let link = first.download_url.clone().expect("a download link");
    assert!(
        link.starts_with(&format!("http://{address}/1/download?apikey=")),
        "{link}"
    );
    let grabbed = http.get(&link).send().await.expect("the grab");
    assert!(grabbed.status().is_success());
    let nzb = grabbed.text().await.expect("the NZB");
    assert!(nzb.contains("<nzb"), "an NZB through Prowlarr's redirect");

    // A torrent indexer: the file comes through Prowlarr itself.
    let therarbg = through(IndexerKind::Torznab, address, 23, &[5030, 5040]);
    let torrents = sonarr
        .search(&therarbg, &criteria, false)
        .await
        .expect("a torrent search");
    let link = torrents
        .first()
        .and_then(|r| r.download_url.clone())
        .expect("a torrent link");
    let file = http
        .get(&link)
        .send()
        .await
        .expect("the torrent")
        .bytes()
        .await
        .expect("bytes");
    assert!(
        unarr_core::torrent::info_hash(&file).is_some(),
        "a torrent file served by Prowlarr"
    );

    // Radarr, its movie search.
    let radarr = IndexerClient::for_personality(
        unarr_core::http::Clients::new(Personality::Radarr).client,
        Personality::Radarr,
    );
    radarr.set_rate_limit(std::time::Duration::ZERO);
    let movies = through(IndexerKind::Newznab, address, 1, &[2000, 2040]);
    let criteria = unarr_core::movies::request::MovieSearchCriteria {
        tmdb_id: 840430,
        imdb_id: Some("tt14849194".into()),
        year: 2021,
        scene_titles: vec!["Nightmare Alley".into()],
    };
    let found = radarr
        .search_movie(&movies, &criteria, false)
        .await
        .expect("Radarr's search through Prowlarr");
    assert!(!found.is_empty(), "the movie found");

    // Prowlarr's history names each client by its user agent.
    let history = state
        .db()
        .call(|c| unarr_core::store::prowlarr::history_since(c, chrono::DateTime::UNIX_EPOCH, None))
        .await
        .expect("history");
    let history: Vec<_> = history.into_iter().filter(|h| h.id > before).collect();
    let sources: Vec<&str> = history.iter().filter_map(|h| h.data_value("source")).collect();
    assert!(sources.contains(&"Sonarr"), "{sources:?}");
    assert!(sources.contains(&"Radarr"), "{sources:?}");
    let grabs = history
        .iter()
        .filter(|h| h.event_type == Some(1) && h.data_value("source") == Some("Sonarr"))
        .count();
    assert_eq!(grabs, 2, "the NZB and the torrent grabbed by Sonarr");
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
}

/// A grab runs the *Custom Script* connections before the download is
/// answered, and a client that gives up on a slow script does not keep the
/// grab from the connection that follows.
#[tokio::test]
async fn a_download_runs_the_scripts_even_when_its_client_gives_up() {
    use std::time::Duration;
    use unarr_core::model::{Provider, ProviderKind};
    let root = std::env::temp_dir().join(format!("unarr-prowlarr-scripts-{}", std::process::id()));
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .expect("mock");
    let (state, address) = prowlarr(&root, &mock).await;
    state.start_runtime().await.expect("the command runtime");
    state.commands().expect("the runtime").hold_scheduler();
    let (out, go) = (root.join("out"), root.join("go"));
    let mut connections = Vec::new();
    for (id, name, body) in [
        (
            901,
            "slow",
            format!("while [ ! -e '{}' ]; do sleep 0.05; done", go.display()),
        ),
        (902, "next", String::new()),
    ] {
        // Copied by another process, which leaves no writer open here.
        let (text, path) = (root.join(format!("{name}.text")), root.join(name));
        let script = format!(
            "#!/bin/sh\necho \"{name} $prowlarr_source $prowlarr_redirect\" >> '{}'\n{body}\n",
            out.display()
        );
        std::fs::write(&text, script).expect("the script");
        let installed = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([&text, &path])
            .status()
            .expect("install");
        assert!(installed.success());
        connections.push(Provider {
            kind: ProviderKind::Notification,
            id,
            name: name.into(),
            implementation: "CustomScript".into(),
            config_contract: "CustomScriptSettings".into(),
            settings: serde_json::json!({"path": path}),
            tags: Vec::new(),
            attributes: serde_json::json!({"onGrab": true}),
        });
    }
    state
        .db()
        .call(move |c| {
            c.execute("DELETE FROM providers WHERE kind = 'notification'", [])?;
            for one in &connections {
                unarr_core::store::providers::insert_provider(c, one)?;
            }
            Ok(())
        })
        .await
        .expect("the connections");

    let http = unarr_core::http::Clients::new(Personality::Sonarr).client;
    let sonarr = IndexerClient::for_personality(http.clone(), Personality::Sonarr);
    sonarr.set_rate_limit(std::time::Duration::ZERO);
    let rss = sonarr
        .fetch_recent(&through(IndexerKind::Newznab, address, 1, &[5030, 5040]), None)
        .await
        .expect("the RSS");
    let link = rss.releases[0].download_url.clone().expect("a download link");
    let lines = || std::fs::read_to_string(&out).unwrap_or_default();
    let wait_for = |expected: &'static str| async move {
        for _ in 0..1000 {
            if lines() == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{:?} is not {expected:?}", lines());
    };
    let request = tokio::spawn({
        let (http, link) = (http.clone(), link.clone());
        async move { http.get(&link).send().await.map(|r| r.status()) }
    });
    wait_for("slow Sonarr True\n").await;
    assert!(!request.is_finished(), "answered before the script ended");
    request.abort();
    let _ = request.await;
    // Time for the server to see the client gone.
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(&go, "").expect("go");
    wait_for("slow Sonarr True\nnext Sonarr True\n").await;
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_limit_of_zero_is_refused_on_save() {
    // `IndexerCommonSettingsValidator`: a query or grab limit, when set,
    // above zero; one of zero would block the indexer for good.
    let root = std::env::temp_dir().join(format!("unarr-prowlarr-limits-{}", std::process::id()));
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .expect("mock");
    let (_state, address) = prowlarr(&root, &mock).await;
    let http = unarr_core::http::Clients::new(Personality::Prowlarr).client;
    let url = format!("http://{address}/api/v1/indexer/1");
    let mut indexer: serde_json::Value = http
        .get(&url)
        .header("X-Api-Key", API_KEY)
        .send()
        .await
        .expect("the indexer")
        .json()
        .await
        .expect("its JSON");
    for field in indexer["fields"].as_array_mut().expect("fields") {
        if field["name"] == "baseSettings.queryLimit" {
            field["value"] = serde_json::json!(0);
        }
    }
    let answer = http
        .put(format!("{url}?forceSave=true"))
        .header("X-Api-Key", API_KEY)
        .json(&indexer)
        .send()
        .await
        .expect("the update");
    assert_eq!(answer.status(), 400);
    let failures: serde_json::Value = answer.json().await.expect("the failures");
    assert_eq!(failures[0]["propertyName"], "BaseSettings.QueryLimit");
    assert_eq!(failures[0]["errorMessage"], "Should be greater than zero");
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_save_whose_capabilities_fail_is_refused_as_the_originals() {
    // `IndexerFactory.Update` fetches an enabled Newznab's `t=caps` and
    // lets the request's exception out: the save fails and the stored
    // indexer, its capabilities with it, stays as it was (`forceSave`,
    // which skips the test, included). Issue #12: Unarr stored it without
    // them, and one failed fetch later the sync took it off the apps.
    let root = std::env::temp_dir().join(format!("unarr-prowlarr-caps-{}", std::process::id()));
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .expect("mock");
    let (_state, address) = prowlarr(&root, &mock).await;
    let failing = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let failing_url = format!("http://{}", failing.local_addr().expect("address"));
    tokio::spawn(async move {
        let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR });
        axum::serve(failing, app).await.expect("serve");
    });
    let http = unarr_core::http::Clients::new(Personality::Prowlarr).client;
    let url = format!("http://{address}/api/v1/indexer/1");
    let get = || async {
        http.get(&url)
            .header("X-Api-Key", API_KEY)
            .send()
            .await
            .expect("the indexer")
            .json::<serde_json::Value>()
            .await
            .expect("its JSON")
    };
    let before = get().await;
    assert_eq!(before["implementation"], "Newznab");
    assert_eq!(before["enable"], true);
    let mut indexer = before.clone();
    for field in indexer["fields"].as_array_mut().expect("fields") {
        if field["name"] == "baseUrl" {
            field["value"] = serde_json::json!(failing_url);
        }
    }
    let answer = http
        .put(format!("{url}?forceSave=true"))
        .header("X-Api-Key", API_KEY)
        .json(&indexer)
        .send()
        .await
        .expect("the update");
    assert_eq!(answer.status(), 500);
    let error: serde_json::Value = answer.json().await.expect("the error");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.starts_with(&format!(
            "HTTP request failed: [500:InternalServerError] [GET] at [{failing_url}/api?t=caps"
        )),
        "{message}"
    );
    assert!(!message.contains(API_KEY), "{message}");
    assert!(
        error["description"]
            .as_str()
            .is_some_and(|d| d.starts_with("NzbDrone.Common.Http.HttpException: ")),
        "{error}"
    );
    assert_eq!(get().await, before, "nothing was stored");
    drop(mock);
    let _ = std::fs::remove_dir_all(&root);
}
