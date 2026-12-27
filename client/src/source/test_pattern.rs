//! Local synthetic frame generator: real decode at a fixed rate, no Mac required.
//!
//! Produces `RgbFrame`s straight from the test-pattern decoder. This validates the whole
//! client pipeline (decoder -> render) with no real feed, so the image can be proven end to
//! end. The framing/transport layer is exercised separately by `RemoteSource`.

use super::{Source, SourceError};
use crate::decoder::Decoder;

pub struct TestPatternSource {
    decoder: crate::decoder::TestPatternDecoder,
    fps: u64,
    w: usize,
    h: usize,
    keyframe_every: u64,
    idx: u64,
}

impl TestPatternSource {
    pub fn new(w: usize, h: usize, fps: u64, keyframe_every: u64) -> Self {
        TestPatternSource {
            decoder: crate::decoder::TestPatternDecoder::new(w, h),
            fps: fps.max(1),
            w,
            h,
            keyframe_every: keyframe_every.max(1),
            idx: 0,
        }
    }
}

impl Default for TestPatternSource {
    fn default() -> Self {
        Self::new(1280, 720, 30, 30)
    }
}

impl Source for TestPatternSource {
    fn next(&mut self) -> Result<Option<crate::decoder::RgbFrame>, SourceError> {
        std::thread::sleep(std::time::Duration::from_millis(1000 / self.fps));
        self.idx += 1;
        let key = self.idx % self.keyframe_every == 1;
        let frame = self
            .decoder
            .decode(b"\x00\x00\x00\x01", key)
            .map_err(SourceError::Decode)?;
        Ok(frame)
    }

    fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    fn close(&mut self) {
        self.decoder.close();
    }
}
