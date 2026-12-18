//! TagLib's `Asf.File` and `Asf.Tag`: WMA. The header object's children
//! give the duration (file properties), the codec (the audio stream's
//! `WAVEFORMATEX`) and the tags (content description and extended content
//! description). No crate known to the work order reads ASF (decision 3).

use super::genres;
use super::id3v2::{decode, StringType};
use super::{corrupt, try_parse_date, Codec, Extras, ReadFile, TagFields, TagResult, TagTypes};

/// A GUID as it is stored: the first three fields little endian.
const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let a = a.to_le_bytes();
    let b = b.to_le_bytes();
    let c = c.to_le_bytes();
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
    ]
}

const HEADER: [u8; 16] = guid(
    0x75B22630,
    0x668E,
    0x11CF,
    [0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C],
);
const FILE_PROPERTIES: [u8; 16] = guid(
    0x8CABDCA1,
    0xA947,
    0x11CF,
    [0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65],
);
const STREAM_PROPERTIES: [u8; 16] = guid(
    0xB7DC0791,
    0xA9B7,
    0x11CF,
    [0x8E, 0xE6, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65],
);
const CONTENT_DESCRIPTION: [u8; 16] = guid(
    0x75B22633,
    0x668E,
    0x11CF,
    [0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C],
);
const EXTENDED_CONTENT_DESCRIPTION: [u8; 16] = guid(
    0xD2D0A440,
    0xE307,
    0x11D2,
    [0x97, 0xF0, 0x00, 0xA0, 0xC9, 0x5E, 0xA8, 0x50],
);
const AUDIO_MEDIA: [u8; 16] = guid(
    0xF8699E40,
    0x5B4D,
    0x11CF,
    [0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44, 0x2B],
);

/// `ContentDescriptor`'s value.
#[derive(Debug, Clone)]
enum Value {
    Unicode(String),
    Bytes(Vec<u8>),
    Number(u64),
}

#[derive(Debug, Clone)]
struct Descriptor {
    name: String,
    value: Value,
}

impl Descriptor {
    /// `ToDWord()`.
    fn dword(&self) -> u32 {
        match &self.value {
            Value::Unicode(s) => genres::parse_uint(s).unwrap_or(0),
            Value::Number(n) => *n as u32,
            Value::Bytes(_) => 0,
        }
    }
}

/// `Asf.Tag`.
#[derive(Debug, Clone, Default)]
pub struct Tag {
    title: String,
    author: String,
    descriptors: Vec<Descriptor>,
}

struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> TagResult<&[u8]> {
        let Some(s) = self.d.get(self.p..self.p + n) else {
            return corrupt("Unexpected end of ASF data.");
        };
        self.p += n;
        Ok(s)
    }
    fn word(&mut self) -> TagResult<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn dword(&mut self) -> TagResult<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn qword(&mut self) -> TagResult<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
    }
    /// `ReadUnicode`: UTF-16LE cut at the first NUL.
    fn unicode(&mut self, n: usize) -> TagResult<String> {
        let s = decode(self.take(n)?, StringType::Utf16Le);
        Ok(match s.find('\0') {
            Some(i) => s[..i].to_string(),
            None => s,
        })
    }
}

fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn split_clean(s: Option<String>) -> Vec<String> {
    match s {
        Some(s) if !s.trim().is_empty() => s.split(';').map(|p| p.trim().to_string()).collect(),
        _ => Vec::new(),
    }
}

impl Tag {
    fn descriptors<'a>(&'a self, names: &'a [&'a str]) -> impl Iterator<Item = &'a Descriptor> + 'a {
        names
            .iter()
            .flat_map(move |n| self.descriptors.iter().filter(move |d| d.name == *n))
    }

    /// `GetDescriptorString`: the first Unicode value of the names.
    pub fn string(&self, names: &[&str]) -> Option<String> {
        self.descriptors(names).find_map(|d| match &d.value {
            Value::Unicode(s) => Some(s.clone()),
            _ => None,
        })
    }

    pub fn fields(&self) -> TagFields {
        let part = self.string(&["WM/PartOfSet"]);
        let part_n = |i: usize| -> u32 {
            part.as_deref()
                .and_then(|t| t.split('/').nth(i).and_then(genres::parse_uint))
                .unwrap_or(0)
        };
        let genres_list = match self.string(&["WM/Genre", "WM/GenreID", "Genre"]) {
            Some(v) if !v.trim().is_empty() => v
                .split(';')
                .map(|g| {
                    let g = g.trim();
                    if let (Some(close), true) = (g.find(')'), g.starts_with('(')) {
                        if close > 0 {
                            if let Some(id) = genres::parse_byte(&g[1..close]) {
                                return genres::index_to_audio(id).unwrap_or_default().to_string();
                            }
                        }
                    }
                    g.to_string()
                })
                .collect(),
            _ => Vec::new(),
        };
        let pictures = self
            .descriptors(&["WM/Picture"])
            .filter_map(|d| match &d.value {
                Value::Bytes(b) => picture_size(b),
                _ => None,
            })
            .collect();
        TagFields {
            title: non_empty(&self.title),
            performers: split_clean(non_empty(&self.author)),
            album_artists: split_clean(self.string(&["WM/AlbumArtist", "AlbumArtist"])),
            album: self.string(&["WM/AlbumTitle", "Album"]),
            track: self
                .descriptors(&["WM/TrackNumber"])
                .map(Descriptor::dword)
                .find(|v| *v != 0)
                .unwrap_or(0),
            track_count: self
                .descriptors(&["TrackTotal"])
                .map(Descriptor::dword)
                .find(|v| *v != 0)
                .unwrap_or(0),
            disc: part_n(0),
            disc_count: part_n(1),
            year: self
                .string(&["WM/Year"])
                .filter(|t| t.chars().count() >= 4)
                .and_then(|t| genres::parse_uint(&t.chars().take(4).collect::<String>()))
                .unwrap_or(0),
            publisher: None,
            genres: genres_list,
            picture_sizes: pictures,
            mb_release_country: self.string(&["MusicBrainz/Album Release Country"]),
            mb_release_status: self.string(&["MusicBrainz/Album Status"]),
            mb_release_type: self.string(&["MusicBrainz/Album Type"]),
            mb_release_id: self.string(&["MusicBrainz/Album Id"]),
            mb_artist_id: self.string(&["MusicBrainz/Artist Id"]),
            mb_release_artist_id: self.string(&["MusicBrainz/Album Artist Id"]),
            mb_release_group_id: self.string(&["MusicBrainz/Release Group Id"]),
            mb_track_id: self.string(&["MusicBrainz/Track Id"]),
        }
    }

    /// `AudioTag.Read`'s ASF branch.
    pub fn extras(&self) -> Extras {
        Extras {
            media: self.string(&["WM/Media"]),
            date: self.string(&["WM/Year"]).as_deref().and_then(try_parse_date),
            original_date: self
                .string(&["WM/OriginalReleaseTime"])
                .as_deref()
                .and_then(try_parse_date),
            publisher: Some(self.string(&["WM/Publisher"])),
            album_comment: self.string(&["MusicBrainz/Album Comment"]),
            release_track_id: self.string(&["MusicBrainz/Release Track Id"]),
            release_status: None,
            release_type: None,
        }
    }
}

/// `PictureFromData`'s data size.
fn picture_size(b: &[u8]) -> Option<usize> {
    if b.len() < 9 {
        return None;
    }
    let size = u32::from_le_bytes([b[1], b[2], b[3], b[4]]) as usize;
    let mut p = 5;
    for _ in 0..2 {
        let mut i = p;
        loop {
            if i + 2 > b.len() {
                return None;
            }
            if b[i] == 0 && b[i + 1] == 0 {
                break;
            }
            i += 2;
        }
        p = i + 2;
    }
    Some(size.min(b.len().saturating_sub(p)))
}

/// `Asf.File`.
pub fn read(src: &mut super::source::Source) -> TagResult<ReadFile> {
    // The header object alone: its size is in its first 24 bytes.
    let head = src.read(0, 24)?;
    if head.len() < 24 {
        return corrupt("File does not start with AsfHeaderObject.");
    }
    let size = u64::from_le_bytes(head[16..24].try_into().unwrap_or([0; 8]));
    let size = usize::try_from(size.min(src.len())).unwrap_or(usize::MAX);
    parse(&src.read(0, size)?)
}

/// The header object's children.
fn parse(data: &[u8]) -> TagResult<ReadFile> {
    let mut r = Reader { d: data, p: 0 };
    if r.take(16)? != HEADER {
        return corrupt("File does not start with AsfHeaderObject.");
    }
    let _size = r.qword()?;
    let count = r.dword()?;
    r.take(2)?;
    let mut tag = Tag::default();
    let mut on_disk = TagTypes::default();
    let mut duration = 0i64;
    let mut codec: Option<Codec> = None;
    for _ in 0..count {
        let start = r.p;
        let id: [u8; 16] = r.take(16)?.try_into().unwrap_or([0; 16]);
        let size = r.qword()? as usize;
        if size < 24 {
            return corrupt("Object size too small.");
        }
        let Some(end) = start.checked_add(size).filter(|e| *e <= data.len()) else {
            return corrupt("Object size reaches past the header.");
        };
        if id == FILE_PROPERTIES {
            r.take(16 + 8 + 8 + 8)?;
            let play = r.qword()? as i64;
            let _send = r.qword()?;
            let preroll = r.qword()? as i64;
            // `PlayDuration` in ticks, less `Preroll` in milliseconds, and
            // less the preroll once more as ticks: what the fork of TagLib
            // Lidarr ships (2.2.0.27) gives, measured on the clips (the
            // original reads 5.99869 s where play less preroll is 5.999 s).
            duration = play - preroll * 10_000 - preroll;
        } else if id == STREAM_PROPERTIES {
            let stream_type: [u8; 16] = r.take(16)?.try_into().unwrap_or([0; 16]);
            r.take(16 + 8)?;
            let specific_len = r.dword()? as usize;
            r.take(4 + 2 + 4)?;
            let specific = r.take(specific_len)?;
            if stream_type == AUDIO_MEDIA && codec.is_none() && specific.len() >= 16 {
                codec = Some(wave_format(specific));
            }
        } else if id == CONTENT_DESCRIPTION {
            on_disk.insert(TagTypes::ASF);
            let lens = [r.word()?, r.word()?, r.word()?, r.word()?, r.word()?];
            tag.title = r.unicode(lens[0] as usize)?;
            tag.author = r.unicode(lens[1] as usize)?;
        } else if id == EXTENDED_CONTENT_DESCRIPTION {
            on_disk.insert(TagTypes::ASF);
            let n = r.word()?;
            for _ in 0..n {
                let name_len = r.word()? as usize;
                let name = r.unicode(name_len)?;
                let ty = r.word()?;
                let value_len = r.word()? as usize;
                let value = match ty {
                    0 => Value::Unicode(r.unicode(value_len)?),
                    1 => Value::Bytes(r.take(value_len)?.to_vec()),
                    2 | 3 => Value::Number(r.dword()? as u64),
                    4 => Value::Number(r.qword()?),
                    5 => Value::Number(r.word()? as u64),
                    _ => return corrupt("Failed to parse content descriptor."),
                };
                tag.descriptors.push(Descriptor { name, value });
            }
        }
        r.p = end;
    }
    let extras = if on_disk.has(TagTypes::ASF) {
        tag.extras()
    } else {
        Extras::default()
    };
    Ok(ReadFile {
        tags: vec![tag.fields()],
        on_disk,
        extras,
        codec,
        duration,
    })
}

/// `Riff.WaveFormatEx`.
fn wave_format(d: &[u8]) -> Codec {
    let le16 = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
    let le32 = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let format = le16(0);
    let avg_bytes = le32(8);
    Codec {
        description: wave_description(format),
        bitrate: (avg_bytes as f64 * 8.0 / 1000.0).round_ties_even() as i32,
        sample_rate: le32(4) as i32,
        channels: le16(2) as i32,
        bits_per_sample: le16(14) as i32,
    }
}

/// `WaveFormatEx.Description`, for the formats a WMA or a WAV carries.
fn wave_description(format: u16) -> String {
    let known = match format {
        0x0000 => "Unknown Wave Format",
        0x0001 => "PCM Audio",
        0x0002 => "Microsoft Adaptive PCM Audio",
        0x0003 => "PCM Audio in IEEE floating-point format",
        0x0006 => "Microsoft ALAW Audio",
        0x0007 => "Microsoft MULAW Audio",
        0x0055 => "ISO/MPEG Layer 3 Audio",
        0x0160 => "Microsoft WMA1 Audio",
        0x0161 => "Microsoft WMA2 Audio",
        0x0162 => "Microsoft Multichannel WMA Audio",
        0x0163 => "Microsoft Lossless WMA Audio",
        _ => return format!("Unknown Audio ({format})"),
    };
    known.to_string()
}
