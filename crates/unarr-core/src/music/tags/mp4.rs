//! TagLib's `Mpeg4.File` and `AppleTag`: M4A. The movie header gives the
//! duration, the first sound track's sample entry (`mp4a`, `alac`) the
//! codec, with the bit rate from its `esds`; the tags are the `ilst` items
//! under `moov/udta/meta`.

use super::genres;
use super::{
    corrupt, ticks_from_seconds, try_parse_date, Codec, Extras, ReadFile, TagFields, TagResult, TagTypes,
};

#[derive(Debug, Clone, Copy)]
struct BoxRef<'a> {
    kind: [u8; 4],
    /// The box's content, after its header.
    body: &'a [u8],
}

/// The boxes of `data`, one after the other.
fn boxes(data: &[u8]) -> Vec<BoxRef<'_>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize;
        let kind = [data[p + 4], data[p + 5], data[p + 6], data[p + 7]];
        let (header, size) = match size32 {
            0 => (8, data.len() - p),
            1 => {
                let Some(b) = data.get(p + 8..p + 16) else { break };
                (16, u64::from_be_bytes(b.try_into().unwrap_or([0; 8])) as usize)
            }
            n => (8, n),
        };
        if size < header || size > data.len() - p {
            break;
        }
        out.push(BoxRef {
            kind,
            body: &data[p + header..p + size],
        });
        p += size;
    }
    out
}

fn child<'a>(parent: &'a [u8], kind: &[u8; 4]) -> Option<BoxRef<'a>> {
    boxes(parent).into_iter().find(|b| &b.kind == kind)
}

/// An `ilst` data box: its type flags and its payload.
#[derive(Debug, Clone)]
struct DataBox {
    flags: u32,
    data: Vec<u8>,
}

impl DataBox {
    /// `AppleDataBox.Text`: UTF-8 when the flags say text.
    fn text(&self) -> Option<String> {
        (self.flags == 1).then(|| String::from_utf8_lossy(&self.data).into_owned())
    }
}

#[derive(Debug, Clone)]
struct Item {
    kind: [u8; 4],
    mean: Option<String>,
    name: Option<String>,
    data: Vec<DataBox>,
}

/// `AppleTag`.
#[derive(Debug, Clone, Default)]
pub struct AppleTag {
    items: Vec<Item>,
}

fn full_box_text(body: &[u8]) -> String {
    String::from_utf8_lossy(body.get(4..).unwrap_or_default()).into_owned()
}

impl AppleTag {
    fn parse(ilst: &[u8]) -> AppleTag {
        let mut tag = AppleTag::default();
        for b in boxes(ilst) {
            let mut item = Item {
                kind: b.kind,
                mean: None,
                name: None,
                data: Vec::new(),
            };
            for c in boxes(b.body) {
                match &c.kind {
                    b"data" if c.body.len() >= 8 => item.data.push(DataBox {
                        flags: u32::from_be_bytes([0, c.body[1], c.body[2], c.body[3]]),
                        data: c.body[8..].to_vec(),
                    }),
                    b"mean" => item.mean = Some(full_box_text(c.body)),
                    b"name" => item.name = Some(full_box_text(c.body)),
                    _ => {}
                }
            }
            tag.items.push(item);
        }
        tag
    }

    fn data_boxes<'a>(&'a self, kind: &'a [u8; 4]) -> impl Iterator<Item = &'a DataBox> + 'a {
        self.items
            .iter()
            .filter(move |i| &i.kind == kind)
            .flat_map(|i| i.data.iter())
    }

    /// `GetText`: the text values split on `;`, trimmed.
    fn text(&self, kind: &[u8; 4]) -> Vec<String> {
        self.data_boxes(kind)
            .filter_map(DataBox::text)
            .flat_map(|t| t.split(';').map(|s| s.trim().to_string()).collect::<Vec<_>>())
            .collect()
    }

    fn dash_boxes(&self, mean: &str, name: &str) -> Option<Vec<&DataBox>> {
        let item = self.items.iter().find(|i| {
            &i.kind == b"----" && i.mean.as_deref() == Some(mean) && i.name.as_deref() == Some(name)
        })?;
        if item.data.is_empty() {
            return None;
        }
        Some(item.data.iter().collect())
    }

    /// `GetDashBox`.
    pub fn dash(&self, mean: &str, name: &str) -> Option<String> {
        self.dash_boxes(mean, name)?.first().and_then(|d| d.text())
    }

    fn dash_joined(&self, name: &str) -> Option<String> {
        let boxes = self.dash_boxes("com.apple.iTunes", name)?;
        Some(
            boxes
                .iter()
                .map(|d| d.text().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("/"),
        )
    }

    fn pair(&self, kind: &[u8; 4], offset: usize) -> u32 {
        self.data_boxes(kind)
            .find(|b| b.flags == 0 && b.data.len() >= offset + 2)
            .map(|b| u16::from_be_bytes([b.data[offset], b.data[offset + 1]]) as u32)
            .unwrap_or(0)
    }

    pub fn fields(&self) -> TagFields {
        let first = |k: &[u8; 4]| self.text(k).into_iter().next();
        let mut genre_list = self.text(b"\xa9gen");
        if genre_list.is_empty() {
            for b in self
                .data_boxes(b"gnre")
                .filter(|b| b.flags == 0 && b.data.len() >= 2)
            {
                let index = u16::from_be_bytes([b.data[0], b.data[1]]);
                if index == 0 {
                    continue;
                }
                if let Some(g) = genres::index_to_audio((index - 1) as u8) {
                    genre_list.push(g.to_string());
                }
            }
        }
        let it = "com.apple.iTunes";
        TagFields {
            title: first(b"\xa9nam"),
            performers: self.text(b"\xa9ART"),
            album_artists: self.text(b"aART"),
            album: first(b"\xa9alb"),
            track: self.pair(b"trkn", 2),
            track_count: self
                .data_boxes(b"trkn")
                .find(|b| b.flags == 0 && b.data.len() >= 6)
                .map(|b| u16::from_be_bytes([b.data[4], b.data[5]]) as u32)
                .unwrap_or(0),
            disc: self.pair(b"disk", 2),
            disc_count: self
                .data_boxes(b"disk")
                .find(|b| b.flags == 0 && b.data.len() >= 6)
                .map(|b| u16::from_be_bytes([b.data[4], b.data[5]]) as u32)
                .unwrap_or(0),
            year: self
                .data_boxes(b"\xa9day")
                .filter_map(DataBox::text)
                .find_map(|t| {
                    genres::parse_uint(&t).or_else(|| {
                        let s: String = if t.chars().count() > 4 {
                            t.chars().take(4).collect()
                        } else {
                            t
                        };
                        genres::parse_uint(&s)
                    })
                })
                .unwrap_or(0),
            publisher: self.dash(it, "publisher"),
            genres: genre_list,
            picture_sizes: self
                .data_boxes(b"covr")
                .filter(|b| matches!(b.flags, 0x0d | 0x0e | 0x1b) || b.flags == 0)
                .map(|b| b.data.len())
                .collect(),
            mb_release_country: self.dash(it, "MusicBrainz Album Release Country"),
            mb_release_status: self.dash(it, "MusicBrainz Album Status"),
            mb_release_type: self.dash(it, "MusicBrainz Album Type"),
            mb_release_id: self.dash(it, "MusicBrainz Album Id"),
            mb_artist_id: self.dash_joined("MusicBrainz Artist Id"),
            mb_release_artist_id: self.dash_joined("MusicBrainz Album Artist Id"),
            mb_release_group_id: self.dash(it, "MusicBrainz Release Group Id"),
            mb_track_id: self.dash(it, "MusicBrainz Track Id"),
        }
    }

    /// `AudioTag.Read`'s Apple branch.
    pub fn extras(&self) -> Extras {
        let it = "com.apple.iTunes";
        Extras {
            media: self.dash(it, "MEDIA"),
            date: self
                .data_boxes(b"\xa9day")
                .next()
                .and_then(DataBox::text)
                .as_deref()
                .and_then(try_parse_date),
            original_date: self.dash(it, "Original Date").as_deref().and_then(try_parse_date),
            publisher: None,
            album_comment: self.dash(it, "MusicBrainz Album Comment"),
            release_track_id: self.dash(it, "MusicBrainz Release Track Id"),
            release_status: None,
            release_type: None,
        }
    }
}

/// The `esds`'s average bit rate, in kbit/s.
fn esds_bitrate(esds: &[u8]) -> Option<u32> {
    let mut p = 4; // version and flags
    let read_len = |p: &mut usize| -> Option<u32> {
        let mut len = 0u32;
        for _ in 0..4 {
            let b = *esds.get(*p)?;
            *p += 1;
            len = (len << 7) | (b & 0x7f) as u32;
            if b & 0x80 == 0 {
                break;
            }
        }
        Some(len)
    };
    if *esds.get(p)? == 0x03 {
        p += 1;
        read_len(&mut p)?;
        p += 2;
        let flags = *esds.get(p)?;
        p += 1;
        if flags & 0x80 != 0 {
            p += 2;
        }
        if flags & 0x40 != 0 {
            let n = *esds.get(p)? as usize;
            p += 1 + n;
        }
        if flags & 0x20 != 0 {
            p += 2;
        }
    } else {
        p += 3;
    }
    while p < esds.len() {
        let tag = esds[p];
        p += 1;
        let len = read_len(&mut p)? as usize;
        if tag == 0x04 {
            let b = esds.get(p + 9..p + 13)?;
            return Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) / 1000);
        }
        p += len;
    }
    None
}

/// The `moov` box, found by its header among the top-level boxes, read
/// whole: the media data is never read.
fn read_moov(src: &mut super::source::Source) -> TagResult<Option<Vec<u8>>> {
    let len = src.len();
    let mut p = 0u64;
    while len - p >= 8 {
        let h = src.read(p, 16)?;
        let size32 = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let (header, size) = match size32 {
            0 => (8, len - p),
            1 if h.len() >= 16 => (16, u64::from_be_bytes(h[8..16].try_into().unwrap_or([0; 8]))),
            1 => return Ok(None),
            n => (8, n),
        };
        if size < header || size > len - p {
            return Ok(None);
        }
        if &h[4..8] == b"moov" {
            // Read whole into memory: a moov past what a usize holds is no tag.
            let Ok(body) = usize::try_from(size - header) else {
                return Ok(None);
            };
            return Ok(Some(src.read(p + header, body)?));
        }
        p += size;
    }
    Ok(None)
}

pub fn read(src: &mut super::source::Source) -> TagResult<ReadFile> {
    let Some(moov_body) = read_moov(src)? else {
        return corrupt("mvhd box not found.");
    };
    let moov = BoxRef {
        kind: *b"moov",
        body: &moov_body,
    };
    let mut on_disk = TagTypes::default();
    let ilst = child(moov.body, b"udta")
        .and_then(|u| child(u.body, b"meta"))
        .and_then(|m| child(m.body.get(4..)?, b"ilst"));
    let tag = match ilst {
        Some(i) => {
            on_disk.insert(TagTypes::APPLE);
            AppleTag::parse(i.body)
        }
        None => AppleTag::default(),
    };
    let Some(mvhd) = child(moov.body, b"mvhd") else {
        return corrupt("mvhd box not found.");
    };
    let m = mvhd.body;
    let (timescale, duration) = if m.first() == Some(&1) && m.len() >= 32 {
        (
            u32::from_be_bytes([m[20], m[21], m[22], m[23]]),
            u64::from_be_bytes(m[24..32].try_into().unwrap_or([0; 8])),
        )
    } else if m.len() >= 20 {
        (
            u32::from_be_bytes([m[12], m[13], m[14], m[15]]),
            u32::from_be_bytes([m[16], m[17], m[18], m[19]]) as u64,
        )
    } else {
        return corrupt("mvhd box too small.");
    };
    let ticks = if timescale > 0 {
        ticks_from_seconds(duration as f64 / timescale as f64)
    } else {
        0
    };
    let mut codec = None;
    for trak in boxes(moov.body).into_iter().filter(|b| &b.kind == b"trak") {
        let Some(mdia) = child(trak.body, b"mdia") else {
            continue;
        };
        let is_sound = child(mdia.body, b"hdlr").is_some_and(|h| h.body.get(8..12) == Some(b"soun"));
        if !is_sound {
            continue;
        }
        let Some(stsd) = child(mdia.body, b"minf")
            .and_then(|m| child(m.body, b"stbl"))
            .and_then(|s| child(s.body, b"stsd"))
        else {
            continue;
        };
        let Some(entry) = stsd.body.get(8..).and_then(|e| boxes(e).into_iter().next()) else {
            continue;
        };
        let b = entry.body;
        if b.len() < 28 {
            continue;
        }
        let channels = u16::from_be_bytes([b[16], b[17]]) as i32;
        let rate = (u32::from_be_bytes([b[24], b[25], b[26], b[27]]) >> 16) as i32;
        let bitrate = boxes(&b[28..])
            .into_iter()
            .find(|c| &c.kind == b"esds")
            .and_then(|e| esds_bitrate(e.body))
            .unwrap_or(0);
        codec = Some(Codec {
            description: format!("MPEG-4 Audio ({})", String::from_utf8_lossy(&entry.kind)),
            bitrate: bitrate as i32,
            sample_rate: rate,
            channels,
            bits_per_sample: 0,
        });
        break;
    }
    let extras = if on_disk.has(TagTypes::APPLE) {
        tag.extras()
    } else {
        Extras::default()
    };
    Ok(ReadFile {
        tags: vec![tag.fields()],
        on_disk,
        extras,
        codec,
        duration: ticks,
    })
}
