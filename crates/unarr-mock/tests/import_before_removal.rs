//! A completed download leaves its client only once the notifications of its
//! import are out, scripts included, as in the originals: a script may read
//! the download's own files. Nor does the import delete the download's
//! folder before. The three applications, the automatic import and the
//! manual one, on the fixture libraries and the mock clients.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use unarr_core::commands::{
    CommandBody, CommandModel, CommandPriority, CommandStatus, CommandTrigger, Runtime,
};
use unarr_core::db::Db;
use unarr_core::downloadclients::{ClientKind, DownloadClientService, LIDARR, RADARR, SONARR};
use unarr_core::downloads::{Downloads, TrackedDownloadState};
use unarr_core::indexers::{IndexerClient, IndexerService};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::movies::commands::MovieSide;
use unarr_core::movies::downloads::MovieDownloads;
use unarr_core::movies::search::MovieSearchService;
use unarr_core::music::commands::MusicSide;
use unarr_core::music::downloads::MusicDownloads;
use unarr_core::music::search::MusicSearchService;
use unarr_core::{store, Personality};
use unarr_mock::clients::{Item, ItemState, MOCK_PASSWORD, MOCK_USER};
use unarr_mock::{fixtures_dir, Mock, MockDirs, API_KEY};

fn now() -> DateTime<Utc> {
    "2026-11-11T17:00:00Z".parse().unwrap()
}

fn provider(kind: ProviderKind, id: i64, implementation: &str, settings: Value, on: Value) -> Provider {
    Provider {
        kind,
        id,
        name: format!("Mock {implementation}"),
        implementation: implementation.into(),
        config_contract: format!("{implementation}Settings"),
        settings,
        tags: vec![],
        attributes: on,
    }
}

/// An application's fixture library under a temporary folder, SABnzbd as
/// its one client and a webhook as its one connection.
struct Stage {
    app: Personality,
    category: &'static str,
    root: PathBuf,
    mock: Mock,
    db: Db,
}

impl Stage {
    async fn new(app: Personality, test: &str) -> Stage {
        let root = std::env::temp_dir().join(format!("unarr-before-removal-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = MockDirs {
            downloads: Some(root.join("downloads")),
            ..MockDirs::default()
        };
        let mock = Mock::start_with(fixtures_dir(), 0, dirs).await.unwrap();
        // It starts empty at its first request, which would forget what
        // the test gives it.
        mock.clients().reset();
        let db = Db::open_in_memory_for(app).unwrap();
        let (library, table, category, setting) = match app {
            Personality::Sonarr => {
                unarr_import::sonarr::import(&fixtures_dir().join("sonarr/sonarr.db"), &db).unwrap();
                ("tv", "series", "tv", "tvCategory")
            }
            Personality::Radarr => {
                unarr_import::radarr::import(&fixtures_dir().join("radarr/radarr.db"), &db).unwrap();
                ("movies", "movies", "movies", "movieCategory")
            }
            _ => {
                unarr_import::lidarr::import(&fixtures_dir().join("lidarr/lidarr.db"), &db).unwrap();
                ("music", "artists", "music", "musicCategory")
            }
        };
        std::fs::create_dir_all(root.join(library)).unwrap();
        let (url, port, base) = (mock.url(), mock.port(), root.to_str().unwrap().to_string());
        db.call(move |conn| {
            conn.execute(
                "DELETE FROM providers WHERE kind IN ('indexer', 'downloadClient', 'notification')",
                [],
            )?;
            for table in ["root_folders", table] {
                conn.execute(&format!("UPDATE {table} SET path = ?1 || path"), [&base])?;
            }
            store::providers::insert_provider(
                conn,
                &provider(
                    ProviderKind::DownloadClient,
                    4,
                    ClientKind::Sabnzbd.implementation(),
                    json!({"host": "127.0.0.1", "port": port, "urlBase": "/sabnzbd", "apiKey": API_KEY, setting: category}),
                    json!({"enable": true, "priority": 1, "removeCompletedDownloads": true, "removeFailedDownloads": true}),
                ),
            )?;
            store::providers::insert_provider(
                conn,
                &provider(
                    ProviderKind::Notification,
                    1,
                    "Webhook",
                    json!({"url": format!("{url}/webhook"), "method": 1}),
                    json!({"onDownload": true, "onUpgrade": true, "onImportComplete": true, "onReleaseImport": true}),
                ),
            )?;
            // The disk of whoever runs the test has no say.
            store::config::set_config(conn, "SkipFreeSpaceCheckWhenImporting", "True")?;
            Ok(())
        })
        .await
        .unwrap();
        Stage {
            app,
            category,
            root,
            mock,
            db,
        }
    }

    /// A download its client has finished. An archive stays in its folder
    /// after the import, so the folder is there until the client drops it.
    fn completed(&self, id: &str, title: &str, files: &[(&str, &str)]) -> PathBuf {
        self.completed_in("sabnzbd", id, title, files)
    }

    fn completed_in(&self, client: &str, id: &str, title: &str, files: &[(&str, &str)]) -> PathBuf {
        let mut clients = self.mock.clients();
        let items = match client {
            "sabnzbd" => &mut clients.sabnzbd,
            _ => &mut clients.qbittorrent,
        };
        let item = Item {
            id: id.into(),
            number: 1,
            title: title.into(),
            category: self.category.into(),
            labels: vec![],
            dir: String::new(),
            priority: 0,
            size: 1_000_000,
            done: 0,
            state: ItemState::Downloading,
            paused: false,
            added_with: BTreeMap::new(),
        };
        items.push(item.clone());
        let query = files
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert!(clients.advance_with(client, id, ItemState::Completed, &query));
        let folder = PathBuf::from(clients.complete_dir(client, &item));
        // A `.flv` is never a sample, so its length is not asked of ffprobe,
        // which the machine may not have.
        let clip = folder.join(format!("{title}.mkv"));
        if clip.exists() {
            std::fs::rename(&clip, folder.join(format!("{title}.flv"))).unwrap();
        }
        let archive = std::fs::File::create(folder.join("left.rar")).unwrap();
        archive.set_len(11 * 1024 * 1024).unwrap();
        folder
    }

    /// A finished download with an `.nfo` beside its files and no archive:
    /// the import deletes its folder, and the client, told to keep what it
    /// has, does not.
    async fn completed_with_nfo(&self, title: &str, files: &[(&str, &str)]) -> PathBuf {
        let folder = self.completed("nzo_1", title, files);
        std::fs::remove_file(folder.join("left.rar")).unwrap();
        std::fs::write(folder.join("left.nfo"), "x").unwrap();
        self.db
            .call(|conn| {
                conn.execute(
                    "UPDATE providers SET attributes = json_set(attributes, '$.removeCompletedDownloads', json('false'))
                     WHERE kind = 'downloadClient'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        folder
    }

    /// What reached the mock: the import's webhooks, and the downloads the
    /// client was told to drop.
    fn order(&self) -> Vec<String> {
        self.mock
            .requests()
            .iter()
            .filter_map(|r| {
                if r.path == "/webhook" {
                    let body: Value = serde_json::from_slice(&r.body).unwrap();
                    return Some(format!("{} sent", body["downloadId"].as_str().unwrap_or("?")));
                }
                (r.query.get("name").map(String::as_str) == Some("delete"))
                    .then(|| format!("{} removed", r.query["value"]))
            })
            .collect()
    }

    fn held(&self) -> Vec<String> {
        self.mock.clients().sabnzbd.iter().map(|i| i.id.clone()).collect()
    }

    fn clients(&self) -> DownloadClientService {
        let http = unarr_core::http::build(Duration::from_secs(10));
        let app = match self.app {
            Personality::Sonarr => SONARR,
            Personality::Radarr => RADARR,
            _ => LIDARR,
        };
        DownloadClientService::with_client(self.db.clone(), http, app)
    }

    fn indexers(&self) -> IndexerService {
        let http = unarr_core::http::build(Duration::from_secs(10));
        let client = Box::leak(Box::new(IndexerClient::for_personality(http, self.app)));
        client.set_rate_limit(Duration::ZERO);
        IndexerService::with_client(self.db.clone(), client)
    }

    async fn sonarr(&self) -> (Arc<Runtime>, Arc<Downloads>) {
        let downloads = Arc::new(Downloads::new(self.db.clone(), self.clients()));
        let runtime = Runtime::new(
            self.db.clone(),
            downloads.clone(),
            Arc::new(now),
            Default::default(),
        )
        .await
        .unwrap();
        (runtime, downloads)
    }

    async fn radarr(&self) -> (Arc<Runtime>, Arc<MovieDownloads>) {
        let downloads = Arc::new(MovieDownloads::new(self.db.clone(), self.clients()));
        let side = MovieSide {
            downloads: downloads.clone(),
            search: MovieSearchService::new(self.db.clone(), self.indexers()),
            indexers: self.indexers(),
            http: None,
            notification_http: None,
        };
        let runtime = Runtime::new_radarr(self.db.clone(), side, Arc::new(now), Default::default())
            .await
            .unwrap();
        (runtime, downloads)
    }

    async fn lidarr(&self) -> (Arc<Runtime>, Arc<MusicDownloads>) {
        let downloads = Arc::new(MusicDownloads::new(self.db.clone(), self.clients()));
        let side = MusicSide {
            downloads: downloads.clone(),
            search: MusicSearchService::new(self.db.clone(), self.indexers()),
            indexers: self.indexers(),
            http: None,
            notification_http: None,
        };
        let runtime = Runtime::new_lidarr(self.db.clone(), side, Arc::new(now), Default::default())
            .await
            .unwrap();
        (runtime, downloads)
    }

    /// How many times the download's files were imported, by the history.
    async fn imports(&self, id: &'static str) -> usize {
        self.db
            .call(move |conn| {
                Ok(store::history::find_by_download_id(conn, id)?
                    .iter()
                    .filter(|h| h.event_type == unarr_core::model::HistoryEvent::DownloadFolderImported)
                    .count())
            })
            .await
            .unwrap()
    }

    /// A *Custom Script* connection beside the webhook, running `body`.
    async fn script(&self, body: &str) {
        let (from, to) = (self.root.join("script.text"), self.root.join("script"));
        std::fs::write(&from, format!("#!/bin/sh\n{body}\n")).unwrap();
        // Written by another process: were it open for writing here, a
        // script started meanwhile could find it busy.
        assert!(std::process::Command::new("cp")
            .args([&from, &to])
            .status()
            .unwrap()
            .success());
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        let connection = provider(
            ProviderKind::Notification,
            2,
            "CustomScript",
            json!({"path": to, "arguments": ""}),
            json!({"onDownload": true, "onUpgrade": true, "onImportComplete": true, "onReleaseImport": true}),
        );
        self.db
            .call(move |conn| {
                store::providers::insert_provider(conn, &connection)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    fn lines(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.root.join(name))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    async fn wait_for(&self, name: &str) {
        for _ in 0..1000 {
            if !self.lines(name).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the script did not start");
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Push a command and run what is queued, as the workers would.
async fn run(runtime: &Runtime, body: CommandBody) -> CommandModel {
    let model = runtime
        .queue()
        .push(
            body,
            CommandPriority::Normal,
            CommandTrigger::Manual,
            runtime.now(),
        )
        .await
        .unwrap();
    while let Some(started) = runtime.queue().try_start(runtime.now()) {
        runtime.execute(started).await;
    }
    let model = runtime.queue().get(model.id).await.unwrap().unwrap();
    assert_eq!(model.status, CommandStatus::Completed, "{:?}", model.exception);
    model
}

fn manual(app: Personality, file: Value) -> CommandBody {
    manual_in(app, "copy", file)
}

fn manual_in(app: Personality, mode: &str, file: Value) -> CommandBody {
    CommandBody::parse_for(
        app,
        "ManualImport",
        // Lidarr notifies of a manual import only when it replaces.
        &json!({"importMode": mode, "replaceExistingFiles": true, "files": [file]}),
    )
    .unwrap()
}

/// The file the client left, and the folder it is in, as a script sees them.
const LOOK: &str = r#"
there() { if [ -e "$1" ]; then echo "$2 there"; else echo "$2 gone"; fi; }
cd "$(dirname "$0")"
if [ "$sonarr_eventtype" = Download ] && [ -n "$sonarr_episodefile_sourcepath" ]; then
    there "$sonarr_episodefile_sourcepath" file >> seen
fi
there downloads/complete/tv/The.Pitt.S01E01.1080p.WEB.H264-GROUP/left.rar folder >> seen
"#;

/// How many downloads the client still has on disk, as a script sees them.
const COUNT: &str = r#"cd "$(dirname "$0")" && ls downloads/complete/*/*/left.rar | wc -l >> seen"#;

/// Whether the `.nfo` the import leaves is in the download's folder.
const NFO: &str = r#"cd "$(dirname "$0")"
if ls downloads/complete/*/*/left.nfo; then echo there >> seen; else echo gone >> seen; fi"#;

const PITT: &str = "The.Pitt.S01E01.1080p.WEB.H264-GROUP";

#[tokio::test]
async fn sonarrs_script_finds_the_download_of_an_automatic_import() {
    let stage = Stage::new(Personality::Sonarr, "sonarr").await;
    stage.script(LOOK).await;
    stage.completed("nzo_1", PITT, &[]);
    let (runtime, _) = stage.sonarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    // On File Import, whose file was moved into the library, and On Import
    // Complete.
    assert_eq!(stage.lines("seen"), ["file gone", "folder there", "folder there"]);
    assert_eq!(stage.imports("nzo_1").await, 1);
    assert!(stage.held().is_empty(), "the client dropped it");
}

#[tokio::test]
async fn sonarrs_script_finds_the_files_of_a_manual_import() {
    let stage = Stage::new(Personality::Sonarr, "sonarr-manual").await;
    stage.script(LOOK).await;
    let folder = stage.completed("nzo_1", PITT, &[]);
    let (runtime, downloads) = stage.sonarr().await;
    downloads.refresh(now()).await.unwrap();
    let file = json!({
        "path": folder.join(format!("{PITT}.flv")), "seriesId": 1, "episodeIds": [1], "downloadId": "nzo_1",
        "quality": {"quality": {"id": 3}, "revision": {"version": 1}}, "languages": [{"id": 1}],
    });
    run(&runtime, manual(stage.app, file)).await;
    // On File Import, and On Import Complete twice: the original counts the
    // one file of a tracked download as an untracked one too.
    assert_eq!(
        stage.lines("seen"),
        ["file there", "folder there", "folder there", "folder there"]
    );
    assert!(stage.held().is_empty(), "the client dropped it");
    assert!(!folder.exists());
}

/// While a script runs, the queue and the other downloads are as they
/// should be, whatever a refresh reads; a stop then leaves the download to
/// be removed at the next run, not imported again.
#[tokio::test]
async fn a_slow_script_leaves_the_downloads_in_order() {
    let stage = Stage::new(Personality::Sonarr, "sonarr-slow").await;
    stage
        .script("cd \"$(dirname \"$0\")\"\necho x >> started\nwhile [ ! -e go ]; do sleep 0.05; done")
        .await;
    let folder = stage.completed("nzo_1", PITT, &[]);
    // Without its archive, the import deletes the folder.
    std::fs::remove_file(folder.join("left.rar")).unwrap();
    let (runtime, downloads) = stage.sonarr().await;
    downloads.refresh(now()).await.unwrap();
    runtime
        .queue()
        .push(
            CommandBody::ProcessMonitoredDownloads,
            CommandPriority::Normal,
            CommandTrigger::Manual,
            now(),
        )
        .await
        .unwrap();
    let started = runtime.queue().try_start(now()).unwrap();
    let processing = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.execute(started).await })
    };
    stage.wait_for("started").await;
    for _ in 0..2 {
        assert_eq!(
            downloads.tracked("nzo_1").unwrap().state,
            TrackedDownloadState::Imported
        );
        assert!(downloads.queue().is_empty());
        assert_eq!(stage.held(), ["nzo_1"]);
        assert!(folder.exists());
        downloads.refresh(now()).await.unwrap();
    }

    // The program stops there.
    processing.abort();
    let _ = processing.await;
    std::fs::write(stage.root.join("go"), "").unwrap();
    assert_eq!(stage.held(), ["nzo_1"]);
    let (runtime, _) = stage.sonarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert!(stage.held().is_empty(), "removed at the next run");
    assert!(!folder.exists());
    assert_eq!(stage.imports("nzo_1").await, 1);
}

/// Each download goes once its own notifications are out, not all of them
/// at the end.
#[tokio::test]
async fn radarr_notifies_before_it_removes_each_download() {
    let stage = Stage::new(Personality::Radarr, "radarr").await;
    stage.script(COUNT).await;
    stage.completed("nzo_1", "The.Holdovers.2023.1080p.WEB.H264-GROUP", &[]);
    stage.completed("nzo_2", "Nightmare.Alley.2021.1080p.WEB.H264-GROUP", &[]);
    let (runtime, _) = stage.radarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert_eq!(
        stage.order(),
        ["nzo_1 sent", "nzo_1 removed", "nzo_2 sent", "nzo_2 removed"]
    );
    assert_eq!(stage.lines("seen"), ["2", "1"]);
    assert!(stage.held().is_empty());
}

#[tokio::test]
async fn radarr_notifies_before_it_removes_a_manual_import() {
    let stage = Stage::new(Personality::Radarr, "radarr-manual").await;
    stage.script(COUNT).await;
    let title = "The.Holdovers.2023.1080p.WEB.H264-GROUP";
    let folder = stage.completed("nzo_1", title, &[]);
    let (runtime, downloads) = stage.radarr().await;
    downloads.refresh(now()).await.unwrap();
    let file = json!({
        "path": folder.join(format!("{title}.flv")), "movieId": 116, "downloadId": "nzo_1",
        "quality": {"quality": {"id": 3}, "revision": {"version": 1}}, "languages": [{"id": 1}],
    });
    run(&runtime, manual(stage.app, file)).await;
    assert_eq!(stage.order(), ["nzo_1 sent", "nzo_1 removed"]);
    assert_eq!(stage.lines("seen"), ["1"]);
    assert!(stage.held().is_empty());
}

/// `DownloadedMoviesScan`, which a third party's script asks for.
#[tokio::test]
async fn radarr_notifies_before_it_removes_a_download_it_was_told_to_scan() {
    let stage = Stage::new(Personality::Radarr, "radarr-scan").await;
    stage.script(COUNT).await;
    let folder = stage.completed("nzo_1", "The.Holdovers.2023.1080p.WEB.H264-GROUP", &[]);
    let (runtime, downloads) = stage.radarr().await;
    downloads.refresh(now()).await.unwrap();
    let body = json!({"path": folder, "downloadClientId": "nzo_1"});
    run(
        &runtime,
        CommandBody::parse_for(stage.app, "DownloadedMoviesScan", &body).unwrap(),
    )
    .await;
    assert_eq!(stage.order(), ["nzo_1 sent", "nzo_1 removed"]);
    assert_eq!(stage.lines("seen"), ["1"]);
}

/// `DownloadedEpisodesScan`, likewise: On File Import and On Import
/// Complete, then the removal, without waiting for the next check.
#[tokio::test]
async fn sonarr_notifies_before_it_removes_a_download_it_was_told_to_scan() {
    let stage = Stage::new(Personality::Sonarr, "sonarr-scan").await;
    stage.script(COUNT).await;
    let folder = stage.completed("nzo_1", PITT, &[]);
    let (runtime, downloads) = stage.sonarr().await;
    downloads.refresh(now()).await.unwrap();
    let body = json!({"path": folder, "downloadClientId": "nzo_1"});
    // The scan alone: not the check of the downloads it queues after it.
    let scan = CommandBody::parse_for(stage.app, "DownloadedEpisodesScan", &body).unwrap();
    runtime
        .queue()
        .push(scan, CommandPriority::Normal, CommandTrigger::Manual, now())
        .await
        .unwrap();
    let started = runtime.queue().try_start(now()).unwrap();
    runtime.execute(started).await;
    assert_eq!(stage.order(), ["nzo_1 sent", "nzo_1 sent", "nzo_1 removed"]);
    assert_eq!(stage.lines("seen"), ["1", "1"]);
    assert!(stage.held().is_empty(), "the client dropped it");
}

#[tokio::test]
async fn lidarr_notifies_before_it_removes_the_download() {
    let stage = Stage::new(Personality::Lidarr, "lidarr").await;
    stage.script(COUNT).await;
    stage.completed(
        "nzo_1",
        "Franz Ferdinand - Remixes (2006) [MP3]",
        &[("music", "tagged")],
    );
    let (runtime, _) = stage.lidarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert_eq!(stage.order(), ["nzo_1 sent", "nzo_1 removed"]);
    assert_eq!(stage.lines("seen"), ["1"]);
    assert!(stage.held().is_empty());
}

#[tokio::test]
async fn lidarr_notifies_before_it_removes_a_manual_import() {
    let stage = Stage::new(Personality::Lidarr, "lidarr-manual").await;
    stage.script(COUNT).await;
    let folder = stage.completed("nzo_1", FRANZ, &[("music", "formats/01.flac")]);
    let (runtime, downloads) = stage.lidarr().await;
    downloads.refresh(now()).await.unwrap();
    run(&runtime, manual(stage.app, track(&folder, "nzo_1"))).await;
    assert_eq!(stage.order(), ["nzo_1 sent", "nzo_1 removed"]);
    assert_eq!(stage.lines("seen"), ["1"]);
    assert!(stage.held().is_empty());
}

/// A torrent stays in its client until it has seeded, in the category of
/// the imported ones.
#[tokio::test]
async fn lidarrs_manual_import_marks_the_download_as_imported() {
    let stage = Stage::new(Personality::Lidarr, "lidarr-mark").await;
    let port = stage.mock.port();
    stage
        .db
        .call(move |conn| {
            store::providers::insert_provider(
                conn,
                &provider(
                    ProviderKind::DownloadClient,
                    5,
                    ClientKind::QBittorrent.implementation(),
                    json!({"host": "127.0.0.1", "port": port, "urlBase": "/qbittorrent", "username": MOCK_USER,
                        "password": MOCK_PASSWORD, "musicCategory": "music", "musicImportedCategory": "imported"}),
                    json!({"enable": true, "priority": 1, "removeCompletedDownloads": true, "removeFailedDownloads": true}),
                ),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let id = "0123456789ABCDEF0123456789ABCDEF01234567";
    let folder = stage.completed_in("qbittorrent", id, FRANZ, &[("music", "formats/01.flac")]);
    let (runtime, downloads) = stage.lidarr().await;
    downloads.refresh(now()).await.unwrap();
    run(&runtime, manual(stage.app, track(&folder, id))).await;
    assert_eq!(stage.mock.clients().qbittorrent[0].category, "imported");
}

const HOLDOVERS: &str = "The.Holdovers.2023.1080p.WEB.H264-GROUP";
const FRANZ: &str = "Franz Ferdinand - Remixes (2006) [MP3]";

fn track(folder: &std::path::Path, download: &str) -> Value {
    json!({
        "path": folder.join("01.flac"), "artistId": 27, "albumId": 1344, "albumReleaseId": 13520,
        "trackIds": [229235], "downloadId": download,
        "quality": {"quality": {"id": 6}, "revision": {"version": 1}},
    })
}

/// On File Import finds the folder; On Import Complete, which the original
/// sends once it is deleted, does not.
#[tokio::test]
async fn sonarrs_import_deletes_the_folder_after_on_file_import() {
    let stage = Stage::new(Personality::Sonarr, "sonarr-nfo").await;
    stage.script(NFO).await;
    let folder = stage.completed_with_nfo(PITT, &[]).await;
    let (runtime, _) = stage.sonarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert_eq!(stage.lines("seen"), ["there", "gone"]);
    assert!(!folder.exists());
}

#[tokio::test]
async fn sonarrs_manual_import_deletes_the_folder_after_on_file_import() {
    let stage = Stage::new(Personality::Sonarr, "sonarr-nfo-manual").await;
    stage.script(NFO).await;
    let folder = stage.completed_with_nfo(PITT, &[]).await;
    let (runtime, downloads) = stage.sonarr().await;
    downloads.refresh(now()).await.unwrap();
    let file = json!({
        "path": folder.join(format!("{PITT}.flv")), "seriesId": 1, "episodeIds": [1], "downloadId": "nzo_1",
        "quality": {"quality": {"id": 3}, "revision": {"version": 1}}, "languages": [{"id": 1}],
    });
    run(&runtime, manual_in(stage.app, "move", file)).await;
    // On Import Complete goes out twice (see above), the first before the
    // folder is deleted.
    assert_eq!(stage.lines("seen"), ["there", "there", "gone"]);
    assert!(!folder.exists());
}

#[tokio::test]
async fn radarrs_import_deletes_the_folder_after_the_notifications() {
    let stage = Stage::new(Personality::Radarr, "radarr-nfo").await;
    stage.script(NFO).await;
    let folder = stage.completed_with_nfo(HOLDOVERS, &[]).await;
    let (runtime, _) = stage.radarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert_eq!(stage.lines("seen"), ["there"]);
    assert!(!folder.exists());
}

#[tokio::test]
async fn radarrs_manual_import_deletes_the_folder_after_the_notifications() {
    let stage = Stage::new(Personality::Radarr, "radarr-nfo-manual").await;
    stage.script(NFO).await;
    let folder = stage.completed_with_nfo(HOLDOVERS, &[]).await;
    let (runtime, downloads) = stage.radarr().await;
    downloads.refresh(now()).await.unwrap();
    let file = json!({
        "path": folder.join(format!("{HOLDOVERS}.flv")), "movieId": 116, "downloadId": "nzo_1",
        "quality": {"quality": {"id": 3}, "revision": {"version": 1}}, "languages": [{"id": 1}],
    });
    run(&runtime, manual_in(stage.app, "move", file)).await;
    assert_eq!(stage.lines("seen"), ["there"]);
    assert!(!folder.exists());
}

#[tokio::test]
async fn lidarrs_import_deletes_the_folder_after_the_notifications() {
    let stage = Stage::new(Personality::Lidarr, "lidarr-nfo").await;
    stage.script(NFO).await;
    let folder = stage.completed_with_nfo(FRANZ, &[("music", "tagged")]).await;
    let (runtime, _) = stage.lidarr().await;
    run(&runtime, CommandBody::RefreshMonitoredDownloads).await;
    assert_eq!(stage.lines("seen"), ["there"]);
    assert!(!folder.exists());
}

#[tokio::test]
async fn lidarrs_manual_import_deletes_the_folder_after_the_notifications() {
    let stage = Stage::new(Personality::Lidarr, "lidarr-nfo-manual").await;
    stage.script(NFO).await;
    let folder = stage
        .completed_with_nfo(FRANZ, &[("music", "formats/01.flac")])
        .await;
    let (runtime, downloads) = stage.lidarr().await;
    downloads.refresh(now()).await.unwrap();
    run(&runtime, manual_in(stage.app, "move", track(&folder, "nzo_1"))).await;
    assert_eq!(stage.lines("seen"), ["there"]);
    assert!(!folder.exists());
}
