//! Lidarr's custom scripts: the whole set of variables of each event
//! against what `CustomScript.cs` of the pinned version gives for the same
//! input, and the events that reach the script. How a script is run is
//! tested with Sonarr's (`crate::notifications::custom_script_tests`).

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::json;

use super::*;
use crate::db::Db;
use crate::downloadclients::{ClientKind, DownloadClientItem, ItemClientInfo};
use crate::health::{HealthCheck, HealthType};
use crate::model::{Protocol, Provider, ProviderKind};
use crate::music::decision::{LibraryAlbum, RemoteAlbum};
use crate::music::import::events::MusicImportEvent;
use crate::music::notifications::{MusicNotificationDefinition, MusicNotifier};
use crate::music::store::{Artist, ArtistMetadata};
use crate::notifications::{
    custom_script as shared, ApplicationUpdateMessage, Identity, Notifier, TestOutcome,
};

fn now() -> DateTime<Utc> {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn identity() -> Identity {
    Identity {
        instance_name: "Lidarr (FLAC)".into(),
        app_name: "Lidarr".into(),
        ..Identity::default()
    }
}

fn with_context<T>(build: impl FnOnce(&Context<'_>) -> T) -> T {
    build(&Context {
        identity: &identity(),
        application_url: "https://lidarr.test",
        tags: &[],
        now: now(),
    })
}

/// The variables are these and no others, each once.
#[track_caller]
fn assert_variables(got: Variables, groups: &[&[(&str, &str)]]) {
    let count = got.iter().count();
    let got: BTreeMap<&str, &str> = got.iter().collect();
    assert_eq!(got.len(), count, "a variable is set twice");
    let expected: BTreeMap<&str, &str> = groups.iter().flat_map(|g| g.iter().copied()).collect();
    assert_eq!(got, expected);
}

const INSTANCE: &[(&str, &str)] = &[
    ("lidarr_instancename", "Lidarr (FLAC)"),
    ("lidarr_applicationurl", "https://lidarr.test"),
];

const ARTIST: &[(&str, &str)] = &[
    ("lidarr_artist_id", "7"),
    ("lidarr_artist_mbid", "artist-mbid"),
    ("lidarr_artist_type", "Group"),
    ("lidarr_artist_genres", "Indie Rock|Post-Punk"),
    ("lidarr_artist_tags", "loud|rock"),
];
const NAME: &[(&str, &str)] = &[("lidarr_artist_name", "Franz Ferdinand")];
const TITLE: &[(&str, &str)] = &[("lidarr_artist_title", "Franz Ferdinand")];
const PATH: &[(&str, &str)] = &[("lidarr_artist_path", "/music/Franz Ferdinand")];

const ALBUM: &[(&str, &str)] = &[
    ("lidarr_album_id", "11"),
    ("lidarr_album_title", "Tonight: Franz Ferdinand"),
    ("lidarr_album_overview", "The third one."),
    ("lidarr_album_mbid", "album-11"),
    ("lidarr_album_releasedate", "01/26/2009 00:00:00"),
];
const RELEASE: &[(&str, &str)] = &[("lidarr_albumrelease_mbid", "release-mbid")];

pub(crate) fn artist() -> Artist {
    library().artist
}

fn library() -> Library {
    Library {
        artist: Artist {
            id: 7,
            clean_name: "franzferdinand".into(),
            sort_name: None,
            path: "/music/Franz Ferdinand".into(),
            monitored: true,
            monitor_new_items: 0,
            quality_profile_id: 1,
            metadata_profile_id: 1,
            tags: vec![1, 2],
            added: None,
            add_options: json!(null),
            last_info_sync: None,
            metadata: ArtistMetadata {
                id: 1,
                foreign_artist_id: "artist-mbid".into(),
                name: "Franz Ferdinand".into(),
                overview: None,
                disambiguation: None,
                artist_type: Some("Group".into()),
                status: 0,
                images: json!([]),
                links: json!([]),
                genres: json!(["Indie Rock", "Post-Punk"]),
                ratings: json!({}),
                members: json!([]),
            },
        },
        albums: Vec::new(),
        tag_labels: vec!["loud".into(), "rock".into()],
    }
}

/// An album with nothing it can lack.
fn bare_album(id: i64, title: &str) -> Album {
    Album {
        id,
        foreign_album_id: format!("album-{id}"),
        artist_metadata_id: 1,
        artist_id: 7,
        title: title.into(),
        overview: None,
        disambiguation: None,
        images: json!([]),
        links: json!([]),
        genres: json!([]),
        ratings: json!({}),
        monitored: true,
        any_release_ok: true,
        profile_id: 1,
        album_type: "Album".into(),
        secondary_types: json!([]),
        release_date: None,
        added: None,
        add_options: json!(null),
        last_search_time: None,
    }
}

pub(crate) fn album() -> Album {
    Album {
        overview: Some("The third one.".into()),
        release_date: Some("2009-01-26 00:00:00Z".into()),
        ..bare_album(11, "Tonight: Franz Ferdinand")
    }
}

fn release() -> AlbumRelease {
    AlbumRelease {
        id: 5,
        album_id: 11,
        foreign_release_id: "release-mbid".into(),
        title: "Tonight".into(),
        status: "Official".into(),
        duration: 0,
        track_count: 1,
        media: json!([]),
        disambiguation: None,
        country: json!([]),
        label: json!([]),
        release_date: None,
        monitored: true,
    }
}

pub(crate) fn file(id: i64, path: &str) -> TrackFile {
    TrackFile {
        id,
        album_id: 11,
        path: path.into(),
        size: 3,
        quality: json!({"quality": 6, "revision": {"version": 2, "real": 0, "isRepack": false}}),
        scene_name: None,
        release_group: None,
        media_info: json!({}),
        date_added: "2026-01-02T03:04:05.1234567Z".into(),
        modified: "2026-01-02T03:04:05Z".into(),
        original_file_path: None,
        indexer_flags: 0,
    }
}

fn track(id: i64, number: Option<&str>, title: Option<&str>) -> Track {
    Track {
        id,
        foreign_track_id: String::new(),
        foreign_recording_id: String::new(),
        album_release_id: 5,
        artist_metadata_id: 1,
        title: title.map(String::from),
        explicit: false,
        track_file_id: 31,
        ratings: json!({}),
        duration: 0,
        medium_number: 1,
        absolute_track_number: 1,
        track_number: number.map(String::from),
        album_id: 11,
    }
}

pub(crate) fn remote(title: &str, albums: Vec<Album>) -> RemoteAlbum {
    let mut remote = RemoteAlbum::new(crate::indexers::rss::ReleaseInfo {
        title: title.into(),
        ..Default::default()
    });
    remote.parsed = crate::music::parser::parse_album_title(title);
    remote.artist = Some(Arc::new(library().artist));
    remote.albums = albums
        .into_iter()
        .map(|album| LibraryAlbum {
            clean_title: album.title.to_lowercase(),
            album,
            releases: Vec::new(),
        })
        .collect();
    remote
}

pub(crate) fn grab_info<'a>(remote: &'a RemoteAlbum, download_id: Option<&'a str>) -> GrabInfo<'a> {
    GrabInfo {
        remote,
        client_name: "My SAB",
        client_type: "SABnzbd",
        download_id,
    }
}

pub(crate) fn import(imported: Vec<TrackFile>, old_files: Vec<TrackFile>, downloaded: bool) -> AlbumImported {
    AlbumImported {
        artist_id: 7,
        album_id: 11,
        release_id: 5,
        imported,
        old_files,
        new_download: true,
        download: downloaded.then(|| {
            let client = ItemClientInfo {
                protocol: Protocol::Usenet,
                kind: ClientKind::Sabnzbd,
                id: 1,
                name: "My SAB".into(),
                remove_completed_downloads: true,
                has_post_import_category: false,
            };
            DownloadClientItem::new(client, "SABnzbd_nzo_1", "Tonight")
        }),
    }
}

pub(crate) fn retagged(
    scrubbed: bool,
    changes: Vec<(&'static str, Option<String>, Option<String>)>,
) -> Retagged {
    Retagged {
        artist_id: 7,
        track_file_id: 31,
        path: "/music/a.flac".into(),
        size: 3,
        modified: String::new(),
        scrubbed,
        changes,
    }
}

const CLIENT: &[(&str, &str)] = &[
    ("lidarr_download_client", "My SAB"),
    ("lidarr_download_client_type", "SABnzbd"),
    ("lidarr_download_id", "SABnzbd_nzo_1"),
];

#[test]
fn grab_gives_the_originals_variables() {
    let title = "Franz Ferdinand-Tonight Franz Ferdinand-CD-FLAC-2009-GROUP";
    // Not in the library's order, which is by id.
    let mut full = remote(title, vec![album(), bare_album(9, "Blood")]);
    assert!(full.parsed.is_some());
    full.release.indexer = "Indexer (Prowlarr)".into();
    full.release.size = 395_864_371;
    full.release.indexer_flags =
        crate::indexers::rss::flags::FREELEECH | crate::indexers::rss::flags::INTERNAL;
    full.custom_format_score = -10;
    let common: &[(&str, &str)] = &[
        ("lidarr_eventtype", "Grab"),
        ("lidarr_release_title", title),
        ("lidarr_release_quality", "FLAC"),
        ("lidarr_release_qualityversion", "1"),
        ("lidarr_release_customformat", ""),
    ];
    assert_variables(
        with_context(|c| grab(&library(), &grab_info(&full, Some("SABnzbd_nzo_1")), c)).unwrap(),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            CLIENT,
            common,
            &[
                ("lidarr_release_albumcount", "2"),
                ("lidarr_release_albumreleasedates", "01/26/2009 00:00:00,"),
                ("lidarr_release_albumtitles", "Tonight: Franz Ferdinand|Blood"),
                ("lidarr_release_albumoverviews", "The third one.|"),
                ("lidarr_release_albummbids", "album-11|album-9"),
                ("lidarr_release_indexer", "Indexer (Prowlarr)"),
                ("lidarr_release_size", "395864371"),
                ("lidarr_release_releasegroup", "GROUP"),
                ("lidarr_release_indexerflags", "Freeleech, Internal"),
                ("lidarr_release_customformatscore", "-10"),
            ],
        ],
    );
    // What a release and its artist can lack.
    let mut bare = remote(title, vec![bare_album(9, "Blood")]);
    bare.parsed.as_mut().unwrap().release_group = None;
    let mut lib = library();
    lib.artist.metadata.artist_type = None;
    lib.artist.metadata.genres = json!(null);
    lib.tag_labels.clear();
    assert_variables(
        with_context(|c| grab(&lib, &grab_info(&bare, None), c)).unwrap(),
        &[
            INSTANCE,
            NAME,
            common,
            &[
                ("lidarr_artist_id", "7"),
                ("lidarr_artist_mbid", "artist-mbid"),
                ("lidarr_artist_type", ""),
                ("lidarr_artist_genres", ""),
                ("lidarr_artist_tags", ""),
                ("lidarr_release_albumcount", "1"),
                ("lidarr_release_albumreleasedates", ""),
                ("lidarr_release_albumtitles", "Blood"),
                ("lidarr_release_albumoverviews", ""),
                ("lidarr_release_albummbids", "album-9"),
                ("lidarr_release_indexer", ""),
                ("lidarr_release_size", "0"),
                ("lidarr_release_releasegroup", ""),
                ("lidarr_release_indexerflags", "0"),
                ("lidarr_release_customformatscore", "0"),
                ("lidarr_download_client", "My SAB"),
                ("lidarr_download_client_type", "SABnzbd"),
                ("lidarr_download_id", ""),
            ],
        ],
    );
    // One that was not parsed stops the original.
    bare.parsed = None;
    let got = with_context(|c| grab(&lib, &grab_info(&bare, None), c));
    assert_eq!(got, Err(NULL_REFERENCE.to_string()));
}

#[test]
fn release_import_gives_the_originals_variables() {
    let build = |ev: &AlbumImported, release: Option<&AlbumRelease>| {
        with_context(|c| release_import(&library(), &album(), release, ev, c))
    };
    let new = vec![file(31, "/music/a.flac"), file(32, "/music/b.flac")];
    let old = vec![file(21, "/music/a.mp3"), file(22, "/music/b.mp3")];
    let common: &[(&str, &str)] = &[("lidarr_eventtype", "AlbumDownload")];
    assert_variables(
        build(&import(new, old, true), Some(&release())).unwrap(),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            ALBUM,
            RELEASE,
            CLIENT,
            common,
            &[
                ("lidarr_addedtrackpaths", "/music/a.flac|/music/b.flac"),
                ("lidarr_deletedpaths", "/music/a.mp3|/music/b.mp3"),
                (
                    "lidarr_deleteddateadded",
                    "01/02/2026 03:04:05|01/02/2026 03:04:05",
                ),
            ],
        ],
    );
    // By hand, nothing replaced: the lists that are empty are not set.
    let by_hand = import(Vec::new(), Vec::new(), false);
    assert_variables(
        build(&by_hand, Some(&release())).unwrap(),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            ALBUM,
            RELEASE,
            common,
            &[
                ("lidarr_download_client", ""),
                ("lidarr_download_client_type", ""),
                ("lidarr_download_id", ""),
            ],
        ],
    );
    // No release picked stops the original.
    assert_eq!(build(&by_hand, None), Err(NULL_REFERENCE.to_string()));
}

#[test]
fn rename_gives_the_originals_variables() {
    let renamed = [
        (file(31, "/music/new a.flac"), "/music/a.flac".to_string()),
        (file(32, "/music/new b.flac"), "/music/b.flac".to_string()),
    ];
    assert_variables(
        with_context(|c| rename(&library(), &renamed, c)),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            &[
                ("lidarr_eventtype", "Rename"),
                ("lidarr_trackfile_ids", "31,32"),
                ("lidarr_trackfile_paths", "/music/new a.flac|/music/new b.flac"),
                ("lidarr_trackfile_previouspaths", "/music/a.flac|/music/b.flac"),
            ],
        ],
    );
}

#[test]
fn track_retag_gives_the_originals_variables() {
    let text = |s: &str| Some(s.to_string());
    let build = |file: &TrackFile, tracks: &[Track], ev: &Retagged| {
        with_context(|c| track_retag(&library(), &album(), &release(), file, tracks, ev, c))
    };
    let mut full = file(31, "/music/a.flac");
    full.scene_name = Some("Franz.Ferdinand-Tonight-FLAC-GROUP".into());
    full.release_group = Some("GROUP".into());
    let changes = vec![
        ("Title", text("ulysses \"live\""), text("Ulysses")),
        ("Album Artist", None, text("Franz Ferdinand")),
        ("Date", text("2009-01-26"), None),
        ("Label", None, None),
    ];
    // Newtonsoft's dictionary: in the order of the changes, nulls left out.
    let diff = r#"{
  "title": {
    "item1": "ulysses \"live\"",
    "item2": "Ulysses"
  },
  "album Artist": {
    "item2": "Franz Ferdinand"
  },
  "date": {
    "item1": "2009-01-26"
  },
  "label": {}
}"#;
    let common: &[(&str, &str)] = &[
        ("lidarr_eventtype", "TrackRetag"),
        ("lidarr_trackfile_id", "31"),
        ("lidarr_trackfile_path", "/music/a.flac"),
        ("lidarr_trackfile_quality", "FLAC"),
        ("lidarr_trackfile_qualityversion", "2"),
    ];
    assert_variables(
        build(
            &full,
            &[track(41, Some("1"), Some("Ulysses"))],
            &retagged(true, changes),
        ),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            ALBUM,
            RELEASE,
            common,
            &[
                ("lidarr_trackfile_trackcount", "1"),
                ("lidarr_trackfile_trackids", "41"),
                ("lidarr_trackfile_tracknumbers", "1"),
                ("lidarr_trackfile_tracktitles", "Ulysses"),
                ("lidarr_trackfile_releasegroup", "GROUP"),
                ("lidarr_trackfile_scenename", "Franz.Ferdinand-Tonight-FLAC-GROUP"),
                ("lidarr_tags_diff", diff),
                ("lidarr_tags_scrubbed", "True"),
            ],
        ],
    );
    // What a file and its tracks can lack, and how several are joined.
    assert_variables(
        build(
            &file(31, "/music/a.flac"),
            &[track(41, Some("A1"), Some("Ulysses")), track(42, None, None)],
            &retagged(false, Vec::new()),
        ),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            ALBUM,
            RELEASE,
            common,
            &[
                ("lidarr_trackfile_trackcount", "2"),
                ("lidarr_trackfile_trackids", "41,42"),
                ("lidarr_trackfile_tracknumbers", "A1,"),
                ("lidarr_trackfile_tracktitles", "Ulysses|"),
                ("lidarr_trackfile_releasegroup", ""),
                ("lidarr_trackfile_scenename", ""),
                ("lidarr_tags_diff", "{}"),
                ("lidarr_tags_scrubbed", "False"),
            ],
        ],
    );
}

#[test]
fn artist_add_gives_the_originals_variables() {
    assert_variables(
        with_context(|c| artist_add(&library(), c)),
        &[
            INSTANCE,
            ARTIST,
            TITLE,
            PATH,
            &[("lidarr_eventtype", "ArtistAdd")],
        ],
    );
}

#[test]
fn artist_delete_gives_the_originals_variables() {
    for (files, text) in [(true, "True"), (false, "False")] {
        assert_variables(
            with_context(|c| artist_delete(&library(), files, c)),
            &[
                INSTANCE,
                ARTIST,
                TITLE,
                PATH,
                &[
                    ("lidarr_eventtype", "ArtistDeleted"),
                    ("lidarr_artist_deletedfiles", text),
                ],
            ],
        );
    }
}

#[test]
fn album_delete_gives_the_originals_variables() {
    assert_variables(
        with_context(|c| album_delete(&library(), &album(), true, c)),
        &[
            INSTANCE,
            ARTIST,
            NAME,
            PATH,
            ALBUM,
            &[
                ("lidarr_eventtype", "AlbumDeleted"),
                ("lidarr_artist_deletedfiles", "True"),
            ],
        ],
    );
}

fn check() -> HealthCheck {
    HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing root folder: /music".into(),
        wiki_url: "https://wiki.servarr.com/lidarr/system#missing-root-folder".into(),
    }
}

#[test]
fn health_gives_the_originals_variables() {
    let wiki = "https://wiki.servarr.com/lidarr/system#missing-root-folder";
    assert_variables(
        with_context(|c| shared::health(&check(), false, c)),
        &[
            INSTANCE,
            &[
                ("lidarr_eventtype", "HealthIssue"),
                ("lidarr_health_issue_level", "Error"),
                ("lidarr_health_issue_message", "Missing root folder: /music"),
                ("lidarr_health_issue_type", "RootFolderCheck"),
                ("lidarr_health_issue_wiki", wiki),
            ],
        ],
    );
    assert_variables(
        with_context(|c| shared::health(&check(), true, c)),
        &[
            INSTANCE,
            &[
                ("lidarr_eventtype", "HealthRestored"),
                ("lidarr_health_restored_level", "Error"),
                ("lidarr_health_restored_message", "Missing root folder: /music"),
                ("lidarr_health_restored_type", "RootFolderCheck"),
                ("lidarr_health_restored_wiki", wiki),
            ],
        ],
    );
}

#[test]
fn application_update_gives_the_originals_variables() {
    let update = ApplicationUpdateMessage::new("Lidarr", "0.1.0", "0.2.0");
    assert_variables(
        with_context(|c| shared::application_update(&update, c)),
        &[
            INSTANCE,
            &[
                ("lidarr_eventtype", "ApplicationUpdate"),
                ("lidarr_update_message", "Lidarr updated from 0.1.0 to 0.2.0"),
                ("lidarr_update_newversion", "0.2.0"),
                ("lidarr_update_previousversion", "0.1.0"),
            ],
        ],
    );
}

/// Every event reaches the script of the connections that ask for it, whose
/// tags the artist has, and *Test* runs it too.
/// An artist of the library, with an album, its file and `connections`.
pub(crate) fn library_with(connections: Vec<Provider>) -> Db {
    let db = Db::open_in_memory_for(crate::Personality::Lidarr).unwrap();
    db.call_blocking(move |conn| {
        conn.execute_batch(
            "INSERT INTO tags (id, label) VALUES (1, 'rock'), (2, 'jazz');
             INSERT INTO artist_metadata (id, foreign_artist_id, name) VALUES (1, 'a', 'Artist');
             INSERT INTO artists (id, artist_metadata_id, clean_name, path, tags) VALUES (7, 1, 'artist', '/music', '[1]');
             INSERT INTO albums (id, foreign_album_id, artist_metadata_id, title, clean_title, album_type)
               VALUES (11, 'b', 1, 'Album', 'album', 'Album');
             INSERT INTO album_releases (id, foreign_release_id, album_id, title, status, track_count, monitored)
               VALUES (5, 'r', 11, 'Album', 'Official', 1, 1);
             INSERT INTO track_files (id, album_id, path, size, quality, date_added, modified)
               VALUES (31, 11, '/music/a.flac', 3, '{\"quality\": 6}', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
             INSERT INTO tracks (id, foreign_track_id, foreign_recording_id, album_release_id, artist_metadata_id,
                                 title, track_file_id, medium_number, absolute_track_number)
               VALUES (41, 't', 't', 5, 1, 'Track', 31, 1, 1);",
        )?;
        for c in &connections {
            crate::store::providers::insert_provider(conn, c)?;
        }
        Ok(())
    })
    .unwrap();
    db
}

#[tokio::test]
async fn every_event_runs_the_script() {
    let folder = std::env::temp_dir().join(format!("unarr-lidarr-script-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let (text, script, out) = (folder.join("text"), folder.join("script"), folder.join("out"));
    std::fs::write(
        &text,
        format!(
            "#!/bin/sh\necho \"$lidarr_eventtype $lidarr_artist_tags $lidarr_album_id\" >> '{}'\n",
            out.display()
        ),
    )
    .unwrap();
    // Copied by another process, which leaves no writer open here.
    let copied = std::process::Command::new("cp")
        .args([&text, &script])
        .status()
        .unwrap();
    assert!(copied.success());
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let connection = |id: i64, tags: Vec<i64>, on: bool| Provider {
        kind: ProviderKind::Notification,
        id,
        name: format!("Script {id}"),
        implementation: "CustomScript".into(),
        config_contract: "CustomScriptSettings".into(),
        settings: json!({"path": script, "arguments": ""}),
        tags,
        attributes: crate::music::notifications::FLAGS
            .iter()
            .map(|flag| (flag.to_string(), json!(on || *flag == "onDownloadFailure")))
            .collect(),
    };
    // One that runs, one for other artists (and for no artist: health and
    // updates look at no tag), one that asks for an event with no script,
    // one whose settings are invalid (`ProviderFactory.Active()`).
    let mut other = connection(2, vec![2], true);
    for flag in ["onHealthIssue", "onHealthRestored", "onApplicationUpdate"] {
        other.attributes[flag] = json!(false);
    }
    let mut invalid = connection(4, vec![], true);
    invalid.settings["arguments"] = json!("-v");
    let connections = [
        connection(1, vec![1], true),
        other,
        connection(3, vec![], false),
        invalid,
    ];
    let test = MusicNotificationDefinition::from_provider(&connections[0]);
    let db = library_with(connections.to_vec());
    let base = Arc::new(Notifier::new(db.clone(), identity(), now()));
    let notifier = MusicNotifier::new(base.clone());

    let mut artist = library().artist;
    artist.tags = vec![1];
    let mut remote = remote("Artist-Album-CD-FLAC-2009-GROUP", vec![album()]);
    remote.artist = Some(Arc::new(artist.clone()));
    notifier.on_grab(&grab_info(&remote, None), now()).await;
    let events = [
        MusicImportEvent::TrackFileRetagged(Box::new(retagged(false, Vec::new()))),
        MusicImportEvent::AlbumImported(Box::new(import(vec![], vec![], false))),
        MusicImportEvent::ArtistRenamed {
            artist_id: 7,
            renamed: vec![(file(31, "/music/b.flac"), "/music/a.flac".into())],
        },
    ];
    let downloads = crate::music::downloads::MusicDownloads::new(
        db.clone(),
        crate::downloadclients::DownloadClientService::new(db.clone()),
    );
    notifier.on_import_events(&events, &downloads, now()).await;
    notifier.on_artist_add(7, now()).await;
    notifier.on_artist_delete(&artist, false, now()).await;
    notifier.on_album_delete(&album(), &artist, false, now()).await;
    base.on_health_issue(&check(), now()).await;
    base.on_health_restored(&check(), now()).await;
    let update = ApplicationUpdateMessage::new("Lidarr", "0.1.0", "0.2.0");
    base.on_application_update(&update, now()).await;
    let TestOutcome::Failures(failures) = notifier.test(&test, now()).await else {
        panic!("a script's test ends in failures");
    };
    assert!(failures.is_empty(), "{failures:?}");

    let ran = std::fs::read_to_string(&out).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(
        ran.lines().map(str::trim_end).collect::<Vec<_>>(),
        [
            "Grab rock",
            "TrackRetag rock 11",
            "AlbumDownload rock 11",
            "Rename rock",
            "ArtistAdd rock",
            "ArtistDeleted rock",
            "AlbumDeleted rock 11",
            "HealthIssue",
            "HealthRestored",
            "ApplicationUpdate",
            "Test",
        ]
    );
}
