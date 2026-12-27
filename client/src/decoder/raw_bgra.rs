//! Raw BGRA passthrough decoder for P0 e2e testing.
//!
//! The server sends raw BGRA pixel buffers as frame payloads. This "decoder" just
//! validates the size and hands it straight through as an RgbFrame. No codec involved.

use super::{DecodeError, Decoder, RgbFrame};

pub struct RawBgraDecoder {
    width: usize,
    height: usize,
}

impl RawBgraDecoder {
    pub fn new(width: usize, height: usize) -> Self {
        RawBgraDecoder { width, height }
    }
}

impl Decoder for RawBgraDecoder {
    fn decode(&mut self, nal: &[u8], _keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        let expected = self.width * self.height * 4;
        if nal.len() < expected {
            return Err(DecodeError::Short);
        }
        Ok(Some(RgbFrame {
            data: nal[..expected].to_vec(),
            width: self.width,
            height: self.height,
            rows: None, picture: None,
        }))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {}
}
