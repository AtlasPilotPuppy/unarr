use super::*;

#[test]
fn timespans_format_as_dotnet() {
    assert_eq!(format_ticks(0), "00:00:00");
    assert_eq!(format_ticks(ticks_from_seconds(1.5)), "00:00:01.5000000");
    assert_eq!(format_ticks(ticks_from_seconds(3725.0)), "01:02:05");
    assert_eq!(format_ticks(ticks_from_seconds(90000.0)), "1.01:00:00");
}

#[test]
fn dates_parse_as_dotnet() {
    assert_eq!(try_parse_date("2020"), None);
    assert_eq!(try_parse_date("2020-05-17"), NaiveDate::from_ymd_opt(2020, 5, 17));
    assert_eq!(try_parse_date("2020-05"), NaiveDate::from_ymd_opt(2020, 5, 1));
    assert_eq!(
        try_parse_date("2020-05-17T10:00:00"),
        NaiveDate::from_ymd_opt(2020, 5, 17)
    );
}

#[test]
fn an_unreadable_file_gives_the_quality_of_its_name() {
    let tag = read(Path::new("/nonexistent/Artist - Album - 01 - Title.flac"));
    assert!(!tag.is_valid);
    assert_eq!(
        tag.quality.quality.quality_id,
        crate::music::parser::quality::FLAC
    );
    let p = ParsedTrackInfo::from(&tag);
    let v = parsed_track_info_resource(&p);
    assert_eq!(v["duration"], "00:00:00");
    assert_eq!(v["trackNumbers"], serde_json::json!([]));
}

#[test]
#[ignore = "prints what the readers make of the clips"]
fn dump_clips() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/music");
    let mut files: Vec<_> = ["tagged", "untagged", "formats"]
        .iter()
        .flat_map(|d| {
            std::fs::read_dir(root.join(d))
                .unwrap()
                .map(|e| e.unwrap().path())
        })
        .collect();
    files.sort();
    for f in files {
        let t = read(&f);
        println!("{} {:?}", f.display(), t.media_info);
        println!("  {}", parsed_track_info_resource(&ParsedTrackInfo::from(&t)));
        println!(
            "  extras: media={:?} date={:?} odate={:?} label={:?} rtid={:?}",
            t.media, t.date, t.original_release_date, t.publisher, t.mb_release_track_id
        );
    }
}

/// The original's reading of the clips (`manualimport` on each folder of
/// tests/fixtures/music, recorded from Lidarr 3.1.6): every `audioTags`
/// field equals Unarr's.
#[test]
fn clips_read_as_the_original_reads_them() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut compared = 0;
    for folder in ["formats", "tagged", "untagged"] {
        let golden: serde_json::Value = serde_json::from_slice(
            &std::fs::read(repo.join(format!("tests/fixtures/lidarr/tags/{folder}.json"))).unwrap(),
        )
        .unwrap();
        for item in golden["body"].as_array().unwrap() {
            let rel = item["path"]
                .as_str()
                .unwrap()
                .replace("{MUSIC}", "tests/fixtures/music");
            let ours = parsed_track_info_resource(&read_tags(&repo.join(&rel)));
            let mut theirs = item["audioTags"].clone();
            // `manualimport` answers after the aggregation, whose file name
            // step gives an untagged file the title of its name.
            if folder == "untagged" {
                assert_eq!(theirs["title"], item["name"], "{rel}");
                theirs.as_object_mut().unwrap().remove("title");
            }
            assert_eq!(ours, theirs, "{rel}");
            compared += 1;
        }
    }
    assert_eq!(compared, 15);
}

/// A reader run on its own thread: it must answer, Ok or Err, within a
/// few seconds and without a panic.
fn answers(extension: &'static str, data: Vec<u8>) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ok = std::panic::catch_unwind(|| read_bytes(extension, data).is_ok()).is_ok();
        let _ = tx.send(ok);
    });
    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(true) => {}
        Ok(false) => panic!("the {extension} reader panicked"),
        Err(_) => panic!("the {extension} reader did not answer"),
    }
}

#[test]
fn crafted_files_are_refused_without_hanging_or_panicking() {
    // An APE tag of size 0 after a 32-byte ID3v2 tag.
    let mut ape = b"ID3\x04\x00\x00\x00\x00\x00\x16".to_vec();
    ape.extend([0u8; 22]);
    ape.extend(b"APETAGEX");
    ape.extend([0u8; 24]);
    ape.extend([0u8; 64]);
    answers("mp3", ape);
    // An MP4 box whose 64-bit size wraps.
    let mut mp4 = 1u32.to_be_bytes().to_vec();
    mp4.extend(b"moov");
    mp4.extend(u64::MAX.to_be_bytes());
    mp4.extend([0u8; 32]);
    answers("m4a", mp4);
    // An ASF header with four billion children, the first of a size that
    // wraps.
    let mut asf = vec![
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
    ];
    asf.extend(200u64.to_le_bytes());
    asf.extend(u32::MAX.to_le_bytes());
    asf.extend([0u8; 2]);
    asf.extend([0x11u8; 16]);
    asf.extend(u64::MAX.to_le_bytes());
    asf.extend([0u8; 150]);
    answers("wma", asf);
    // ID3v2 versions 2.0 and 2.1, which do not exist.
    for major in [0u8, 1] {
        let mut id3 = vec![b'I', b'D', b'3', major, 0, 0, 0, 0, 0, 0x20];
        id3.extend(b"TIT2");
        id3.extend([0u8; 60]);
        answers("mp3", id3);
    }
    // A Vorbis comment of 200,000 keys.
    let mut flac = b"fLaC".to_vec();
    flac.push(0);
    flac.extend([0, 0, 34]);
    flac.extend([0u8; 10]);
    flac.extend([0x0a, 0xc4, 0x40, 0xf0]);
    flac.extend([0u8; 20]);
    let mut comment = 0u32.to_le_bytes().to_vec();
    let n = 200_000u32;
    comment.extend(n.to_le_bytes());
    for i in 0..n {
        let entry = format!("K{i}=v");
        comment.extend((entry.len() as u32).to_le_bytes());
        comment.extend(entry.as_bytes());
    }
    flac.push(0x84);
    flac.extend(&(comment.len() as u32).to_be_bytes()[1..]);
    flac.extend(comment);
    flac.extend([0u8; 64]);
    answers("flac", flac);
}

#[test]
fn every_clip_cut_short_is_read_or_refused() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/music/formats");
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let ext: &'static str = match path.extension().and_then(|e| e.to_str()) {
            Some("mp3") => "mp3",
            Some("flac") => "flac",
            Some("wma") => "wma",
            Some("wv") => "wv",
            Some("m4a") => "m4a",
            _ => continue,
        };
        let data = std::fs::read(&path).unwrap();
        for cut in (0..data.len()).step_by(97) {
            let piece = data[..cut].to_vec();
            assert!(
                std::panic::catch_unwind(|| read_bytes(ext, piece).is_ok()).is_ok(),
                "{} cut at {cut}",
                path.display()
            );
        }
    }
}

/// Files past 4 GiB, sparse, with their tags beyond it: an MP3 with an
/// ID3v1 tag at its end, an M4A whose `moov` follows a 64-bit `mdat`. A
/// reader that kept offsets in a `usize` reads nothing on 32-bit (armv7).
#[test]
fn tags_past_4_gib_are_read() {
    use std::io::{Seek, SeekFrom, Write};
    const BIG: u64 = (5 << 30) + 7;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/music");
    let dir = std::env::temp_dir().join(format!("unarr-tags-4gib-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mp3 = dir.join("big.mp3");
    let mut f = std::fs::File::create(&mp3).unwrap();
    f.write_all(&std::fs::read(fixtures.join("untagged/track01.mp3")).unwrap())
        .unwrap();
    let mut id3v1 = [0u8; 128];
    id3v1[..3].copy_from_slice(b"TAG");
    id3v1[3..12].copy_from_slice(b"Past4GiB!");
    f.seek(SeekFrom::Start(BIG - 128)).unwrap();
    f.write_all(&id3v1).unwrap();
    drop(f);

    // ftyp and free, then the mdat with a 64-bit size, then the moov.
    let m4a = std::fs::read(fixtures.join("formats/01.m4a")).unwrap();
    let (head, mdat, moov) = (&m4a[..36], &m4a[44..98942], &m4a[98942..]);
    let big = dir.join("big.m4a");
    let mut f = std::fs::File::create(&big).unwrap();
    f.write_all(head).unwrap();
    f.write_all(&[0, 0, 0, 1]).unwrap();
    f.write_all(b"mdat").unwrap();
    f.write_all(&(BIG - 36).to_be_bytes()).unwrap();
    f.write_all(mdat).unwrap();
    f.seek(SeekFrom::Start(BIG)).unwrap();
    f.write_all(moov).unwrap();
    drop(f);

    let title = |p: &Path| read(p).title;
    let (mp3_title, m4a_title) = (title(&mp3), title(&big));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(mp3_title.as_deref(), Some("Past4GiB!"));
    assert_eq!(m4a_title, title(&fixtures.join("formats/01.m4a")));
    assert!(m4a_title.is_some());
}
