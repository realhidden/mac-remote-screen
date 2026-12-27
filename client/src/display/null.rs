//! Null display: accepts and discards frames. Used for CI/smoke tests and as the
//! default on backends without a framebuffer.

use super::{Display, DisplayError};

#[derive(Default)]
pub struct NullDisplay {
    /// Frames observed (useful for tests / `--dump`).
    pub frames_seen: u64,
}

impl NullDisplay {
    pub fn new() -> Self {
        Default::default()
    }
}

impl Display for NullDisplay {
    fn present(
        &mut self,
        _frame: &[u8],
        _width: usize,
        _height: usize,
    ) -> Result<(), DisplayError> {
        self.frames_seen += 1;
        Ok(())
    }
}
