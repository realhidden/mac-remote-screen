//! Frame sources. The server (Swift) emits these over the wire; the client decodes them.
//!
//! We ship two sources:
//!    * `TestPatternSource` — generates synthetic keyframes locally. Used to validate the
//!        whole client pipeline (framing, decode, display) with no Mac in the loop.
//!    * `RemoteSource` (P1)  — decodes a real on-wire H.264 stream into frames.

pub mod remote;
pub mod test_pattern;
// Used by the library (the benches), not by the mrsd binary.
#[allow(unused_imports)]
pub use remote::RemoteSource;
// Used by the library (the benches), not by the mrsd binary.
#[allow(unused_imports)]
pub use test_pattern::TestPatternSource;

use super::decoder::RgbFrame;

/// A continuous source of decoded frames at a target rate.
pub trait Source {
    /// Pull decoded frames; blocks until the next frame is ready.
    fn next(&mut self) -> Result<Option<RgbFrame>, SourceError>;
    /// Like `next`, but gives up after `wait` with `SourceError::Idle`, so the
    /// caller can repaint the last frame (HUD toggle, stall row) while the
    /// stream is quiet. Sources that never go quiet just block.
    fn next_within(&mut self, _wait: std::time::Duration) -> Result<Option<RgbFrame>, SourceError> {
        self.next()
    }
    fn size(&self) -> (usize, usize);
    fn close(&mut self);
}

#[derive(Debug)]
pub enum SourceError {
    Io(String),
    Decode(super::decoder::DecodeError),
    Closed,
    /// Nothing arrived within the wait given to `next_within`. Not an error.
    Idle,
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::Io(m) => write!(f, "io: {m}"),
            SourceError::Decode(e) => write!(f, "decode: {e}"),
            SourceError::Closed => write!(f, "source closed"),
            SourceError::Idle => write!(f, "no frame yet"),
        }
    }
}

impl std::error::Error for SourceError {}

pub fn now_ms() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u32
}
