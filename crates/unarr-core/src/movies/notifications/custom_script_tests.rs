//! Radarr's custom scripts: the whole set of variables of each event
//! against what `CustomScript.cs` of the pinned version gives for the same
//! input, and the way an event reaches the script. What the runner does
//! with a slow or endless script is the series side's to test.

use serde_json::json;

use super::*;
use crate::db::Db;
use crate::downloadclients::{ClientKind, DownloadClientItem};
use crate::downloads::{TrackedDownloadState, TrackedDownloadStatus};
use crate::model::{Protocol, ProviderKind};
use crate::movies::decision::testing::{movie as plain_movie, release as release_info, remote};
use crate::movies::import::events::{MovieFileDeleted, MovieImported, MovieManualInteractionRequired};
use crate::movies::import::local::LocalMovie;
use crate::notifications::custom_script_tests::{assert_variables, Folder};
use crate::notifications::Identity;
use crate::store;

const NULL: &str = "Object reference not set to an instance of an object.";

fn now() -> DateTime<Utc> {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn identity() -> Identity {
    Identity {
        instance_name: "Radarr (4K)".into(),
        app_name: "Radarr".into(),
        ..Identity::default()
    }
}

fn tags() -> Vec<Tag> {
    ["western", "space", "other"]
        .iter()
        .zip(1..)
        .map(|(label, id)| Tag {
            id,
            label: label.to_string(),
        })
        .collect()
}

/// What a builder gives with an application URL and the tags of the library.
fn with_context<T>(build: impl FnOnce(&Context<'_>) -> T) -> T {
    build(&Context {
        identity: &identity(),
        application_url: "https://radarr.test",
        tags: &tags(),
        now: now(),
    })
}

const INSTANCE: &[(&str, &str)] = &[
    ("radarr_instancename", "Radarr (4K)"),
    ("radarr_applicationurl", "https://radarr.test"),
];

const MOVIE: &[(&str, &str)] = &[
    ("radarr_movie_id", "7"),
    ("radarr_movie_title", "Serenity"),
    ("radarr_movie_year", "2005"),
    ("radarr_movie_originallanguage", "jpn"),
    ("radarr_movie_genres", "Action|Science Fiction"),
    ("radarr_movie_tags", "space|western"),
    ("radarr_movie_imdbid", "tt0379786"),
    ("radarr_movie_tmdbid", "16320"),
];

const PATH: &[(&str, &str)] = &[("radarr_movie_path", "/data/movies/Serenity (2005)")];

const DATES: &[(&str, &str)] = &[
    ("radarr_movie_in_cinemas_date", "09/30/2005 00:00:00"),
    ("radarr_movie_physical_release_date", "12/20/2005 13:05:09"),
];

const OVERVIEW: &[(&str, &str)] = &[("radarr_movie_overview", "A crew, a secret.")];

/// The file of [`file`], as an import and a deletion give it.
const FILE: &[(&str, &str)] = &[
    ("radarr_moviefile_id", "31"),
    ("radarr_moviefile_relativepath", "Serenity (2005).mkv"),
    (
        "radarr_moviefile_path",
        "/data/movies/Serenity (2005)/Serenity (2005).mkv",
    ),
    ("radarr_moviefile_quality", "Bluray-1080p"),
    ("radarr_moviefile_qualityversion", "2"),
    ("radarr_moviefile_releasegroup", "GROUP"),
    (
        "radarr_moviefile_scenename",
        "Serenity.2005.PROPER.1080p.BluRay.x264-GROUP",
    ),
];

const CLIENT: &[(&str, &str)] = &[
    ("radarr_download_client", "My SAB"),
    ("radarr_download_client_type", "SABnzbd"),
    ("radarr_download_id", "SABnzbd_nzo_1"),
];

pub(crate) fn movie() -> Movie {
    let mut movie = plain_movie(7, "Serenity", 2005);
    movie.path = "/data/movies/Serenity (2005)".into();
    movie.tags = vec![1, 2];
    movie.add_options = Some(json!({"addMethod": "collection"}));
    let md = &mut movie.metadata;
    md.tmdb_id = 16320;
    md.imdb_id = Some("tt0379786".into());
    md.original_language_id = 8;
    md.genres = vec!["Action".into(), "Science Fiction".into()];
    md.overview = Some("A crew, a secret.".into());
    md.in_cinemas = Some("2005-09-30T00:00:00Z".parse().unwrap());
    md.physical_release = Some("2005-12-20T13:05:09Z".parse().unwrap());
    movie
}

/// One with nothing it can lack.
fn bare_movie() -> Movie {
    let mut movie = movie();
    movie.tags.clear();
    let md = &mut movie.metadata;
    md.imdb_id = None;
    md.genres.clear();
    md.overview = None;
    md.in_cinemas = None;
    md.physical_release = None;
    // Brazilian Portuguese has a code, and it is empty.
    md.original_language_id = 30;
    movie
}

/// [`bare_movie`]'s, whose missing overview is no variable at all.
const BARE_MOVIE: &[(&str, &str)] = &[
    ("radarr_movie_id", "7"),
    ("radarr_movie_title", "Serenity"),
    ("radarr_movie_year", "2005"),
    ("radarr_movie_originallanguage", ""),
    ("radarr_movie_genres", ""),
    ("radarr_movie_tags", ""),
    ("radarr_movie_imdbid", ""),
    ("radarr_movie_tmdbid", "16320"),
];

const NO_DATES: &[(&str, &str)] = &[
    ("radarr_movie_in_cinemas_date", ""),
    ("radarr_movie_physical_release_date", ""),
];

fn quality(id: i64, version: i64) -> QualityModel {
    QualityModel {
        quality_id: id,
        version,
        ..QualityModel::default()
    }
}

pub(crate) fn file(media_info: Option<Value>) -> MovieFile {
    MovieFile {
        id: 31,
        movie_id: 7,
        relative_path: "Serenity (2005).mkv".into(),
        original_file_path: None,
        size: 8_589_934_592,
        date_added: now(),
        scene_name: Some("Serenity.2005.PROPER.1080p.BluRay.x264-GROUP".into()),
        release_group: Some("GROUP".into()),
        edition: None,
        quality: quality(7, 2),
        languages: vec![1],
        media_info,
        indexer_flags: 0,
    }
}

/// A file with nothing it can lack.
fn bare_file(id: i64, relative_path: &str) -> MovieFile {
    MovieFile {
        id,
        relative_path: relative_path.into(),
        scene_name: None,
        release_group: None,
        date_added: "2026-01-02T03:04:05Z".parse().unwrap(),
        ..file(None)
    }
}

fn client() -> ItemClientInfo {
    ItemClientInfo {
        protocol: Protocol::Usenet,
        kind: ClientKind::Sabnzbd,
        id: 1,
        name: "My SAB".into(),
        remove_completed_downloads: true,
        has_post_import_category: false,
    }
}

fn format(name: &str) -> CustomFormat {
    CustomFormat {
        id: 1,
        name: name.into(),
        include_when_renaming: false,
        specifications: Arc::new(json!([])),
    }
}

#[test]
fn grab_gives_the_originals_variables() {
    let title = "Serenity.2005.PROPER.1080p.BluRay.x264-GROUP";
    let mut info = release_info(title, now());
    info.indexer = "Indexer (Prowlarr)".into();
    info.size = 8_589_934_592;
    info.indexer_flags = 1 | 32;
    let movie = movie();
    let mut full = remote(info, &movie, quality(7, 2));
    full.custom_formats = vec![format("Proper"), format("Web, best")];
    full.custom_format_score = -10;
    let message = GrabMessage {
        movie: &movie,
        remote: &full,
        quality: quality(7, 2),
        download_client_name: "My SAB",
        download_client_type: "SABnzbd",
        download_id: Some("SABnzbd_nzo_1"),
    };
    // No path of the movie among them, in the original either.
    assert_variables(
        with_context(|c| custom_script::grab(&message, c)),
        &[
            INSTANCE,
            MOVIE,
            DATES,
            OVERVIEW,
            CLIENT,
            &[
                ("radarr_eventtype", "Grab"),
                ("radarr_release_title", title),
                ("radarr_release_indexer", "Indexer (Prowlarr)"),
                ("radarr_release_size", "8589934592"),
                ("radarr_release_releasegroup", "GROUP"),
                ("radarr_release_quality", "Bluray-1080p"),
                ("radarr_release_qualityversion", "2"),
                ("radarr_indexerflags", "G_Freeleech, G_Internal"),
                ("radarr_release_customformat", "Proper|Web, best"),
                ("radarr_release_customformatscore", "-10"),
            ],
        ],
    );
    // What a movie and a release can lack.
    let title = "Serenity 2005 720p HDTV";
    let movie = bare_movie();
    let mut info = release_info(title, now());
    (info.indexer, info.size, info.indexer_flags) = (String::new(), 0, 0);
    let bare = remote(info, &movie, quality(4, 1));
    let message = GrabMessage {
        movie: &movie,
        remote: &bare,
        quality: quality(4, 1),
        download_id: None,
        ..message
    };
    assert_variables(
        with_context(|c| custom_script::grab(&message, c)),
        &[
            INSTANCE,
            BARE_MOVIE,
            NO_DATES,
            &[
                ("radarr_eventtype", "Grab"),
                ("radarr_release_title", title),
                ("radarr_release_indexer", ""),
                ("radarr_release_size", "0"),
                ("radarr_release_releasegroup", ""),
                ("radarr_release_quality", "HDTV-720p"),
                ("radarr_release_qualityversion", "1"),
                ("radarr_indexerflags", "0"),
                ("radarr_release_customformat", ""),
                ("radarr_release_customformatscore", "0"),
                ("radarr_download_client", "My SAB"),
                ("radarr_download_client_type", "SABnzbd"),
                ("radarr_download_id", ""),
            ],
        ],
    );
}

#[test]
fn download_gives_the_originals_variables() {
    let movie = movie();
    let media = file(Some(json!({
        "audioStreams": [
            // Radarr reads the profile, which Sonarr does not.
            {"format": "eac3", "profile": "Dolby Digital Plus + Dolby Atmos",
             "channels": 6, "channelPositions": "5.1(side)", "language": "eng"},
            {"format": "aac", "channels": 2, "language": "jpn"},
            {"format": "aac", "channels": 2, "language": "eng"},
        ],
        "subtitleStreams": [{"language": "eng"}, {"language": "ita"}, {"language": "eng"}],
        "height": 1080,
        "width": 1920,
        // Its scene name says x264: the original gives none here.
        "videoFormat": "h264",
        "videoCodecID": "",
        "videoHdrFormat": "dolbyVisionHdr10",
    })));
    let old = [
        DeletedMovieFile {
            file: bare_file(21, "old 1.mkv"),
            recycle_bin_path: Some("/bin2/old 1.mkv".into()),
        },
        DeletedMovieFile {
            file: bare_file(22, "old 2.mkv"),
            recycle_bin_path: None,
        },
    ];
    let formats = [format("Proper"), format("DV")];
    let client = client();
    let release = GrabbedMovieRelease {
        title: "Serenity.2005.1080p-GROUP".into(),
        indexer: Some("Indexer (Prowlarr)".into()),
        size: 4_294_967_296,
        indexer_flags: 0,
        movie_ids: vec![7],
    };
    let upgrade = DownloadMessage {
        movie: &movie,
        file: &media,
        old_files: &old,
        source_path: "/downloads/movies/Serenity/serenity.mkv",
        client: Some(&client),
        download_id: Some("SABnzbd_nzo_1"),
        release: Some(&release),
        custom_formats: &formats,
        custom_format_score: 1500,
    };
    let source: &[(&str, &str)] = &[
        ("radarr_eventtype", "Download"),
        (
            "radarr_moviefile_sourcepath",
            "/downloads/movies/Serenity/serenity.mkv",
        ),
        ("radarr_moviefile_sourcefolder", "/downloads/movies/Serenity"),
    ];
    assert_variables(
        with_context(|c| custom_script::download(&upgrade, c)),
        &[
            INSTANCE,
            MOVIE,
            PATH,
            DATES,
            OVERVIEW,
            FILE,
            CLIENT,
            source,
            &[
                ("radarr_isupgrade", "True"),
                ("radarr_moviefile_mediainfo_audiochannels", "5.1"),
                ("radarr_moviefile_mediainfo_audiocodec", "EAC3 Atmos"),
                ("radarr_moviefile_mediainfo_audiolanguages", "eng / jpn"),
                ("radarr_moviefile_mediainfo_languages", "eng / jpn / eng"),
                ("radarr_moviefile_mediainfo_height", "1080"),
                ("radarr_moviefile_mediainfo_width", "1920"),
                ("radarr_moviefile_mediainfo_subtitles", "eng / ita / eng"),
                ("radarr_moviefile_mediainfo_videocodec", "h264"),
                ("radarr_moviefile_mediainfo_videodynamicrangetype", "DV HDR10"),
                ("radarr_moviefile_customformat", "Proper|DV"),
                ("radarr_moviefile_customformatscore", "1500"),
                ("radarr_release_indexer", "Indexer (Prowlarr)"),
                ("radarr_release_size", "4294967296"),
                ("radarr_release_title", "Serenity.2005.1080p-GROUP"),
                ("radarr_deletedrelativepaths", "old 1.mkv|old 2.mkv"),
                (
                    "radarr_deletedpaths",
                    "/data/movies/Serenity (2005)/old 1.mkv|/data/movies/Serenity (2005)/old 2.mkv",
                ),
                (
                    "radarr_deleteddateadded",
                    "01/02/2026 03:04:05|01/02/2026 03:04:05",
                ),
                ("radarr_deletedrecyclebinpaths", "/bin2/old 1.mkv|"),
            ],
        ],
    );
    // A first import by hand, of a file and a movie nothing is known
    // about: no `Radarr_Deleted*`, no `Radarr_Release_*`, no overview.
    let (movie, unknown) = (bare_movie(), bare_file(31, "Serenity (2005).mkv"));
    let first = DownloadMessage {
        movie: &movie,
        file: &unknown,
        old_files: &[],
        client: None,
        download_id: None,
        release: None,
        custom_formats: &[],
        custom_format_score: 0,
        ..upgrade
    };
    assert_variables(
        with_context(|c| custom_script::download(&first, c)),
        &[
            INSTANCE,
            BARE_MOVIE,
            PATH,
            NO_DATES,
            FILE,
            source,
            &[
                ("radarr_isupgrade", "False"),
                ("radarr_moviefile_releasegroup", ""),
                ("radarr_moviefile_scenename", ""),
                ("radarr_download_client", ""),
                ("radarr_download_client_type", ""),
                ("radarr_download_id", ""),
                ("radarr_moviefile_mediainfo_audiochannels", ""),
                ("radarr_moviefile_mediainfo_audiocodec", ""),
                ("radarr_moviefile_mediainfo_audiolanguages", ""),
                ("radarr_moviefile_mediainfo_languages", ""),
                ("radarr_moviefile_mediainfo_height", ""),
                ("radarr_moviefile_mediainfo_width", ""),
                ("radarr_moviefile_mediainfo_subtitles", ""),
                ("radarr_moviefile_mediainfo_videocodec", ""),
                ("radarr_moviefile_mediainfo_videodynamicrangetype", ""),
                ("radarr_moviefile_customformat", ""),
                ("radarr_moviefile_customformatscore", "0"),
            ],
        ],
    );
}

pub(crate) fn renamed(movie: &Movie, file: MovieFile, original: &str) -> MovieFileRenamed {
    MovieFileRenamed {
        movie: movie.clone(),
        file,
        original_path: format!("{}/{original}", movie.path),
    }
}

#[test]
fn rename_gives_the_originals_variables() {
    let movie = movie();
    let files = [
        renamed(&movie, file(None), "a.mkv"),
        renamed(&movie, bare_file(32, "b2.mkv"), "extra/b.mkv"),
    ];
    // No overview among them, in the original either.
    assert_variables(
        with_context(|c| custom_script::rename(&movie, &files, c)),
        &[
            INSTANCE,
            MOVIE,
            PATH,
            DATES,
            &[
                ("radarr_eventtype", "Rename"),
                ("radarr_moviefile_ids", "31,32"),
                ("radarr_moviefile_relativepaths", "Serenity (2005).mkv|b2.mkv"),
                (
                    "radarr_moviefile_paths",
                    "/data/movies/Serenity (2005)/Serenity (2005).mkv|/data/movies/Serenity (2005)/b2.mkv",
                ),
                ("radarr_moviefile_previousrelativepaths", "a.mkv|extra/b.mkv"),
                (
                    "radarr_moviefile_previouspaths",
                    "/data/movies/Serenity (2005)/a.mkv|/data/movies/Serenity (2005)/extra/b.mkv",
                ),
            ],
        ],
    );
}

#[test]
fn movie_added_gives_the_originals_variables() {
    let mut movie = movie();
    for (sent, method) in [
        (json!({"addMethod": "collection"}), "Collection"),
        (json!({"addMethod": "List"}), "List"),
        (json!({}), "Manual"),
    ] {
        movie.add_options = Some(sent);
        // Neither dates nor overview, in the original either.
        assert_variables(
            with_context(|c| custom_script::movie_added(&movie, c)),
            &[
                INSTANCE,
                MOVIE,
                PATH,
                &[
                    ("radarr_eventtype", "MovieAdded"),
                    ("radarr_movie_addmethod", method),
                ],
            ],
        );
    }
    movie.add_options = None;
    assert_eq!(
        with_context(|c| custom_script::movie_added(&movie, c)),
        Err(NULL.into())
    );
}

#[test]
fn movie_file_delete_gives_the_originals_variables() {
    let message = MovieFileDeleteMessage {
        movie: &movie(),
        file: &file(None),
        reason: DeleteReason::MissingFromDisk,
    };
    assert_variables(
        with_context(|c| custom_script::movie_file_delete(&message, c)),
        &[
            INSTANCE,
            MOVIE,
            PATH,
            OVERVIEW,
            FILE,
            &[
                ("radarr_eventtype", "MovieFileDelete"),
                ("radarr_moviefile_deletereason", "MissingFromDisk"),
                ("radarr_moviefile_size", "8589934592"),
            ],
        ],
    );
}

#[test]
fn movie_delete_gives_the_originals_variables() {
    let movie = movie();
    let size: &[(&str, &str)] = &[("radarr_movie_folder_size", "42")];
    // The folder's size is there only when a file went.
    for (deleted_files, file_size, text, more) in [
        (true, Some(42), "True", size),
        (true, None, "True", &[]),
        (false, Some(42), "False", &[]),
    ] {
        let message = MovieDeleteMessage {
            movie: &movie,
            deleted_files,
            file_size,
        };
        assert_variables(
            with_context(|c| custom_script::movie_delete(&message, c)),
            &[
                INSTANCE,
                MOVIE,
                PATH,
                OVERVIEW,
                more,
                &[
                    ("radarr_eventtype", "MovieDelete"),
                    ("radarr_movie_deletedfiles", text),
                ],
            ],
        );
    }
}

/// `IsoLanguages.Get` is null for these, and the original reads its code,
/// in every event but Manual Interaction Required.
#[test]
fn a_language_without_a_code_stops_the_script() {
    let mut movie = movie();
    for (language, code) in [(0, None), (19, None), (-2, None), (15, Some("nor"))] {
        movie.metadata.original_language_id = language;
        let got = with_context(|c| custom_script::movie_added(&movie, c));
        match code {
            Some(code) => assert!(got
                .unwrap()
                .iter()
                .any(|v| v == ("radarr_movie_originallanguage", code))),
            None => assert_eq!(got, Err(NULL.into()), "{language}"),
        }
    }
}

fn check() -> HealthCheck {
    HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing root folder: /data/movies".into(),
        wiki_url: "https://wiki.servarr.com/radarr/system#missing-root-folder".into(),
    }
}

#[test]
fn health_gives_the_originals_variables() {
    for (restored, event, prefix) in [
        (false, "HealthIssue", "issue"),
        (true, "HealthRestored", "restored"),
    ] {
        let names = ["level", "message", "type", "wiki"].map(|n| format!("radarr_health_{prefix}_{n}"));
        assert_variables(
            Ok(with_context(|c| base_script::health(&check(), restored, c))),
            &[
                INSTANCE,
                &[
                    ("radarr_eventtype", event),
                    (&names[0], "Error"),
                    (&names[1], "Missing root folder: /data/movies"),
                    (&names[2], "RootFolderCheck"),
                    (
                        &names[3],
                        "https://wiki.servarr.com/radarr/system#missing-root-folder",
                    ),
                ],
            ],
        );
    }
}

#[test]
fn application_update_gives_the_originals_variables() {
    let update = ApplicationUpdateMessage::new("Radarr", "0.1.0", "0.2.0");
    assert_variables(
        Ok(with_context(|c| base_script::application_update(&update, c))),
        &[
            INSTANCE,
            &[
                ("radarr_eventtype", "ApplicationUpdate"),
                ("radarr_update_message", "Radarr updated from 0.1.0 to 0.2.0"),
                ("radarr_update_newversion", "0.2.0"),
                ("radarr_update_previousversion", "0.1.0"),
            ],
        ],
    );
}

pub(crate) fn tracked(remote: Option<RemoteMovie>) -> TrackedMovieDownload {
    let mut item = DownloadClientItem::new(client(), "SABnzbd_nzo_1", "Serenity.2005.1080p-GROUP");
    item.total_size = 4_294_967_296;
    TrackedMovieDownload {
        download_client: 1,
        protocol: Protocol::Usenet,
        item,
        import_item: None,
        state: TrackedDownloadState::ImportBlocked,
        status: TrackedDownloadStatus::Warning,
        remote,
        status_messages: Vec::new(),
        indexer: None,
        added: None,
        is_trackable: true,
        has_notified_manual_interaction_required: false,
        movie_by_id: false,
    }
}

#[test]
fn manual_interaction_gives_the_originals_variables() {
    let tracked = tracked(None);
    let variables = |movie| {
        let message = ManualInteractionMessage {
            movie,
            remote: None,
            quality: None,
            tracked: &tracked,
            release: None,
        };
        Ok(with_context(|c| {
            custom_script::manual_interaction_required(&message, c)
        }))
    };
    let download: &[(&str, &str)] = &[
        ("radarr_eventtype", "ManualInteractionRequired"),
        ("radarr_download_size", "4294967296"),
        ("radarr_download_title", "Serenity.2005.1080p-GROUP"),
    ];
    let movie = movie();
    assert_variables(
        variables(Some(&movie)),
        &[INSTANCE, MOVIE, PATH, OVERVIEW, CLIENT, download],
    );
    // A language without a code is left out here, and no failure.
    let mut unknown = movie.clone();
    unknown.metadata.original_language_id = 0;
    let known: Vec<_> = MOVIE
        .iter()
        .filter(|(name, _)| *name != "radarr_movie_originallanguage")
        .copied()
        .collect();
    assert_variables(
        variables(Some(&unknown)),
        &[INSTANCE, &known, PATH, OVERVIEW, CLIENT, download],
    );
    // Without a movie: what is null is left out, the rest is empty.
    assert_variables(
        variables(None),
        &[
            INSTANCE,
            CLIENT,
            download,
            &[
                ("radarr_movie_genres", ""),
                ("radarr_movie_tags", ""),
                ("radarr_movie_imdbid", ""),
            ],
        ],
    );
}

// How an event reaches the script.

fn connection(id: i64, path: &str) -> Provider {
    let attributes: serde_json::Map<String, Value> =
        FLAGS.iter().map(|f| (f.to_string(), json!(true))).collect();
    Provider {
        kind: ProviderKind::Notification,
        id,
        name: format!("Script {id}"),
        implementation: "CustomScript".into(),
        config_contract: "CustomScriptSettings".into(),
        settings: json!({"path": path, "arguments": ""}),
        tags: Vec::new(),
        attributes: Value::Object(attributes),
    }
}

fn notifier(connections: Vec<Provider>) -> MovieNotifier {
    let db = Db::open_in_memory_for(crate::Personality::Radarr).unwrap();
    db.call_blocking(move |conn| {
        for tag in tags() {
            store::catalog::insert_tag(conn, &tag)?;
        }
        for c in &connections {
            store::providers::insert_provider(conn, c)?;
        }
        Ok(())
    })
    .unwrap();
    let started = now() - chrono::Duration::days(1);
    MovieNotifier::new(Arc::new(Notifier::new(db, identity(), started)))
}

/// The variables a script really has: all of an event's, and none for
/// what is missing.
#[tokio::test]
async fn an_added_movie_runs_the_script_with_its_variables() {
    let folder = Folder::new("radarr-added");
    let script = folder.script(
        "script",
        &format!("env | grep -i ^radarr_ > '{}'", folder.path("out")),
    );
    let n = notifier(vec![connection(1, &script)]);
    n.on_movies_added(&[bare_movie()], now()).await;
    let mut lines = folder.lines("out");
    lines.sort();
    assert_eq!(
        lines,
        [
            "radarr_applicationurl=",
            "radarr_eventtype=MovieAdded",
            "radarr_instancename=Radarr (4K)",
            "radarr_movie_addmethod=Collection",
            "radarr_movie_genres=",
            "radarr_movie_id=7",
            "radarr_movie_imdbid=",
            "radarr_movie_originallanguage=",
            "radarr_movie_path=/data/movies/Serenity (2005)",
            "radarr_movie_tags=",
            "radarr_movie_title=Serenity",
            "radarr_movie_tmdbid=16320",
            "radarr_movie_year=2005",
        ]
    );
}

/// `ProviderFactory.Active()`: a connection whose settings break their own
/// rules is not used, a script in one of Radarr's system folders included,
/// and counts no failure.
#[tokio::test]
async fn a_connection_with_invalid_settings_is_not_used() {
    let folder = Folder::new("radarr-invalid");
    let script = |name: &str| folder.script(name, &format!("echo {name} >> '{}'", folder.path("out")));
    let mut arguments = connection(1, &script("arguments"));
    arguments.settings["arguments"] = json!("-v");
    let system = connection(2, "/usr/local/bin/unarr-not-there");
    let n = notifier(vec![arguments, system, connection(3, &script("valid"))]);
    n.on_movies_added(&[bare_movie()], now()).await;
    assert_eq!(folder.lines("out"), ["valid"]);
    assert_eq!(n.definitions().await.unwrap().len(), 3);
    let statuses = n
        .base()
        .db()
        .call(|conn| store::provider_status::provider_statuses(conn, ProviderKind::Notification))
        .await
        .unwrap();
    assert!(
        statuses.iter().all(|(_, s)| s.escalation_level == 0),
        "{statuses:?}"
    );
}

#[tokio::test]
async fn every_event_runs_the_script() {
    let folder = Folder::new("radarr-events");
    let out = folder.path("out");
    let script = folder.script("script", &format!("echo $radarr_eventtype >> '{out}'"));
    let n = notifier(vec![connection(1, &script)]);
    let movie = movie();
    let grabbed = remote(
        release_info("Serenity.2005.1080p.BluRay.x264-GROUP", now()),
        &movie,
        quality(7, 1),
    );
    let sab = Provider {
        kind: ProviderKind::DownloadClient,
        implementation: "Sabnzbd".into(),
        settings: json!({"host": "sab.test", "port": 8080}),
        ..connection(1, "")
    };
    let sab = DownloadClientDefinition::from_provider(
        crate::downloadclients::App::of(crate::Personality::Radarr),
        &sab,
    )
    .unwrap();
    n.on_grab(&grabbed, &sab, None, now()).await;
    let mut unknown = grabbed.clone();
    unknown.movie = None;
    let events = [
        MovieImportEvent::Imported(Box::new(MovieImported {
            local: LocalMovie {
                movie: Some(movie.clone()),
                ..LocalMovie::default()
            },
            file: file(None),
            old_files: Vec::new(),
            new_download: true,
            client: None,
            download_id: None,
        })),
        MovieImportEvent::MovieRenamed {
            movie_id: movie.id,
            renamed: vec![renamed(&movie, file(None), "a.mkv")],
        },
        MovieImportEvent::FileDeleted(Box::new(MovieFileDeleted {
            file: file(None),
            movie: movie.clone(),
            reason: DeleteReason::Manual,
        })),
        // Without a movie too.
        MovieImportEvent::ManualInteractionRequired(Box::new(MovieManualInteractionRequired {
            tracked: tracked(Some(unknown)),
            release: None,
        })),
    ];
    n.on_import_events(&events, now()).await;
    let movies = [movie];
    n.on_movies_added(&movies, now()).await;
    n.on_movies_deleted(&movies, &HashMap::new(), true, now()).await;
    n.on_health_issue(&check(), now()).await;
    n.on_health_restored(&check(), now()).await;
    let update = ApplicationUpdateMessage::new("Radarr", "0.1.0", "0.2.0");
    n.on_application_update(&update, now()).await;
    assert_eq!(
        folder.lines("out"),
        [
            "Grab",
            "Download",
            "Rename",
            "MovieFileDelete",
            "ManualInteractionRequired",
            "MovieAdded",
            "MovieDelete",
            "HealthIssue",
            "HealthRestored",
            "ApplicationUpdate",
        ]
    );
}

/// `Handle(MoviesImportedEvent)`: a connection that fails for one movie of
/// a list is told of no other, and has failed once.
#[tokio::test]
async fn a_list_of_movies_stops_at_a_script_that_does_not_start() {
    let folder = Folder::new("radarr-list");
    let good = folder.script("good", &format!("echo x >> '{}'\nexit 3", folder.path("out")));
    let n = notifier(vec![connection(1, &folder.path("absent")), connection(2, &good)]);
    n.on_movies_added(&[movie(), movie(), movie()], now()).await;
    // An exit code is no failure.
    assert_eq!(folder.lines("out"), ["x", "x", "x"]);
    let once = notifier(vec![connection(1, &folder.path("absent"))]);
    once.on_movies_added(&[movie()], now()).await;
    let level = |n: &MovieNotifier, id: i64| {
        n.base()
            .db()
            .call_blocking(move |conn| {
                store::provider_status::provider_status(conn, ProviderKind::Notification, id)
            })
            .unwrap()
            .escalation_level
    };
    assert!(level(&once, 1) > 0);
    assert_eq!(level(&n, 1), level(&once, 1));
    assert_eq!(level(&n, 2), 0);
}

#[test]
fn the_settings_are_checked() {
    let failures = |settings: Value| {
        let mut p = connection(1, "");
        p.settings = settings;
        MovieNotificationDefinition::from_provider(&p)
            .validate_settings()
            .into_iter()
            .map(|f| (f.property_name, f.error_message))
            .collect::<Vec<_>>()
    };
    assert_eq!(failures(json!({"path": "/config/on import.sh"})), []);
    assert_eq!(failures(json!({"path": "/usr/local/on import.sh"})), []);
    // Radarr's own system folders, from 7.1 on.
    for folder in ["/usr/sbin", "/usr/local/bin", "/usr/local/sbin"] {
        assert_eq!(
            failures(json!({"path": format!("{folder}/on import.sh")})),
            [(
                "Path".to_string(),
                format!("Must not be a descendant of '{folder}'")
            )]
        );
    }
    assert_eq!(
        failures(json!({"path": "/bin/sh", "arguments": "-v"})),
        [
            (
                "Path".to_string(),
                "Must not be a descendant of '/bin'".to_string()
            ),
            (
                "Arguments".to_string(),
                "Arguments are no longer supported for custom scripts".to_string()
            ),
        ]
    );
}
