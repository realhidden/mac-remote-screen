//! Test-pattern decoder. Produces a scrolling gradient so the pipeline can be proven
//! end-to-end without a real codec. Not used on the wire as a real feed.

use super::{DecodeError, Decoder, RgbFrame};

pub struct TestPatternDecoder {
    width: usize,
    height: usize,
    frame: u64,
}

impl TestPatternDecoder {
    pub fn new(width: usize, height: usize) -> Self {
        TestPatternDecoder {
            width,
            height,
            frame: 0,
        }
    }
}

impl Decoder for TestPatternDecoder {
    fn decode(&mut self, _nal: &[u8], _keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        let w = self.width;
        let h = self.height;
        // 0xAABBGGRR little-endian layout.
        let mut data = vec![0u8; w * h * 4];
        let f = self.frame as f32;
        for y in 0..h {
            for x in 0..w {
                let r = ((x as f32 / w as f32 + f * 0.01).fract() * 255.0) as u32 & 255;
                let g = ((y as f32 / h as f32 + f * 0.013).fract() * 255.0) as u32 & 255;
                let b = (((x + y) as f32 / (w as f32 + h as f32) + f * 0.007).fract() * 255.0)
                    as u32
                    & 255;
                let o = (y * w + x) * 4;
                data[o + 0] = r as u8;
                data[o + 1] = g as u8;
                data[o + 2] = b as u8;
                data[o + 3] = 255;
            }
        }
        self.frame += 1;
        Ok(Some(RgbFrame {
            data,
            width: w,
            height: h,
            rows: None, picture: None,
        }))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {}
}
