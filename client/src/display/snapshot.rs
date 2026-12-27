//! Snapshot display: writes the latest presented frame to a PNG, at most every
//! `interval`. For headless runs (CI, QEMU-less UI work) where a human or the
//! test wants to look at what the appliance would show.
//!
//! The PNG is written with stored (uncompressed) deflate blocks: no dependency,
//! and a 1366x768 frame is a few MB, which is fine for a debug output.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Display, DisplayError};

pub struct SnapshotDisplay {
    path: PathBuf,
    size: (usize, usize),
    interval: Duration,
    last: Option<Instant>,
    /// What the virtual panel currently is: a powered-off panel is written black.
    powered: bool,
    pub frames_seen: u64,
}

impl SnapshotDisplay {
    pub fn new(path: impl Into<PathBuf>, size: (usize, usize)) -> Self {
        SnapshotDisplay {
            path: path.into(),
            size,
            interval: Duration::from_millis(500),
            last: None,
            powered: true,
            frames_seen: 0,
        }
    }
}

impl Display for SnapshotDisplay {
    fn present(&mut self, frame: &[u8], width: usize, height: usize) -> Result<(), DisplayError> {
        self.frames_seen += 1;
        let due = self.last.map_or(true, |t| t.elapsed() >= self.interval);
        if !due {
            return Ok(());
        }
        self.last = Some(Instant::now());
        if frame.len() < width * height * 4 {
            return Err(DisplayError::Unavailable("short frame".into()));
        }
        let black;
        let data = if self.powered {
            frame
        } else {
            black = vec![0u8; width * height * 4];
            &black
        };
        let png = encode_png_bgra(data, width, height);
        std::fs::write(&self.path, png)
            .map_err(|e| DisplayError::Unavailable(format!("{}: {e}", self.path.display())))
    }

    fn native_size(&self) -> Option<(usize, usize)> {
        Some(self.size)
    }

    fn set_power(&mut self, on: bool) -> bool {
        self.powered = on;
        self.last = None; // write the change immediately
        true
    }
}

fn crc32(data: &[u8], mut crc: u32) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(data);
    let crc = crc32(data, crc32(ty, 0));
    out.extend_from_slice(&crc.to_be_bytes());
}

/// BGRA -> RGB PNG, uncompressed.
pub fn encode_png_bgra(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for y in 0..h {
        raw.push(0); // filter: none
        for px in bgra[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
            raw.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    // zlib: header, stored blocks of <= 65535, adler32.
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        z.push(chunks.peek().is_none() as u8);
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_has_signature_and_valid_crc_for_iend() {
        let png = encode_png_bgra(&[0, 0, 255, 255, 0, 255, 0, 255], 2, 1);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // IEND's CRC is a well-known constant.
        assert_eq!(&png[png.len() - 4..], &[0xAE, 0x42, 0x60, 0x82]);
    }
}
