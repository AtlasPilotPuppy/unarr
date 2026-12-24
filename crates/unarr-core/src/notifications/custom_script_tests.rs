//! Sonarr's custom scripts: the whole set of variables of each event
//! against what `CustomScript.cs` of the pinned version gives for the same
//! input, and the way an event reaches the script and is recorded.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::script::Variables;
use super::*;
use crate::downloadclients::{ClientKind, DownloadClientItem};
use crate::downloads::{TrackedDownloadState, TrackedDownloadStatus};
use crate::health::HealthType;
use crate::mediafiles::events::EpisodeFileRenamed;
use crate::model::{
    CustomFormat, Episode, EpisodeFile, Protocol, Provider, ProviderKind, QualityModel, ReleaseType, Series,
    SeriesType, Tag,
};
use crate::prowlarr::notifications::{script_variables, GrabEvent, GrabTrigger};

fn now() -> DateTime<Utc> {
    "2026-12-21T09:00:00Z".parse().unwrap()
}

fn identity() -> Identity {
    Identity {
        instance_name: "Sonarr (4K)".into(),
        app_name: "Sonarr".into(),
        ..Identity::default()
    }
}

/// What a builder gives with an application URL and the tags of the library.
fn with_context<T>(build: impl FnOnce(&Context<'_>) -> T) -> T {
    build(&Context {
        identity: &identity(),
        application_url: "https://sonarr.test",
        tags: &[
            Tag {
                id: 1,
                label: "western".into(),
            },
            Tag {
                id: 2,
                label: "space".into(),
            },
            Tag {
                id: 3,
                label: "other".into(),
            },
        ],
        now: now(),
    })
}

/// The variables are these and no others, each once.
#[track_caller]
pub(crate) fn assert_variables(got: Result<Variables, String>, groups: &[&[(&str, &str)]]) {
    let got = got.unwrap();
    let count = got.iter().count();
    let got: BTreeMap<&str, &str> = got.iter().collect();
    assert_eq!(got.len(), count, "a variable is set twice");
    let expected: BTreeMap<&str, &str> = groups.iter().flat_map(|g| g.iter().copied()).collect();
    for (name, value) in &expected {
        assert_eq!(got.get(name), Some(value), "{name}");
    }
    let more: Vec<_> = got.keys().filter(|name| !expected.contains_key(*name)).collect();
    assert!(more.is_empty(), "not the original's: {more:?}");
}

const INSTANCE: &[(&str, &str)] = &[
    ("sonarr_instancename", "Sonarr (4K)"),
    ("sonarr_applicationurl", "https://sonarr.test"),
];

const SERIES: &[(&str, &str)] = &[
    ("sonarr_series_id", "7"),
    ("sonarr_series_title", "Firefly"),
    ("sonarr_series_titleslug", "firefly"),
    ("sonarr_series_tvdbid", "1007"),
    ("sonarr_series_tvmazeid", "180"),
    ("sonarr_series_tmdbid", "1437"),
    ("sonarr_series_imdbid", "tt0303461"),
    ("sonarr_series_type", "Anime"),
    ("sonarr_series_year", "2002"),
    ("sonarr_series_originallanguage", "jpn"),
    ("sonarr_series_genres", "Drama|Science Fiction"),
    ("sonarr_series_tags", "space|western"),
];

const SERIES_PATH: &[(&str, &str)] = &[("sonarr_series_path", "/data/tv/Firefly")];

/// The file of [`file`], as an import and a deletion give it.
const FILE: &[(&str, &str)] = &[
    ("sonarr_episodefile_id", "31"),
    ("sonarr_episodefile_episodecount", "2"),
    (
        "sonarr_episodefile_relativepath",
        "Season 1/Firefly - S01E01-E02.mkv",
    ),
    (
        "sonarr_episodefile_path",
        "/data/tv/Firefly/Season 1/Firefly - S01E01-E02.mkv",
    ),
    ("sonarr_episodefile_episodeids", "11,12"),
    ("sonarr_episodefile_seasonnumber", "1"),
    ("sonarr_episodefile_episodenumbers", "1,2"),
    ("sonarr_episodefile_episodeairdates", "2002-09-20,"),
    ("sonarr_episodefile_episodeairdatesutc", "09/21/2002 00:05:09,"),
    (
        "sonarr_episodefile_episodetitles",
        "The Train Job|Bushwhacked, part 2",
    ),
    ("sonarr_episodefile_episodeoverviews", "A train, a job.|"),
    ("sonarr_episodefile_quality", "WEBDL-1080p"),
    ("sonarr_episodefile_qualityversion", "2"),
    ("sonarr_episodefile_releasegroup", "GROUP"),
    (
        "sonarr_episodefile_scenename",
        "Firefly.S01E01E02.PROPER.1080p.WEB-DL-GROUP",
    ),
];

const NO_CLIENT: &[(&str, &str)] = &[
    ("sonarr_download_client", ""),
    ("sonarr_download_client_type", ""),
    ("sonarr_download_id", ""),
];

const CLIENT: &[(&str, &str)] = &[
    ("sonarr_download_client", "My SAB"),
    ("sonarr_download_client_type", "SABnzbd"),
    ("sonarr_download_id", "SABnzbd_nzo_1"),
];

pub(crate) fn series() -> Series {
    let mut series = crate::store::series::tests::sample(7);
    series.tv_maze_id = 180;
    series.tmdb_id = 1437;
    series.series_type = SeriesType::Anime;
    series.original_language_id = 8;
    series.tags = vec![1, 2];
    series
}

/// One with everything, one with nothing it can lack.
pub(crate) fn episodes() -> Vec<Episode> {
    let mut first = crate::tv::refresh::blank_episode();
    first.id = 11;
    first.season_number = 1;
    first.episode_number = 1;
    first.absolute_episode_number = Some(1);
    first.title = Some("The Train Job".into());
    first.overview = Some("A train, a job.".into());
    first.air_date = Some("2002-09-20".parse().unwrap());
    first.air_date_utc = Some("2002-09-21T00:05:09Z".parse().unwrap());
    let mut second = crate::tv::refresh::blank_episode();
    second.id = 12;
    second.season_number = 1;
    second.episode_number = 2;
    second.title = Some("Bushwhacked, part 2".into());
    vec![first, second]
}

pub(crate) fn quality(id: i64, version: i64) -> QualityModel {
    QualityModel {
        quality_id: id,
        version,
        ..QualityModel::default()
    }
}

pub(crate) fn file(media_info: Option<Value>) -> EpisodeFile {
    EpisodeFile {
        id: 31,
        series_id: 7,
        season_number: 1,
        relative_path: "Season 1/Firefly - S01E01-E02.mkv".into(),
        original_file_path: None,
        size: 1_395_864_371,
        date_added: now(),
        scene_name: Some("Firefly.S01E01E02.PROPER.1080p.WEB-DL-GROUP".into()),
        release_group: Some("GROUP".into()),
        release_hash: None,
        quality: quality(3, 2),
        languages: vec![1],
        media_info,
        indexer_flags: 0,
        release_type: ReleaseType::MultiEpisode,
    }
}

/// A file with nothing it can lack.
fn bare_file(id: i64, relative_path: &str) -> EpisodeFile {
    EpisodeFile {
        id,
        relative_path: relative_path.into(),
        scene_name: None,
        release_group: None,
        quality: quality(4, 1),
        date_added: "2026-01-02T03:04:05Z".parse().unwrap(),
        release_type: ReleaseType::SingleEpisode,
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

fn release() -> GrabbedRelease {
    GrabbedRelease {
        title: "Firefly.S01.1080p.WEB-DL-GROUP".into(),
        indexer: Some("Indexer (Prowlarr)".into()),
        size: 4_294_967_296,
        release_type: ReleaseType::SeasonPack,
        episode_ids: vec![11, 12],
    }
}

fn format(name: &str) -> CustomFormat {
    CustomFormat {
        id: 1,
        name: name.into(),
        include_when_renaming: false,
        specifications: std::sync::Arc::new(json!([])),
    }
}

pub(crate) fn remote(title: &str) -> RemoteEpisode {
    let mut remote = RemoteEpisode::new(crate::indexers::rss::ReleaseInfo {
        title: title.into(),
        ..Default::default()
    });
    remote.parsed = crate::parser::parse_title(title);
    remote
}

#[test]
fn grab_gives_the_originals_variables() {
    let title = "Firefly.S01E01E02.PROPER.1080p.WEB-DL.x264-GROUP";
    let mut remote = remote(title);
    remote.release.indexer = "Indexer (Prowlarr)".into();
    remote.release.size = 1_395_864_371;
    remote.release.indexer_flags =
        crate::indexers::rss::flags::FREELEECH | crate::indexers::rss::flags::INTERNAL;
    remote.custom_formats = vec![format("Proper"), format("Web, best")];
    remote.custom_format_score = -10;
    let (series, episodes) = (series(), episodes());
    let message = |remote, download_id| GrabMessage {
        series: &series,
        episodes: &episodes,
        remote,
        quality: quality(3, 2),
        download_client_name: "My SAB",
        download_client_type: "SABnzbd",
        download_id,
    };
    // No path of the series among them, in the original either.
    let common: &[(&str, &str)] = &[
        ("sonarr_eventtype", "Grab"),
        ("sonarr_release_episodecount", "2"),
        ("sonarr_release_seasonnumber", "1"),
        ("sonarr_release_episodenumbers", "1,2"),
        ("sonarr_release_absoluteepisodenumbers", "1,"),
        ("sonarr_release_episodeairdates", "2002-09-20,"),
        ("sonarr_release_episodeairdatesutc", "09/21/2002 00:05:09,"),
        (
            "sonarr_release_episodetitles",
            "The Train Job|Bushwhacked, part 2",
        ),
        ("sonarr_release_episodeoverviews", "A train, a job.|"),
        ("sonarr_release_quality", "WEBDL-1080p"),
        ("sonarr_release_qualityversion", "2"),
    ];
    assert_variables(
        with_context(|c| custom_script::grab(&message(&remote, Some("SABnzbd_nzo_1")), c)),
        &[
            INSTANCE,
            SERIES,
            CLIENT,
            common,
            &[
                ("sonarr_release_title", title),
                ("sonarr_release_indexer", "Indexer (Prowlarr)"),
                ("sonarr_release_size", "1395864371"),
                ("sonarr_release_releasegroup", "GROUP"),
                ("sonarr_release_indexerflags", "Freeleech, Internal"),
                ("sonarr_release_customformat", "Proper|Web, best"),
                ("sonarr_release_customformatscore", "-10"),
                ("sonarr_release_releasetype", "MultiEpisode"),
            ],
        ],
    );
    // What a release can lack.
    let title = "Firefly S01 720p HDTV";
    let bare = self::remote(title);
    assert_variables(
        with_context(|c| custom_script::grab(&message(&bare, None), c)),
        &[
            INSTANCE,
            SERIES,
            common,
            &[
                ("sonarr_release_title", title),
                ("sonarr_release_indexer", ""),
                ("sonarr_release_size", "0"),
                ("sonarr_release_releasegroup", ""),
                ("sonarr_release_indexerflags", "0"),
                ("sonarr_release_customformat", ""),
                ("sonarr_release_customformatscore", "0"),
                ("sonarr_release_releasetype", "SeasonPack"),
                ("sonarr_download_client", "My SAB"),
                ("sonarr_download_client_type", "SABnzbd"),
                ("sonarr_download_id", ""),
            ],
        ],
    );
}

#[test]
fn download_gives_the_originals_variables() {
    let (series, episodes) = (series(), episodes());
    let media = file(Some(json!({
        "audioFormat": "eac3",
        "audioCodecID": "",
        "audioProfile": "",
        "audioChannels": 6,
        "audioChannelPositions": "5.1(side)",
        "audioLanguages": ["eng", "jpn", "eng"],
        "subtitles": ["eng", "ita"],
        "height": 1080,
        "width": 1920,
        "videoFormat": "hevc",
        "videoCodecID": "x265",
        "videoHdrFormat": "dolbyVisionHdr10",
    })));
    let old = [
        DeletedEpisodeFile {
            file: bare_file(21, "Season 1/old 1.mkv"),
            recycle_bin_path: Some("/bin2/old 1.mkv".into()),
        },
        DeletedEpisodeFile {
            file: bare_file(22, "Season 1/old 2.mkv"),
            recycle_bin_path: None,
        },
    ];
    let formats = [format("Proper"), format("DV")];
    let (client, release) = (client(), release());
    let upgrade = DownloadMessage {
        series: &series,
        episodes: &episodes,
        file: &media,
        old_files: &old,
        source_path: "/downloads/tv/Firefly.S01/firefly.mkv",
        client: Some(&client),
        download_id: Some("SABnzbd_nzo_1"),
        release: Some(&release),
        custom_formats: &formats,
        custom_format_score: 1500,
    };
    let source: &[(&str, &str)] = &[
        ("sonarr_eventtype", "Download"),
        (
            "sonarr_episodefile_sourcepath",
            "/downloads/tv/Firefly.S01/firefly.mkv",
        ),
        ("sonarr_episodefile_sourcefolder", "/downloads/tv/Firefly.S01"),
    ];
    assert_variables(
        with_context(|c| custom_script::download(&upgrade, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            FILE,
            CLIENT,
            source,
            &[
                ("sonarr_isupgrade", "True"),
                ("sonarr_episodefile_mediainfo_audiochannels", "5.1"),
                ("sonarr_episodefile_mediainfo_audiocodec", "EAC3"),
                ("sonarr_episodefile_mediainfo_audiolanguages", "eng / jpn"),
                ("sonarr_episodefile_mediainfo_languages", "eng / jpn / eng"),
                ("sonarr_episodefile_mediainfo_height", "1080"),
                ("sonarr_episodefile_mediainfo_width", "1920"),
                ("sonarr_episodefile_mediainfo_subtitles", "eng / ita"),
                ("sonarr_episodefile_mediainfo_videocodec", "x265"),
                ("sonarr_episodefile_mediainfo_videodynamicrangetype", "DV HDR10"),
                ("sonarr_episodefile_customformat", "Proper|DV"),
                ("sonarr_episodefile_customformatscore", "1500"),
                ("sonarr_release_indexer", "Indexer (Prowlarr)"),
                ("sonarr_release_size", "4294967296"),
                ("sonarr_release_title", "Firefly.S01.1080p.WEB-DL-GROUP"),
                ("sonarr_release_releasetype", "SeasonPack"),
                (
                    "sonarr_deletedrelativepaths",
                    "Season 1/old 1.mkv|Season 1/old 2.mkv",
                ),
                (
                    "sonarr_deletedpaths",
                    "/data/tv/Firefly/Season 1/old 1.mkv|/data/tv/Firefly/Season 1/old 2.mkv",
                ),
                (
                    "sonarr_deleteddateadded",
                    "01/02/2026 03:04:05|01/02/2026 03:04:05",
                ),
                ("sonarr_deletedrecyclebinpaths", "/bin2/old 1.mkv|"),
            ],
        ],
    );
    // A first import by hand, of a file nothing is known about: no
    // `Sonarr_Deleted*` at all, and the rest there and empty.
    let unknown = EpisodeFile {
        media_info: None,
        ..media.clone()
    };
    let first = DownloadMessage {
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
            SERIES,
            SERIES_PATH,
            FILE,
            NO_CLIENT,
            source,
            &[
                ("sonarr_isupgrade", "False"),
                ("sonarr_episodefile_mediainfo_audiochannels", ""),
                ("sonarr_episodefile_mediainfo_audiocodec", ""),
                ("sonarr_episodefile_mediainfo_audiolanguages", ""),
                ("sonarr_episodefile_mediainfo_languages", ""),
                ("sonarr_episodefile_mediainfo_height", ""),
                ("sonarr_episodefile_mediainfo_width", ""),
                ("sonarr_episodefile_mediainfo_subtitles", ""),
                ("sonarr_episodefile_mediainfo_videocodec", ""),
                ("sonarr_episodefile_mediainfo_videodynamicrangetype", ""),
                ("sonarr_episodefile_customformat", ""),
                ("sonarr_episodefile_customformatscore", "0"),
                ("sonarr_release_indexer", ""),
                ("sonarr_release_size", ""),
                ("sonarr_release_title", ""),
                ("sonarr_release_releasetype", ""),
            ],
        ],
    );
}

#[test]
fn import_complete_gives_the_originals_variables() {
    let (series, episodes) = (series(), episodes());
    let files = [file(None), bare_file(32, "Season 1/Firefly - S01E03.mkv")];
    let (client, release) = (client(), release());
    let message = ImportCompleteMessage {
        series: &series,
        episodes: &episodes,
        files: &files,
        client: Some(&client),
        download_id: Some("SABnzbd_nzo_1"),
        release: Some(&release),
        source_path: "/downloads/tv/Firefly.S01",
        source_title: None,
        destination_path: "/data/tv/Firefly/Season 1".into(),
        release_group: Some("GROUP"),
        release_quality: quality(3, 1),
        full_season: false,
    };
    let common: &[(&str, &str)] = &[
        // Not its own name: a file's.
        ("sonarr_eventtype", "Download"),
        ("sonarr_episodefile_ids", "31|32"),
        ("sonarr_episodefile_count", "2"),
        (
            "sonarr_episodefile_relativepaths",
            "Season 1/Firefly - S01E01-E02.mkv|Season 1/Firefly - S01E03.mkv",
        ),
        (
            "sonarr_episodefile_paths",
            "/data/tv/Firefly/Season 1/Firefly - S01E01-E02.mkv|/data/tv/Firefly/Season 1/Firefly - S01E03.mkv",
        ),
        ("sonarr_episodefile_episodeids", "11,12"),
        ("sonarr_episodefile_seasonnumber", "1"),
        ("sonarr_episodefile_episodenumbers", "1,2"),
        ("sonarr_episodefile_episodeairdates", "2002-09-20,"),
        ("sonarr_episodefile_episodeairdatesutc", "09/21/2002 00:05:09,"),
        (
            "sonarr_episodefile_episodetitles",
            "The Train Job|Bushwhacked, part 2",
        ),
        ("sonarr_episodefile_episodeoverviews", "A train, a job.|"),
        ("sonarr_episodefile_qualities", "WEBDL-1080p|HDTV-720p"),
        ("sonarr_episodefile_qualityversions", "2|1"),
        ("sonarr_episodefile_releasegroups", "GROUP|"),
        (
            "sonarr_episodefile_scenenames",
            "Firefly.S01E01E02.PROPER.1080p.WEB-DL-GROUP|",
        ),
        ("sonarr_release_quality", "WEBDL-1080p"),
        ("sonarr_release_qualityversion", "1"),
        ("sonarr_sourcepath", "/downloads/tv/Firefly.S01"),
        ("sonarr_sourcefolder", "/downloads/tv"),
        ("sonarr_destinationpath", "/data/tv/Firefly/Season 1"),
        ("sonarr_destinationfolder", "/data/tv/Firefly"),
    ];
    assert_variables(
        with_context(|c| custom_script::import_complete(&message, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            CLIENT,
            common,
            &[
                ("sonarr_release_group", "GROUP"),
                ("sonarr_release_indexer", "Indexer (Prowlarr)"),
                ("sonarr_release_size", "4294967296"),
                ("sonarr_release_title", "Firefly.S01.1080p.WEB-DL-GROUP"),
                ("sonarr_release_releasetype", "SeasonPack"),
            ],
        ],
    );
    // Not grabbed by Sonarr: the release's type is the first file's.
    let untracked = ImportCompleteMessage {
        client: None,
        download_id: None,
        release: None,
        release_group: None,
        ..message
    };
    assert_variables(
        with_context(|c| custom_script::import_complete(&untracked, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            NO_CLIENT,
            common,
            &[
                ("sonarr_release_group", ""),
                ("sonarr_release_indexer", ""),
                ("sonarr_release_size", ""),
                ("sonarr_release_title", ""),
                ("sonarr_release_releasetype", "MultiEpisode"),
            ],
        ],
    );
}

#[test]
fn rename_gives_the_originals_variables() {
    let series = series();
    let renamed = |file: EpisodeFile, original_path: &str| EpisodeFileRenamed {
        series: series.clone(),
        file,
        episodes: episodes(),
        original_path: original_path.into(),
    };
    let files = [
        renamed(file(None), "/data/tv/Firefly/Season 1/a.mkv"),
        renamed(
            bare_file(32, "Season 1/b2.mkv"),
            "/data/tv/Firefly/Season 1/b.mkv",
        ),
    ];
    assert_variables(
        with_context(|c| custom_script::rename(&series, &files, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            &[
                ("sonarr_eventtype", "Rename"),
                // Joined by a comma here, by a bar in an import.
                ("sonarr_episodefile_ids", "31,32"),
                (
                    "sonarr_episodefile_relativepaths",
                    "Season 1/Firefly - S01E01-E02.mkv|Season 1/b2.mkv",
                ),
                (
                    "sonarr_episodefile_paths",
                    "/data/tv/Firefly/Season 1/Firefly - S01E01-E02.mkv|/data/tv/Firefly/Season 1/b2.mkv",
                ),
                (
                    "sonarr_episodefile_previousrelativepaths",
                    "Season 1/a.mkv|Season 1/b.mkv",
                ),
                (
                    "sonarr_episodefile_previouspaths",
                    "/data/tv/Firefly/Season 1/a.mkv|/data/tv/Firefly/Season 1/b.mkv",
                ),
            ],
        ],
    );
}

#[test]
fn episode_file_delete_gives_the_originals_variables() {
    let message = DeleteMessage {
        series: &series(),
        episodes: &episodes(),
        file: &file(None),
        reason: DeleteReason::MissingFromDisk,
    };
    assert_variables(
        with_context(|c| custom_script::episode_file_delete(&message, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            FILE,
            &[
                ("sonarr_eventtype", "EpisodeFileDelete"),
                ("sonarr_episodefile_deletereason", "MissingFromDisk"),
            ],
        ],
    );
}

#[test]
fn series_events_give_the_originals_variables() {
    let mut series = series();
    assert_variables(
        with_context(|c| custom_script::series_add(&series, c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            &[("sonarr_eventtype", "SeriesAdd")],
        ],
    );
    for (deleted, text) in [(true, "True"), (false, "False")] {
        assert_variables(
            with_context(|c| custom_script::series_delete(&series, deleted, c)),
            &[
                INSTANCE,
                SERIES,
                SERIES_PATH,
                &[
                    ("sonarr_eventtype", "SeriesDelete"),
                    ("sonarr_series_deletedfiles", text),
                ],
            ],
        );
    }
    // What a series can lack is there and empty.
    series.imdb_id = None;
    series.genres.clear();
    series.tags.clear();
    let bare = with_context(|c| custom_script::series_add(&series, c)).unwrap();
    for name in [
        "sonarr_series_imdbid",
        "sonarr_series_genres",
        "sonarr_series_tags",
    ] {
        assert_eq!(bare.iter().find(|(n, _)| *n == name), Some((name, "")));
    }
    // `IsoLanguages.Get(Unknown)` is null, and the original reads its code.
    series.original_language_id = 0;
    assert_eq!(
        with_context(|c| custom_script::series_add(&series, c)),
        Err("Object reference not set to an instance of an object.".into())
    );
}

#[test]
fn health_gives_the_originals_variables() {
    let check = HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing root folder: /data/tv".into(),
        wiki_url: "https://wiki.servarr.com/sonarr/system#missing-root-folder".into(),
    };
    for (restored, event, prefix) in [
        (false, "HealthIssue", "issue"),
        (true, "HealthRestored", "restored"),
    ] {
        let names = ["level", "message", "type", "wiki"].map(|n| format!("sonarr_health_{prefix}_{n}"));
        assert_variables(
            Ok(with_context(|c| custom_script::health(&check, restored, c))),
            &[
                INSTANCE,
                &[
                    ("sonarr_eventtype", event),
                    (&names[0], "Error"),
                    (&names[1], "Missing root folder: /data/tv"),
                    (&names[2], "RootFolderCheck"),
                    (
                        &names[3],
                        "https://wiki.servarr.com/sonarr/system#missing-root-folder",
                    ),
                ],
            ],
        );
    }
}

#[test]
fn application_update_gives_the_originals_variables() {
    let update = ApplicationUpdateMessage::new("Sonarr", "0.1.0", "0.2.0");
    assert_variables(
        Ok(with_context(|c| custom_script::application_update(&update, c))),
        &[
            INSTANCE,
            &[
                ("sonarr_eventtype", "ApplicationUpdate"),
                ("sonarr_update_message", "Sonarr updated from 0.1.0 to 0.2.0"),
                ("sonarr_update_newversion", "0.2.0"),
                ("sonarr_update_previousversion", "0.1.0"),
            ],
        ],
    );
}

pub(crate) fn tracked() -> TrackedDownload {
    let mut item = DownloadClientItem::new(client(), "SABnzbd_nzo_1", "Firefly.S01.1080p.WEB-DL-GROUP");
    item.total_size = 4_294_967_296;
    TrackedDownload {
        download_client: 1,
        item,
        import_item: None,
        state: TrackedDownloadState::ImportBlocked,
        status: TrackedDownloadStatus::Warning,
        remote: None,
        status_messages: Vec::new(),
        protocol: Protocol::Usenet,
        indexer: None,
        added: None,
        is_trackable: true,
        has_notified_manual_interaction_required: true,
    }
}

#[test]
fn manual_interaction_gives_the_originals_variables() {
    let (series, tracked) = (series(), tracked());
    let message = |series| ManualInteractionMessage {
        series,
        episodes: &[],
        remote: None,
        quality: None,
        tracked: &tracked,
        release: None,
    };
    assert_variables(
        with_context(|c| custom_script::manual_interaction_required(&message(Some(&series)), c)),
        &[
            INSTANCE,
            SERIES,
            SERIES_PATH,
            CLIENT,
            &[
                ("sonarr_eventtype", "ManualInteractionRequired"),
                ("sonarr_download_size", "4294967296"),
                ("sonarr_download_title", "Firefly.S01.1080p.WEB-DL-GROUP"),
            ],
        ],
    );
    // `string.Join("|", GetTagLabels(null))` throws.
    assert_eq!(
        with_context(|c| custom_script::manual_interaction_required(&message(None), c)),
        Err("Value cannot be null. (Parameter 'values')".into())
    );
}

#[test]
fn the_settings_are_refused_in_the_originals_words() {
    let failures = |path: &str, arguments: &str| {
        custom_script::Settings::from_value(&json!({"path": path, "arguments": arguments}))
            .validate(crate::Personality::Sonarr)
            .into_iter()
            .map(|f| (f.property_name, f.error_message))
            .collect::<Vec<_>>()
    };
    let one = |name: &str, message: &str| vec![(name.to_string(), message.to_string())];
    assert_eq!(failures("/config/scripts/on import.sh", ""), []);
    assert_eq!(failures("", ""), one("Path", "Invalid Path: ''"));
    assert_eq!(
        failures("script.sh", ""),
        one("Path", "Invalid Path: 'script.sh'")
    );
    assert_eq!(
        failures("/usr/bin/env", ""),
        one("Path", "Must not be a descendant of '/usr/bin'")
    );
    assert_eq!(
        failures("/bin", ""),
        one("Path", "Must not be a descendant of '/bin'")
    );
    assert_eq!(
        failures("/config/a.sh", "--quiet"),
        one(
            "Arguments",
            "Arguments are no longer supported for custom scripts"
        )
    );
    // No settings at all.
    assert_eq!(
        custom_script::Settings::from_value(&Value::Null)
            .validate(crate::Personality::Sonarr)
            .len(),
        1
    );
}

// How an event reaches the script.

/// A folder of the test's own, removed with it.
pub(crate) struct Folder(std::path::PathBuf);

impl Folder {
    pub(crate) fn new(test: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("unarr-custom-script-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    pub(crate) fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_string()
    }

    /// An executable shell script, written by another process: were it
    /// open for writing here, a script started by a test beside could hold
    /// it for an instant, and it would be "Text file busy".
    pub(crate) fn script(&self, name: &str, body: &str) -> String {
        let (from, to) = (self.path(&format!("{name}.text")), self.path(name));
        std::fs::write(&from, format!("#!/bin/sh\n{body}\n")).unwrap();
        let copied = std::process::Command::new("cp")
            .args([&from, &to])
            .status()
            .unwrap();
        assert!(copied.success());
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).unwrap();
        to
    }

    pub(crate) fn lines(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.path(name))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    async fn wait_for(&self, name: &str, lines: &[&str]) {
        for _ in 0..1000 {
            if self.lines(name) == lines {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{:?} is not {lines:?}", self.lines(name));
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn connection(id: i64, path: &str, tags: Vec<i64>) -> Provider {
    Provider {
        kind: ProviderKind::Notification,
        id,
        name: format!("Script {id}"),
        implementation: "CustomScript".into(),
        config_contract: "CustomScriptSettings".into(),
        settings: json!({"path": path, "arguments": ""}),
        tags,
        attributes: json!({"onSeriesAdd": true, "onHealthIssue": true, "includeHealthWarnings": true}),
    }
}

fn notifier(app: &str, connections: Vec<Provider>) -> Notifier {
    let personality = match app {
        "Radarr" => crate::Personality::Radarr,
        "Lidarr" => crate::Personality::Lidarr,
        "Prowlarr" => crate::Personality::Prowlarr,
        _ => crate::Personality::Sonarr,
    };
    let db = Db::open_in_memory_for(personality).unwrap();
    db.call_blocking(move |conn| {
        for id in 1..=3 {
            let label = format!("tag{id}");
            crate::store::catalog::insert_tag(conn, &Tag { id, label })?;
        }
        for c in &connections {
            crate::store::providers::insert_provider(conn, c)?;
        }
        Ok(())
    })
    .unwrap();
    let identity = Identity {
        app_name: app.into(),
        ..identity()
    };
    Notifier::new(db, identity, now() - chrono::Duration::days(1))
}

async fn escalation(notifier: &Notifier, id: i64) -> i64 {
    notifier
        .statuses
        .db
        .call(move |conn| store::provider_status::provider_status(conn, KIND, id))
        .await
        .unwrap()
        .escalation_level
}

/// `ProviderFactory.Active()`: a stored connection whose settings break
/// their own rules is not used, and counts no failure.
#[tokio::test]
async fn a_connection_with_invalid_settings_is_not_used() {
    for app in ["Sonarr", "Prowlarr", "Lidarr"] {
        let folder = Folder::new(&format!("invalid-{app}"));
        let script = |name: &str| folder.script(name, &format!("echo {name} >> '{}'", folder.path("out")));
        let mut arguments = connection(1, &script("arguments"), vec![]);
        arguments.settings["arguments"] = json!("-v");
        let system = connection(2, "/bin/unarr-not-there", vec![]);
        let mut url = connection(3, "", vec![]);
        url.implementation = "Webhook".into();
        url.settings = json!({"url": "http://127.0.0.1:1/a b"});
        let valid = connection(4, &script("valid"), vec![]);
        let notifier = notifier(app, vec![arguments, system, url, valid]);
        let check = HealthCheck {
            source: "IndexerStatusCheck",
            kind: crate::health::HealthType::Error,
            message: "down".into(),
            wiki_url: String::new(),
        };
        notifier.on_health_issue(&check, now()).await;
        assert_eq!(folder.lines("out"), ["valid"], "{app}");
        for id in 1..=4 {
            assert_eq!(escalation(&notifier, id).await, 0, "{app} {id}");
        }
        // They are stored as they were.
        assert_eq!(notifier.definitions().await.unwrap().len(), 4);
    }
}

/// The connections whose tags the series has, each waited for; an exit
/// code is no failure, a script that is not there is one, and backs off.
#[tokio::test]
async fn an_event_runs_the_scripts_of_its_connections() {
    let folder = Folder::new("event");
    let write = |name: &str, code: i32| {
        folder.script(
            name,
            &format!(
                "echo \"{name} $sonarr_eventtype $sonarr_series_title\" >> '{}'\nexit {code}",
                folder.path("out")
            ),
        )
    };
    let notifier = notifier(
        "Sonarr",
        vec![
            connection(1, &write("untagged", 0), vec![]),
            connection(2, &write("tagged", 7), vec![2]),
            connection(3, &write("other", 0), vec![3]),
            connection(4, &folder.path("absent"), vec![]),
        ],
    );
    let mut series = series();
    series.title = "Cut\0here; exit".into();
    notifier.on_series_add(&series, now()).await;
    // Both ended before the event went on.
    assert_eq!(
        folder.lines("out"),
        ["untagged SeriesAdd Cut", "tagged SeriesAdd Cut"]
    );
    for (id, level) in [(1, 0), (2, 0), (3, 0)] {
        assert_eq!(escalation(&notifier, id).await, level, "connection {id}");
    }
    assert!(escalation(&notifier, 4).await > 0);
}

/// A script that takes longer than an event waits: the event goes on, the
/// next ones do not wait, and they all run, one at a time and in order.
#[tokio::test]
async fn a_slow_script_does_not_hold_what_follows() {
    let folder = Folder::new("slow");
    let (out, go) = (folder.path("out"), folder.path("go"));
    let slow = folder.script(
        "slow",
        &format!(
            "echo \"start $sonarr_series_title\" >> '{out}'\nwhile [ ! -e '{go}' ]; do sleep 0.05; done\n\
             echo \"end $sonarr_series_title\" >> '{out}'"
        ),
    );
    let quick = folder.script("quick", &format!("echo x >> '{}'", folder.path("quick.out")));
    let mut notifier = notifier(
        "Sonarr",
        vec![connection(1, &slow, vec![]), connection(2, &quick, vec![])],
    );
    notifier.scripts.wait = Duration::from_millis(300);
    let mut series = series();
    for title in ["one", "two", "three"] {
        series.title = title.into();
        notifier.on_series_add(&series, now()).await;
    }
    // The other connection's ran for every event meanwhile.
    folder.wait_for("quick.out", &["x", "x", "x"]).await;
    assert_eq!(folder.lines("out"), ["start one"]);
    std::fs::write(&go, "").unwrap();
    folder
        .wait_for(
            "out",
            &[
                "start one",
                "end one",
                "start two",
                "end two",
                "start three",
                "end three",
            ],
        )
        .await;
}

/// Past the limit it is stopped, and that is a failure of the connection.
#[tokio::test]
async fn a_script_without_end_is_a_failure() {
    let folder = Folder::new("endless");
    let path = folder.script("endless", "sleep 600");
    let mut notifier = notifier("Sonarr", vec![connection(1, &path, vec![])]);
    notifier.scripts.limit = Duration::from_millis(300);
    notifier.on_series_add(&series(), now()).await;
    assert!(escalation(&notifier, 1).await > 0);
}

/// The applications whose health events come through this notifier.
#[tokio::test]
async fn sonarr_and_prowlarr_run_the_scripts_of_a_health_issue() {
    let folder = Folder::new("health");
    let path = folder.script(
        "script",
        &format!(
            "echo \"$sonarr_eventtype,$prowlarr_eventtype\" >> '{}'",
            folder.path("out")
        ),
    );
    let check = HealthCheck {
        source: "RootFolderCheck",
        kind: HealthType::Error,
        message: "Missing".into(),
        wiki_url: String::new(),
    };
    for app in ["Sonarr", "Prowlarr"] {
        let notifier = notifier(app, vec![connection(1, &path, vec![])]);
        notifier.on_health_issue(&check, now()).await;
    }
    assert_eq!(folder.lines("out"), ["HealthIssue,", ",HealthIssue"]);
}

#[tokio::test]
async fn the_test_runs_the_script_and_reads_its_exit_code() {
    let folder = Folder::new("test");
    let good = folder.script("good", "[ \"$sonarr_eventtype\" = Test ]");
    let bad = folder.script("bad", "exit 3");
    let notifier = notifier("Sonarr", vec![]);
    let mut results = Vec::new();
    for path in [&good, &bad, &folder.path("absent"), &folder.path("")] {
        let def = NotificationDefinition::from_provider(&connection(0, path, vec![]));
        let TestOutcome::Failures(failures) = notifier.test(&def, now()).await else {
            panic!("a script's test ends in failures");
        };
        results.push(
            failures
                .into_iter()
                .map(|f| (f.property_name, f.error_message))
                .collect::<Vec<_>>(),
        );
    }
    let absent = vec![("Path".to_string(), "File does not exist".to_string())];
    assert_eq!(
        results,
        [
            vec![],
            vec![(String::new(), "Script exited with code: 3".to_string())],
            absent.clone(),
            // A folder is no file.
            absent,
        ]
    );
}

// Prowlarr's: the same class with its own name, and a grab of its own.

const PROWLARR: &[(&str, &str)] = &[
    ("prowlarr_instancename", "Prowlarr (4K)"),
    ("prowlarr_applicationurl", "https://prowlarr.test"),
];

fn with_prowlarr<T>(build: impl FnOnce(&Context<'_>) -> T) -> T {
    build(&Context {
        identity: &Identity {
            instance_name: "Prowlarr (4K)".into(),
            app_name: "Prowlarr".into(),
            ..Identity::default()
        },
        application_url: "https://prowlarr.test",
        tags: &[],
        now: now(),
    })
}

/// A release of a search, sent to a client.
fn prowlarr_grab() -> GrabEvent {
    GrabEvent {
        indexer_id: 1,
        indexer_tags: vec![1],
        successful: true,
        source: "Prowlarr".into(),
        host: "192.0.2.7".into(),
        redirect: true,
        trigger: GrabTrigger::Manual,
        download_client: Some("My SAB".into()),
        download_client_type: Some("SABnzbd".into()),
        download_id: Some("SABnzbd_nzo_1".into()),
        title: "Firefly.S01.1080p.WEB-DL-GROUP".into(),
        indexer: "Some Tracker".into(),
        size: Some(4_294_967_296),
        // The second is the indexer's own, which has no name.
        categories: vec![Some("TV/HD".into()), None],
        genres: vec!["Drama".into(), "Science Fiction".into()],
        flags: vec!["freeleech".into(), "internal".into()],
        publish_date: Some("2026-12-20T03:04:05.678Z".parse().unwrap()),
    }
}

/// An application's download: a title and an indexer.
fn prowlarr_download() -> GrabEvent {
    GrabEvent {
        source: "Sonarr".into(),
        redirect: false,
        trigger: GrabTrigger::Api,
        download_client: None,
        download_client_type: None,
        download_id: None,
        size: None,
        categories: Vec::new(),
        genres: Vec::new(),
        flags: Vec::new(),
        publish_date: None,
        ..prowlarr_grab()
    }
}

#[test]
fn prowlarrs_grab_gives_the_originals_variables() {
    let common: &[(&str, &str)] = &[
        ("prowlarr_eventtype", "Grab"),
        ("prowlarr_release_title", "Firefly.S01.1080p.WEB-DL-GROUP"),
        ("prowlarr_release_indexer", "Some Tracker"),
        ("prowlarr_host", "192.0.2.7"),
    ];
    assert_variables(
        Ok(with_prowlarr(|c| script_variables(&prowlarr_grab(), c))),
        &[
            PROWLARR,
            common,
            &[
                ("prowlarr_release_size", "4294967296"),
                ("prowlarr_release_genres", "Drama|Science Fiction"),
                ("prowlarr_release_categories", "TV/HD|"),
                ("prowlarr_release_indexerflags", "freeleech|internal"),
                ("prowlarr_release_publishdate", "2026-12-20T03:04:05Z"),
                ("prowlarr_download_client", "My SAB"),
                ("prowlarr_download_client_type", "SABnzbd"),
                ("prowlarr_download_id", "SABnzbd_nzo_1"),
                ("prowlarr_source", "Prowlarr"),
                ("prowlarr_redirect", "True"),
            ],
        ],
    );
    assert_variables(
        Ok(with_prowlarr(|c| script_variables(&prowlarr_download(), c))),
        &[
            PROWLARR,
            common,
            &[
                ("prowlarr_release_size", ""),
                ("prowlarr_release_genres", ""),
                ("prowlarr_release_categories", ""),
                ("prowlarr_release_indexerflags", ""),
                ("prowlarr_release_publishdate", "0001-01-01T00:00:00Z"),
                ("prowlarr_download_client", ""),
                ("prowlarr_download_client_type", ""),
                ("prowlarr_download_id", ""),
                ("prowlarr_source", "Sonarr"),
                ("prowlarr_redirect", "False"),
            ],
        ],
    );
}

#[test]
fn prowlarrs_health_gives_the_originals_variables() {
    let wiki = "https://wiki.servarr.com/prowlarr/system#indexers-are-unavailable-due-to-failures";
    let check = HealthCheck {
        source: "IndexerStatusCheck",
        kind: HealthType::Warning,
        message: "Indexers unavailable due to failures: Some Tracker".into(),
        wiki_url: wiki.into(),
    };
    for (restored, event, prefix) in [
        (false, "HealthIssue", "issue"),
        (true, "HealthRestored", "restored"),
    ] {
        let names = ["level", "message", "type", "wiki"].map(|n| format!("prowlarr_health_{prefix}_{n}"));
        assert_variables(
            Ok(with_prowlarr(|c| custom_script::health(&check, restored, c))),
            &[
                PROWLARR,
                &[
                    ("prowlarr_eventtype", event),
                    (&names[0], "Warning"),
                    (&names[1], "Indexers unavailable due to failures: Some Tracker"),
                    (&names[2], "IndexerStatusCheck"),
                    (&names[3], wiki),
                ],
            ],
        );
    }
}

#[test]
fn prowlarrs_application_update_gives_the_originals_variables() {
    let update = ApplicationUpdateMessage::new("Prowlarr", "0.1.0", "0.2.0");
    assert_variables(
        Ok(with_prowlarr(|c| custom_script::application_update(&update, c))),
        &[
            PROWLARR,
            &[
                ("prowlarr_eventtype", "ApplicationUpdate"),
                ("prowlarr_update_message", "Prowlarr updated from 0.1.0 to 0.2.0"),
                ("prowlarr_update_newversion", "0.2.0"),
                ("prowlarr_update_previousversion", "0.1.0"),
            ],
        ],
    );
}

#[test]
fn prowlarr_refuses_the_settings_in_the_originals_words() {
    let failures = crate::prowlarr::notifications::validate(&connection(0, "script.sh", vec![]));
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].error_message, "Invalid Path: 'script.sh'");
}

fn grab_connection(id: i64, path: &str, tags: Vec<i64>, manual: bool) -> Provider {
    Provider {
        attributes: json!({"onGrab": true, "includeManualGrabs": manual}),
        ..connection(id, path, tags)
    }
}

/// End to end: the connections with a tag of the indexer, a manual grab
/// only where it is asked for, each waited for; *Test* runs it too.
#[tokio::test]
async fn a_grab_in_prowlarr_runs_the_scripts_of_its_connections() {
    let folder = Folder::new("prowlarr-grab");
    let write = |name: &str| {
        folder.script(
            name,
            &format!(
                "echo \"{name} $prowlarr_eventtype $prowlarr_source\" >> '{}'\nexit 7",
                folder.path("out")
            ),
        )
    };
    let notifier = notifier(
        "Prowlarr",
        vec![
            grab_connection(1, &write("tagged"), vec![1], true),
            grab_connection(2, &write("other"), vec![3], true),
            grab_connection(3, &write("api"), vec![], false),
            grab_connection(4, &folder.path("absent"), vec![], true),
        ],
    );
    notifier.on_prowlarr_grab(&prowlarr_download(), now()).await;
    assert_eq!(folder.lines("out"), ["tagged Grab Sonarr", "api Grab Sonarr"]);
    assert_eq!(escalation(&notifier, 1).await, 0);
    assert!(escalation(&notifier, 4).await > 0);
    notifier.on_prowlarr_grab(&prowlarr_grab(), now()).await;
    assert_eq!(folder.lines("out")[2..], ["tagged Grab Prowlarr"]);

    let good = folder.script("good", "[ \"$prowlarr_eventtype\" = Test ]");
    let def = NotificationDefinition::from_provider(&connection(0, &good, vec![]));
    let TestOutcome::Failures(failures) = notifier.test(&def, now()).await else {
        panic!("a script's test ends in failures");
    };
    assert!(failures.is_empty());
}

/// Two grabs at once: the second request does not wait for the first
/// one's script, as in the original, and its own runs after it.
#[tokio::test]
async fn a_grab_does_not_wait_for_the_script_of_another() {
    let folder = Folder::new("prowlarr-two");
    let (out, go) = (folder.path("out"), folder.path("go"));
    let slow = folder.script(
        "slow",
        &format!(
            "echo \"start $prowlarr_source\" >> '{out}'\nwhile [ ! -e '{go}' ]; do sleep 0.05; done\n\
             echo \"end $prowlarr_source\" >> '{out}'"
        ),
    );
    let notifier = notifier("Prowlarr", vec![grab_connection(1, &slow, vec![], true)]);
    let (one, two) = (prowlarr_download(), prowlarr_grab());
    let first = notifier.on_prowlarr_grab(&one, now());
    let second = async {
        folder.wait_for("out", &["start Sonarr"]).await;
        notifier.on_prowlarr_grab(&two, now()).await;
        // Answered with the first still running.
        assert_eq!(folder.lines("out"), ["start Sonarr"]);
        std::fs::write(&go, "").unwrap();
    };
    tokio::join!(first, second);
    folder
        .wait_for(
            "out",
            &["start Sonarr", "end Sonarr", "start Prowlarr", "end Prowlarr"],
        )
        .await;
}
