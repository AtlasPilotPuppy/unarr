//! TagLib's `Flac.File` and `Flac.StreamHeader`.

use super::mpeg::read_outer;
use super::source::Source;
use super::xiph::Comment;
use super::{corrupt, ticks_from_seconds, total_seconds, Codec, ReadFile, TagResult, TagTypes};

/// `Flac.StreamHeader` over the 34 bytes of `STREAMINFO`.
#[derive(Debug, Clone, Copy)]
pub struct StreamHeader {
    flags: u32,
    low_length: u32,
    stream_length: i64,
}

impl StreamHeader {
    pub fn sample_rate(&self) -> i32 {
        (self.flags >> 12) as i32
    }
    pub fn channels(&self) -> i32 {
        (((self.flags >> 9) & 7) + 1) as i32
    }
    pub fn bits_per_sample(&self) -> i32 {
        (((self.flags >> 4) & 31) + 1) as i32
    }
    fn high_length(&self) -> u32 {
        let rate = self.sample_rate() as u32;
        ((self.flags & 0xf) << 28).checked_div(rate).map_or(0, |v| v << 4)
    }
    pub fn duration(&self) -> super::Ticks {
        if self.sample_rate() > 0 && self.stream_length > 0 {
            ticks_from_seconds(self.low_length as f64 / self.sample_rate() as f64 + self.high_length() as f64)
        } else {
            0
        }
    }
    pub fn bitrate(&self) -> i32 {
        let d = self.duration();
        if d > 0 {
            ((self.stream_length * 8) as f64 / total_seconds(d) / 1000.0) as i32
        } else {
            0
        }
    }
}

/// `Flac.File`: the tags around the stream (ID3v2 before `fLaC`, ID3v1 or
/// APE after), the metadata blocks, the stream header.
pub fn read(src: &mut Source) -> TagResult<ReadFile> {
    let outer = read_outer(src)?;
    // `ReadBlocks`: `fLaC` is looked for from the start, a window at a time.
    const WINDOW: usize = 64 * 1024;
    let mut pos = outer.start;
    loop {
        let chunk = src.read(pos, WINDOW + 3)?;
        if let Some(found) = chunk.windows(4).position(|w| w == b"fLaC") {
            pos += (found + 4) as u64;
            break;
        }
        if chunk.len() < WINDOW + 3 {
            return corrupt("FLAC stream not found at starting position.");
        }
        pos += WINDOW as u64;
    }
    let mut stream_info: Option<Vec<u8>> = None;
    let mut first = true;
    let mut comment: Option<Comment> = None;
    let mut pictures = Vec::new();
    loop {
        let h = src.read(pos, 4)?;
        if h.len() < 4 {
            return corrupt("Block header could not be read.");
        }
        let last = h[0] & 0x80 != 0;
        let ty = h[0] & 0x7f;
        let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
        let body = src.read(pos + 4, len)?;
        if body.len() < len {
            return corrupt("Block data could not be read.");
        }
        let body = &body[..];
        if first && ty != 0 {
            return corrupt("FLAC stream does not begin with StreamInfo.");
        }
        first = false;
        match ty {
            0 if stream_info.is_none() => stream_info = Some(body.to_vec()),
            4 if comment.is_none() => comment = Some(Comment::parse(body)),
            6 => {
                if let Some(size) = picture_size(body) {
                    pictures.push(size);
                }
            }
            _ => {}
        }
        pos += 4 + len as u64;
        if last {
            break;
        }
    }
    let info = stream_info.unwrap_or_default();
    if info.len() < 18 {
        return corrupt("Not enough data in FLAC header.");
    }
    let header = StreamHeader {
        flags: u32::from_be_bytes([info[10], info[11], info[12], info[13]]),
        low_length: u32::from_be_bytes([info[14], info[15], info[16], info[17]]),
        stream_length: outer.end as i64 - pos as i64,
    };
    let mut on_disk = outer.on_disk;
    let mut tags = Vec::new();
    let mut meta = comment.as_ref().map(Comment::fields).unwrap_or_default();
    meta.picture_sizes = pictures.clone();
    if comment.is_some() {
        on_disk.insert(TagTypes::XIPH);
    }
    if !pictures.is_empty() {
        on_disk.insert(TagTypes::FLAC_METADATA);
    }
    tags.push(meta);
    tags.extend(outer.tags.iter().map(super::mpeg::OuterTag::fields));
    let extras = if on_disk.has(TagTypes::ID3V2) {
        outer.extras()
    } else if let Some(c) = comment.as_ref() {
        c.extras()
    } else {
        outer.extras()
    };
    Ok(ReadFile {
        tags,
        on_disk,
        extras,
        codec: Some(Codec {
            description: "Flac Audio".into(),
            bitrate: header.bitrate(),
            sample_rate: header.sample_rate(),
            channels: header.channels(),
            bits_per_sample: header.bits_per_sample(),
        }),
        duration: header.duration(),
    })
}

/// A `PICTURE` block's data size.
fn picture_size(b: &[u8]) -> Option<usize> {
    let be = |i: usize| {
        b.get(i..i + 4)
            .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as usize)
    };
    let mut p = 4;
    p += 4 + be(p)?;
    p += 4 + be(p)?;
    p += 16;
    be(p)
}
