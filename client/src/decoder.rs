//! H.264 decoding.
//!
//! `Decoder` is the swappable seam. Two backends:
//!    * `AnnexBDecoder`  — real H.264 (openh264), the production path (P1).
//!    * `TestPattern`    — a synthetic decoder that renders a scrolling gradient. This lets
//!        us exercise the *entire* pipeline (TCP transport, frame framing, decode dispatch,
//!        display present) without a codec yet.

pub mod annexb;
pub mod raw_bgra;
pub mod test_pattern;
pub mod yuv;
#[cfg(has_avcodec)]
pub mod avcodec;
#[cfg(any(has_avcodec, test))]
pub mod beam;
#[cfg(all(feature = "edge264", has_edge264))]
pub mod edge264;
// Used by the library (the benches), not by the mrsd binary.
#[allow(unused_imports)]
pub use annexb::AnnexBDecoder;
#[cfg(all(feature = "edge264", has_edge264))]
pub use edge264::Edge264Decoder;
// Used by the library (the benches), not by the mrsd binary.
#[allow(unused_imports)]
pub use raw_bgra::RawBgraDecoder;
pub use test_pattern::TestPatternDecoder;

/// `MRS_ROOM` in client/native/ppc.h.
pub const ROOM: usize = 256 * 1024;

/// Decode a stream of H.264 Annex-B NAL units into RGB888 frames.
pub trait Decoder: Send {
    /// Feed encoded NAL units. `keyframe` marks an IDR. Returns an RGB8888 frame
    /// (`width*height*4` bytes) if a complete picture is available, else `Ok(None)`.
    fn decode(&mut self, nal: &[u8], keyframe: bool) -> Result<Option<RgbFrame>, DecodeError>;
    /// The same with what lies behind them in memory, for a decoder that reads a little past the end:
    /// with `ROOM` bytes there it need not make a copy.
    fn decode_in(&mut self, buf: &[u8], nal: std::ops::Range<usize>, keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        self.decode(&buf[nal], keyframe)
    }
    fn size(&self) -> (usize, usize);
    fn close(&mut self);
}

/// A decoded frame: 32bpp RGB8888 (R,G,B,A), `width * height * 4` bytes.
#[derive(Debug, Clone)]
pub struct RgbFrame {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// What changed when, if the decoder tracks it (`yuv::Converter`).
    pub rows: Option<Rows>,
    /// The decoder's own picture instead of pixels: `data` is empty. Only while `OVERLAY` is set.
    pub picture: Option<std::sync::Arc<Picture>>,
}

/// The display takes `Picture`s: its hardware converts and scales them.
pub static OVERLAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Only of this size (width << 16 | height), where it cannot scale them. 0: any.
pub static OVERLAY_SIZE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A decoded 4:2:0 picture still in the decoder's memory.
#[allow(dead_code)] // built by the libavcodec backend only
pub struct Picture {
    pub y: *const u8,
    pub cb: *const u8,
    pub cr: *const u8,
    pub stride_y: usize,
    pub stride_c: usize,
    pub w: usize,
    pub h: usize,
    pub stream: u64,
    pub seq: u32,
    /// As `Rows::changed_at`, for each macroblock.
    pub changed_at: Vec<u32>,
    pub owner: *mut std::ffi::c_void,
    pub free: fn(*mut std::ffi::c_void),
}

// SAFETY: the planes are only read, and `owner` keeps them until the last holder drops this.
unsafe impl Send for Picture {}
unsafe impl Sync for Picture {}

impl Picture {
    /// Whether the display takes one of this size: the overlay buffers of client/native/nv.c, or `OVERLAY_SIZE`.
    #[allow(dead_code)]
    pub fn fits_overlay(w: usize, h: usize) -> bool {
        let only = OVERLAY_SIZE.load(std::sync::atomic::Ordering::Relaxed) as usize;
        w <= 1920 && w.div_ceil(16) * h.div_ceil(16) * 512 <= 0x3a0000 && (only == 0 || only == (w << 16 | h))
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        (self.free)(self.owner);
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{} #{})", self.w, self.h, self.seq)
    }
}

/// Which rows of a frame differ from earlier frames of the same stream.
///
/// `changed_at[y / 2]` is the frame (`seq`) in which that pair of rows last changed. So whoever
/// holds frame `n` - a recycled buffer, the framebuffer - is behind only on pairs above `n`,
/// however many frames were skipped in between.
#[derive(Debug, Clone)]
pub struct Rows {
    pub stream: u64,
    pub seq: u32,
    pub changed_at: Vec<u32>,
}

impl RgbFrame {
    pub fn new(data: Vec<u8>, width: usize, height: usize) -> Self {
        RgbFrame { data, width, height, rows: None, picture: None }
    }

    /// The pixel buffer as a slice (32bpp).
    pub fn as_rgb(&self) -> &[u8] {
        &self.data[..]
    }
}

/// Recycled frame buffers.
///
/// Every decoded picture used to be a fresh `vec![0; w*h*4]` - 4.2 MB at
/// 1366x768. An allocation that size is an mmap of new pages on NetBSD, so each
/// frame paid ~1,000 page faults and a kernel zero-fill before the converter
/// wrote a byte, and a munmap when the display dropped it. The render loop hands
/// frames back here instead, and the decoder takes one out - still holding its old picture, of
/// which only the rows changed since then need converting again.
pub mod pool {
    use super::RgbFrame;
    use std::sync::Mutex;

    static FREE: Mutex<Vec<RgbFrame>> = Mutex::new(Vec::new());
    /// In flight at once: one being converted, one in the handoff slot, one on
    /// screen, one spare.
    const KEEP: usize = 4;

    /// A `w` x `h` buffer: the newest free frame of `stream` if there is one, else one without
    /// `rows` whose contents are unspecified.
    pub fn take(w: usize, h: usize, stream: u64) -> RgbFrame {
        let len = w * h * 4;
        let mut free = FREE.lock().unwrap_or_else(|p| p.into_inner());
        let newest = free
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.rows.as_ref().filter(|r| r.stream == stream).map(|r| (r.seq, i)))
            .max();
        if let Some((_, i)) = newest {
            return free.swap_remove(i);
        }
        while let Some(f) = free.pop() {
            if f.data.capacity() >= len {
                let mut data = f.data;
                data.resize(len, 0);
                return RgbFrame::new(data, w, h);
            }
        }
        drop(free);
        RgbFrame::new(vec![0u8; len], w, h)
    }

    pub fn give(f: RgbFrame) {
        if f.picture.is_some() {
            return; // no buffer in it
        }
        let mut free = FREE.lock().unwrap_or_else(|p| p.into_inner());
        if free.len() < KEEP {
            free.push(f);
        }
    }
}

/// Split an Annex-B buffer into NAL units, each without its start code (what
/// `edge264_decode_NAL` takes: one NAL at a time, not an access unit).
#[allow(dead_code)] // only the edge264 backend needs it
pub(crate) fn split_nals(buf: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::with_capacity(8);
    let mut body: Option<usize> = None;
    let mut i = 0;
    while i + 3 <= buf.len() {
        // A byte above 1 rules out a start code at i, i+1 and i+2, which is nearly every step.
        if buf[i + 2] > 1 {
            i += 3;
        } else if buf[i..i + 3] == [0, 0, 1] {
            if let Some(b) = body {
                // The four-byte form's extra zero belongs to the start code.
                let end = if i > b && buf[i - 1] == 0 { i - 1 } else { i };
                if end > b {
                    out.push(&buf[b..end]);
                }
            }
            i += 3;
            body = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(b) = body.filter(|&b| b < buf.len()) {
        out.push(&buf[b..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::split_nals;

    #[test]
    fn nals_split_on_both_start_code_forms() {
        assert!(split_nals(&[1, 2, 3, 4]).is_empty());
        assert_eq!(split_nals(&[0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1, 0, 2]),
                   [&[0x67, 9][..], &[0x68], &[0x65, 1, 0, 2]]);
        // Back to back start codes, and one at the very end, are not units.
        assert_eq!(split_nals(&[0, 0, 1, 0, 0, 1, 5, 0, 0, 1]), [&[5][..]]);
    }
}

#[derive(Debug)]
pub enum DecodeError {
    Unsupported(&'static str),
    Short,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Unsupported(m) => write!(f, "unsupported: {m}"),
            DecodeError::Short => write!(f, "short input"),
        }
    }
}

impl std::error::Error for DecodeError {}
