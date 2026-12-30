//! Display backends for the client. A `Display` renders an RGB888 frame.
//!
//! Backends are swappable so the same client binary can render to the NetBSD framebuffer
//! (real target), an SDL window (dev/testing), or nothing (CI smoke test).

// Also under test, where it runs on plain memory.
#[cfg(any(target_os = "netbsd", test))]
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
pub mod fb;
#[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
pub mod flip;
#[cfg(has_avcodec)]
pub mod direct;
#[cfg(has_avcodec)]
pub mod nv;
pub mod hotkey;
pub mod hud;
pub mod keys;
pub mod metrics;
pub mod null;
pub mod single_instance;
pub mod snapshot;
#[cfg(feature = "sdl")]
pub mod sdl;

pub trait Display {
    /// Present an RGB888 (32bpp, XRGB) frame. `width`/`height` are the frame geometry;
    /// implementors may resize/reallocate their surface to match.
    fn present(&mut self, frame: &[u8], width: usize, height: usize) -> Result<(), DisplayError>;

    /// `present`, when only rows `y` for which `changed(y)` can differ from the frame presented
    /// last. A hint: a backend may redraw everything.
    fn present_changed(&mut self, frame: &[u8], width: usize, height: usize,
                       _changed: &dyn Fn(usize) -> bool) -> Result<(), DisplayError> {
        self.present(frame, width, height)
    }

    /// Show a decoder's picture over the whole panel (only while `decoder::OVERLAY` is set). `layer`
    /// is what lies over it, panel-sized, where it can have changed: only its first rows, that many.
    /// The next `present` takes the picture off again.
    fn present_picture(&mut self, _picture: &crate::decoder::Picture, _layer: Option<(&[u8], usize)>)
                       -> Result<(), DisplayError> {
        Err(DisplayError::Unavailable("no video overlay".into()))
    }

    /// The panel's own pixel size, when the backend has one. The standby screen
    /// draws at exactly this size so nothing is ever scaled.
    fn native_size(&self) -> Option<(usize, usize)> {
        None
    }

    /// Wait until the last present is on the panel, if this backend waits for the panel at all.
    /// Called before picking the next frame, so that the freshest one is picked.
    fn settle(&mut self) {}

    /// Turn the panel's video output on or off (DPMS). Returns whether the
    /// backend could do it; callers fall back to presenting black.
    fn set_power(&mut self, _on: bool) -> bool {
        false
    }
}

#[derive(Debug)]
pub enum DisplayError {
    /// Backend could not be initialized or the surface is unavailable.
    Unavailable(String),
}

impl std::fmt::Display for DisplayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DisplayError::Unavailable(m) => write!(f, "display unavailable: {m}"),
        }
    }
}

impl std::error::Error for DisplayError {}
