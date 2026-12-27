//! SDL2 display backend (dev / testing). Renders a window showing the current frame.

use std::sync::Mutex;

use sdl2::pixels::Color;
use sdl2::video::{Window, WindowContext};
use sdl2::Sdl;

use super::{Display, DisplayError};

pub struct SdlDisplay {
    ctx: Mutex<Option<Context>>,
    size: (usize, usize),
}

struct Context {
    _window: Window,
    surface: sdl2::Surface,
}

impl SdlDisplay {
    pub fn new() -> Result<Self, DisplayError> {
        let size = (1280, 720);
        let sdl = match Sdl::new() {
            Ok(s) => s,
            Err(e) => return Err(DisplayError::Unavailable(e.to_string())),
        };
        let video = match sdl.video() {
            Ok(v) => v,
            Err(e) => return Err(DisplayError::Unavailable(e.to_string())),
        };
        let window = match video
            .window("macRemoteScreen", size.0 as u32, size.1 as u32)
            .position_centered()
            .build()
        {
            Ok(w) => w,
            Err(e) => return Err(DisplayError::Unavailable(e.to_string())),
        };
        let canvas = window
            .canvas()
            .map_err(|e| DisplayError::Unavailable(e.to_string()))?;
        let surface = canvas
            .fill(Color::BLACK)
            .map_err(|e| DisplayError::Unavailable(e.to_string()))?;
        Ok(SdlDisplay {
            ctx: Mutex::new(Some(Context {
                _window: window,
                surface,
            })),
            size,
        })
    }
}

impl Display for SdlDisplay {
    fn present(&mut self, frame: &[u8], width: usize, height: usize) -> Result<(), DisplayError> {
        if frame.len() != width * height * 4 {
            return Err(DisplayError::Unavailable("frame size mismatch".into()));
        }
        let ctx = &mut *self
            .ctx
            .lock()
            .unwrap()
            .ok_or(DisplayError::Unavailable("closed".into()))?;
        let canvas = ctx
            ._window
            .canvas()
            .map_err(|e| DisplayError::Unavailable(e.to_string()))?;
        let mut s = canvas
            .blit_copy(
                0,
                0,
                sdl2::surface::ImageSrc::Raw {
                    format: sdl2::pixels::PixelFormatEnum::RGBA8888,
                    pitch: width * 4,
                    data: frame,
                    width: width as u32,
                    height: height as u32,
                },
            )
            .map_err(|e| DisplayError::Unavailable(e.to_string()))?;
        s.present()
            .map_err(|e| DisplayError::Unavailable(e.to_string()))?;
        Ok(())
    }
}

#[allow(dead_code)]
fn _keep(_c: WindowContext) {}
