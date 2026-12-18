//! TagLib's `NonContainer.File` (the tags at the start and at the end of a
//! stream) and `Mpeg.AudioFile` with its `AudioHeader`, `XingHeader` and
//! `VBRIHeader`: MP3's tags and properties.

use super::source::Source;
use super::{
    ape, corrupt, id3v1, id3v2, ticks_from_seconds, total_seconds, Codec, Extras, ReadFile, TagFields,
    TagResult, TagTypes, Ticks,
};

/// A tag of a non-container file.
#[derive(Debug, Clone)]
pub enum OuterTag {
    Id3v2(id3v2::Tag),
    Id3v1(Box<TagFields>),
    Ape(ape::Tag),
}

impl OuterTag {
    pub fn fields(&self) -> TagFields {
        match self {
            OuterTag::Id3v2(t) => t.fields(),
            OuterTag::Id3v1(f) => (**f).clone(),
            OuterTag::Ape(t) => t.fields(),
        }
    }
    fn kind(&self) -> TagTypes {
        match self {
            OuterTag::Id3v2(_) => TagTypes::ID3V2,
            OuterTag::Id3v1(_) => TagTypes::ID3V1,
            OuterTag::Ape(_) => TagTypes::APE,
        }
    }
}

/// The tags around a stream and where the stream is.
#[derive(Debug, Clone, Default)]
pub struct Outer {
    pub tags: Vec<OuterTag>,
    pub start: u64,
    pub end: u64,
    pub on_disk: TagTypes,
}

impl Outer {
    /// `AudioTag.Read`'s branch: the first tag of the kind it looks for.
    pub fn extras(&self) -> Extras {
        if self.on_disk.has(TagTypes::ID3V2) {
            if let Some(OuterTag::Id3v2(t)) = self.tags.iter().find(|t| matches!(t, OuterTag::Id3v2(_))) {
                return t.extras();
            }
        }
        if self.on_disk.has(TagTypes::APE) {
            if let Some(OuterTag::Ape(t)) = self.tags.iter().find(|t| matches!(t, OuterTag::Ape(_))) {
                return t.extras();
            }
        }
        Extras::default()
    }
}

/// `StartTag.read_size` and `EndTag.read_size`: the longest header a tag
/// begins with, the longest footer (or ID3v1) it ends with.
const START_READ: usize = 32;
const END_READ: usize = 128;
const END_READ_U64: u64 = END_READ as u64;

/// `StartTag.Read` then `EndTag.Read`.
pub fn read_outer(src: &mut Source) -> TagResult<Outer> {
    let len = src.len();
    let mut out = Outer::default();
    // Start: ID3v2 or APE tags, one after the other.
    let mut start = 0u64;
    loop {
        let block = src.read(start, START_READ)?;
        if block.starts_with(ape::IDENTIFIER) {
            // An APE tag at the start begins with its header; one of no
            // size, or reaching past the file, ends the start tags.
            let Ok(footer) = ape::Footer::parse(&block) else {
                break;
            };
            let size = footer.complete_size();
            if size < ape::FOOTER_SIZE || size as u64 > len - start {
                break;
            }
            let tag = src.read(start, size)?;
            out.tags.push(OuterTag::Ape(ape::Tag::parse_at_footer(
                &tag,
                size - ape::FOOTER_SIZE,
            )?));
            start += size as u64;
            continue;
        }
        if block.starts_with(b"ID3") {
            let Ok(header) = id3v2::Header::parse(&block) else {
                break;
            };
            let size = header.complete_size();
            let tag = id3v2::Tag::parse(&src.read(start, size)?)?;
            out.tags.push(OuterTag::Id3v2(tag));
            start = start.saturating_add(size as u64);
            continue;
        }
        break;
    }
    out.start = start.min(len);
    for t in &out.tags {
        out.on_disk.insert(t.kind());
    }
    if out.start == len {
        out.end = len;
        return Ok(out);
    }
    // End: APE, ID3v2 with a footer, ID3v1, read backwards.
    let mut end = len;
    let mut end_tags = Vec::new();
    while end >= END_READ_U64 && end > out.start {
        let block = src.read(end - END_READ_U64, END_READ)?;
        let ape_at = END_READ - ape::FOOTER_SIZE;
        if &block[ape_at..ape_at + 8] == ape::IDENTIFIER {
            let Ok(footer) = ape::Footer::parse(&block[ape_at..]) else {
                break;
            };
            let size = footer.complete_size();
            if size < ape::FOOTER_SIZE || footer.is_header() || size as u64 > end {
                break;
            }
            let tag = src.read(end - size as u64, size)?;
            match ape::Tag::parse_at_footer(&tag, size - ape::FOOTER_SIZE) {
                Ok(t) => end_tags.insert(0, OuterTag::Ape(t)),
                Err(_) => break,
            }
            end -= size as u64;
            continue;
        }
        let id3_at = END_READ - 10;
        if &block[id3_at..id3_at + 3] == b"3DI" {
            // An ID3v2 footer: the same layout as the header.
            let mut header = block[id3_at..].to_vec();
            header[..3].copy_from_slice(b"ID3");
            let Ok(h) = id3v2::Header::parse(&header) else {
                break;
            };
            let size = h.complete_size();
            if size as u64 > end {
                break;
            }
            match id3v2::Tag::parse(&src.read(end - size as u64, size)?) {
                Ok(t) => end_tags.insert(0, OuterTag::Id3v2(t)),
                Err(_) => break,
            }
            end -= size as u64;
            continue;
        }
        if block.starts_with(b"TAG") {
            end_tags.insert(0, OuterTag::Id3v1(Box::new(id3v1::parse(&block))));
            end -= id3v1::SIZE as u64;
            continue;
        }
        break;
    }
    for t in &end_tags {
        out.on_disk.insert(t.kind());
    }
    out.tags.extend(end_tags);
    out.end = end.max(out.start);
    Ok(out)
}

const SAMPLE_RATES: [[i32; 4]; 3] = [
    [44100, 48000, 32000, 0],
    [22050, 24000, 16000, 0],
    [11025, 12000, 8000, 0],
];
const BLOCK_SIZE: [[i32; 4]; 3] = [[0, 384, 1152, 1152], [0, 384, 1152, 576], [0, 384, 1152, 576]];
const BITRATES: [[[i32; 16]; 3]; 2] = [
    [
        [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, -1,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, -1,
        ],
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, -1,
        ],
    ],
    [
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, -1,
        ],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, -1],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, -1],
    ],
];

/// `Mpeg.AudioHeader` with its Xing or VBRI header.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioHeader {
    flags: u32,
    stream_length: i64,
    xing: Option<(u32, u32)>,
    vbri: Option<(u32, u32)>,
}

impl AudioHeader {
    /// 0 for version 1, 1 for 2, 2 for 2.5.
    fn version(&self) -> usize {
        match (self.flags >> 19) & 3 {
            0 => 2,
            2 => 1,
            _ => 0,
        }
    }
    fn layer(&self) -> usize {
        match (self.flags >> 17) & 3 {
            1 => 3,
            2 => 2,
            _ => 1,
        }
    }
    fn single_channel(&self) -> bool {
        (self.flags >> 6) & 3 == 3
    }
    fn padded(&self) -> bool {
        (self.flags >> 9) & 1 == 1
    }
    pub fn sample_rate(&self) -> i32 {
        SAMPLE_RATES[self.version()][((self.flags >> 10) & 3) as usize]
    }
    pub fn channels(&self) -> i32 {
        if self.single_channel() {
            1
        } else {
            2
        }
    }
    fn frame_bitrate(&self) -> i32 {
        BITRATES[if self.version() == 0 { 0 } else { 1 }][self.layer() - 1]
            [((self.flags >> 12) & 0xf) as usize]
    }

    pub fn bitrate(&self) -> i32 {
        for (frames, size) in [self.xing, self.vbri].into_iter().flatten() {
            // The duration is asked last, as TagLib's `&&` does: without
            // Xing or VBRI figures it depends on this bit rate.
            if size > 0 && frames > 0 {
                let d = self.duration();
                if d > 0 {
                    return ((size as i64 * 8) as f64 / total_seconds(d) / 1000.0).round_ties_even() as i32;
                }
            }
            // The Xing header present but empty falls through to the VBRI
            // one, which is never read when Xing is.
        }
        self.frame_bitrate()
    }

    fn frame_length(&self) -> i32 {
        let (rate, br) = (self.sample_rate(), self.bitrate());
        if rate == 0 {
            return 0;
        }
        match self.layer() {
            1 => 48000 * br / rate + if self.padded() { 4 } else { 0 },
            2 => 144000 * br / rate + i32::from(self.padded()),
            3 if self.version() == 0 => 144000 * br / rate + i32::from(self.padded()),
            3 => 72000 * br / rate + i32::from(self.padded()),
            _ => 0,
        }
    }

    pub fn duration(&self) -> Ticks {
        let rate = self.sample_rate();
        if let Some((frames, _)) = self.xing.filter(|(f, _)| *f > 0) {
            let per_frame = BLOCK_SIZE[self.version()][self.layer()] as f64 / rate as f64;
            return ticks_from_seconds(per_frame * frames as f64);
        }
        if let Some((frames, _)) = self.vbri.filter(|(f, _)| *f > 0) {
            let per_frame = BLOCK_SIZE[self.version()][self.layer()] as f64 / rate as f64;
            return ticks_from_seconds((per_frame * frames as f64).round_ties_even());
        }
        // Constant bit rate: the frame length and bit rate of this header,
        // without the Xing figures (none here).
        let br = self.frame_bitrate();
        let fl = self.frame_length();
        if fl > 0 && br > 0 {
            let frames = (self.stream_length + fl as i64 - 1) / fl as i64;
            return ticks_from_seconds((fl as i64 * frames) as f64 / (br as f64 * 125.0));
        }
        0
    }

    pub fn description(&self) -> String {
        let v = ["1", "2", "2.5"][self.version()];
        let vbr = if self.xing.is_some() || self.vbri.is_some() {
            " VBR"
        } else {
            ""
        };
        format!("MPEG Version {v} Audio, Layer {}{vbr}", self.layer())
    }

    fn header_error(d: &[u8]) -> bool {
        if d.len() < 4 || d[0] != 0xff {
            return true;
        }
        if (d[1] & 0xe6) <= 0xe0 || (d[1] & 0x18) == 0x08 {
            return true;
        }
        let flags = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
        ((flags >> 12) & 0xf) == 0xf || ((flags >> 10) & 3) == 3
    }

    fn at(data: &[u8], pos: usize) -> AudioHeader {
        let d = &data[pos..pos + 4];
        let mut h = AudioHeader {
            flags: u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
            ..Default::default()
        };
        let xing_offset = if h.version() == 0 {
            if h.single_channel() {
                0x15
            } else {
                0x24
            }
        } else if h.single_channel() {
            0x0d
        } else {
            0x15
        };
        let x = pos + xing_offset;
        // TagLib's identifier is `Xing` alone: LAME's `Info` header of a
        // constant bit rate file is not read.
        if x + 16 <= data.len() && &data[x..x + 4] == b"Xing" {
            let mut p = x + 8;
            let mut frames = 0;
            let mut size = 0;
            if data[x + 7] & 1 != 0 {
                frames = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
                p += 4;
            }
            if data[x + 7] & 2 != 0 {
                size = u32::from_be_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
            }
            h.xing = Some((frames, size));
            return h;
        }
        let v = pos + 0x24;
        if v + 24 <= data.len() && &data[v..v + 4] == b"VBRI" {
            let be = |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            h.vbri = Some((be(v + 14), be(v + 10)));
        }
        h
    }

    /// `AudioHeader.Find(file, position, length)`.
    pub fn find(data: &[u8], start: usize, length: usize) -> Option<AudioHeader> {
        let end = start.saturating_add(length);
        let mut i = start;
        while i + 3 < data.len() && i < end {
            if data[i] == 0xff && data[i + 1] > 0xe0 && !Self::header_error(&data[i..i + 4]) {
                return Some(Self::at(data, i));
            }
            i += 1;
        }
        None
    }
}

/// `Mpeg.AudioFile`.
pub fn read(src: &mut Source) -> TagResult<ReadFile> {
    let outer = read_outer(src)?;
    // `AudioHeader.Find(start, 0x4000)`, and the Xing or VBRI header after
    // the last place one may begin.
    let head = src.read(outer.start, 0x4000 + 64)?;
    let Some(mut header) = AudioHeader::find(&head, 0, 0x4000) else {
        return corrupt("MPEG audio header not found.");
    };
    header.stream_length = (outer.end - outer.start) as i64;
    let codec = Codec {
        description: header.description(),
        bitrate: header.bitrate(),
        sample_rate: header.sample_rate(),
        channels: header.channels(),
        bits_per_sample: 0,
    };
    Ok(ReadFile {
        tags: outer.tags.iter().map(OuterTag::fields).collect(),
        on_disk: outer.on_disk,
        extras: outer.extras(),
        codec: Some(codec),
        duration: header.duration(),
    })
}
