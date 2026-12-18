//! What a reader reads from: a file, read by ranges, or bytes in memory
//! (the tests). A reader asks only for the ranges TagLib reads: the tags
//! at both ends and the stream's first headers, never the audio.
//!
//! Offsets and the length are `u64`, never `usize`: on a 32-bit build
//! (armv7) a `usize` stops at 4 GiB, and an audiobook or a long hi-res
//! recording is past it; only what is read into memory is a `usize`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub enum Source {
    File { file: File, len: u64 },
    Memory(Vec<u8>),
}

impl Source {
    pub fn open(file: File) -> std::io::Result<Source> {
        let len = file.metadata()?.len();
        Ok(Source::File { file, len })
    }

    pub fn len(&self) -> u64 {
        match self {
            Source::File { len, .. } => *len,
            Source::Memory(d) => d.len() as u64,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Up to `n` bytes at `offset`: fewer at the end of the file, none
    /// past it.
    pub fn read(&mut self, offset: u64, n: usize) -> std::io::Result<Vec<u8>> {
        let len = self.len();
        if offset >= len {
            return Ok(Vec::new());
        }
        // What is left fits a usize whenever it is less than n.
        let n = usize::try_from(len - offset).map_or(n, |left| n.min(left));
        match self {
            Source::Memory(d) => {
                let offset = offset as usize;
                Ok(d[offset..offset + n].to_vec())
            }
            Source::File { file, .. } => {
                file.seek(SeekFrom::Start(offset))?;
                // A size read from a header is no promise: grow as read.
                let mut buf = Vec::with_capacity(n.min(1 << 20));
                file.by_ref().take(n as u64).read_to_end(&mut buf)?;
                Ok(buf)
            }
        }
    }
}
