//! The present stage, and an honest label for what it measured.
//!
//! On the appliance the present is a blit into the wsdisplay dumb framebuffer:
//! `display/fb.rs` copies row by row, honouring the stride, with no scaling,
//! because the stream is natively sized for the panel. That path cannot run on
//! a workstation - there is no `/dev/ttyE0` and no wsdisplay - and pretending
//! otherwise would produce a number under the same label on a different
//! machine, which is the specific error this tool is built to avoid.
//!
//! So the present stage is a *model*, and it says which model it ran:
//!
//!   * `mem`  - a row-by-row copy honouring a stride, into ordinary memory. The
//!     same shape of work as the fb blit and none of the hardware behaviour.
//!     The only thing this can measure is the cost of moving the bytes, so a
//!     `mem` number is a *lower bound* for the real present, not an estimate
//!     of it.
//!   * `fb`   - the real thing: `/dev/ttyE0`, dumb-fb mode, the same mmap and
//!     ioctls `fbbench.rs` uses. Available only where the device is. Requested
//!     explicitly; never a silent fallback, because a fallback would print a
//!     `mem` number in a table headed "appliance present".
//!
//! The dirty-row variant exists because `fbbench.rs` found the interesting shape
//! is not writing every row: a desktop mostly does not change, and the cost of
//! the present is proportional to the rows that did. `--dirty-pct` writes only
//! the top fraction of each frame, which bounds what a dirty rect could buy.

use super::json::J;
use super::stats::Spread;
use super::stages::{Recorder, Unit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentKind {
    Mem,
    Fb,
}

impl PresentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PresentKind::Mem => "mem",
            PresentKind::Fb => "fb",
        }
    }

    /// What this number is and is not. Printed in the table and carried in the
    /// JSON, because a reader comparing an appliance run to a host run has to
    /// be told that the present stage is not the same measurement on both.
    pub fn caveat(self, dirty_pct: usize) -> String {
        match (self, dirty_pct) {
            (PresentKind::Mem, 0) => "row-copy into RAM honouring a stride. A LOWER BOUND \
                 for the appliance's wsdisplay blit, not an estimate of it: no device, no \
                 MMIO, no write-combining. It measures the cost of moving the bytes only."
                .into(),
            (PresentKind::Mem, d) => format!(
                "row-copy into RAM honouring a stride, only the top {d}% of rows written. A \
                 LOWER BOUND for the appliance's wsdisplay blit, and an upper bound on what \
                 dirty rows could save."
            ),
            (PresentKind::Fb, 0) => "the real wsdisplay dumb-framebuffer blit on this machine.".into(),
            (PresentKind::Fb, d) => {
                format!("the real wsdisplay dumb-framebuffer blit, {d}% of rows written.")
            }
        }
    }
}

// ─── fb: the appliance's actual device ────────────────────────────────────────

#[cfg(target_os = "netbsd")]
mod fbio {
    //! The device path, declared here rather than pulled from `display/fb.rs`.
    //!
    //! `display/fb.rs` is `#[cfg]`-gated to NetBSD and Linux and is not part of
    //! the library target, so a host build of this benchmark cannot call it. The
    //! ioctls and the mapping are re-declared, from the same wsdisplay
    //! constants, in the same order `fbbench.rs` uses.

    unsafe extern "C" {
        pub fn open(path: *const i8, flags: i32, ...) -> i32;
        pub fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        pub fn mmap(
            addr: *mut u8,
            len: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut u8;
        pub fn munmap(addr: *mut u8, len: usize) -> i32;
        pub fn close(fd: i32) -> i32;
    }

    pub const O_RDWR: i32 = 2;
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const MAP_SHARED: i32 = 1;
    pub const WSDISPLAYIO_SMODE: std::ffi::c_ulong = 0x8004_574c;
    pub const WSDISPLAYIO_GET_FBINFO: std::ffi::c_ulong = 0xc048_5768;
    pub const MODE_EMUL: u32 = 0;
    pub const MODE_DUMBFB: u32 = 2;

    /// Put the console back in text mode and close. Every exit after SMODE
    /// goes through here, so a failed run does not leave a dead console.
    pub unsafe fn restore(fd: i32) {
        let mode = MODE_EMUL;
        unsafe {
            ioctl(fd, WSDISPLAYIO_SMODE, &mode);
            close(fd);
        }
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct FbInfo {
        pub fb_size: u64,
        pub fb_offset: u64,
        pub width: u32,
        pub height: u32,
        pub stride: u32,
        pub bits_per_pixel: u32,
        pub pixel_type: u32,
        pub red_offset: u32,
        pub red_size: u32,
        pub green_offset: u32,
        pub green_size: u32,
        pub blue_offset: u32,
        pub blue_size: u32,
        pub alpha_offset: u32,
        pub alpha_size: u32,
        pub flags: u32,
    }
}

/// A destination to blit into. Owns whichever of the two it is.
///
/// `Send` because it is handed to the render thread exactly once, before that
/// thread exists, and is not shared afterwards: the framebuffer case holds an
/// mmap and an fd, and a raw pointer is not `Send` by default. The render thread
/// is the only other user of the mapping, so exclusivity is what `Send` has to
/// mean here and it holds. Declared rather than smuggled, because on a host
/// build the field is `cfg`'d out and the compiler would not tell anyone the
/// appliance build needs this.
unsafe impl Send for Present {}

/// A destination to blit into. Owns whichever of the two it is.
pub struct Present {
    kind: PresentKind,
    /// For `mem`: the destination, allocated once and reused, so the present
    /// does not measure the allocator - that is the previous stage's job.
    #[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
    ram: Vec<u8>,
    w: usize,
    h: usize,
    stride: usize,
    #[cfg(target_os = "netbsd")]
    fb: Option<FbHandle>,
}

#[cfg(target_os = "netbsd")]
struct FbHandle {
    ptr: *mut u8,
    len: usize,
    #[allow(dead_code)]
    fd: i32,
}

#[cfg(target_os = "netbsd")]
impl Drop for FbHandle {
    fn drop(&mut self) {
        unsafe {
            fbio::munmap(self.ptr, self.len);
            fbio::restore(self.fd);
        }
    }
}

impl Present {
    pub fn open(kind: PresentKind) -> Result<Present, String> {
        match kind {
            PresentKind::Mem => Ok(Present { kind, ram: Vec::new(), w: 0, h: 0, stride: 0, #[cfg(target_os = "netbsd")] fb: None }),
            PresentKind::Fb => Self::open_fb(),
        }
    }

    #[cfg(target_os = "netbsd")]
    fn open_fb() -> Result<Present, String> {
        use std::ffi::CString;
        let path = CString::new("/dev/ttyE0").unwrap();
        let fd = unsafe { fbio::open(path.as_ptr(), fbio::O_RDWR) };
        if fd < 0 {
            return Err(format!(
                "cannot open /dev/ttyE0: {}. This tool will not fall back to a RAM model \
                 here - a substituted destination prints a cheaper number under the wrong \
                 label. Use --present mem if a RAM lower bound is what you wanted.",
                std::io::Error::last_os_error()
            ));
        }
        let mode = fbio::MODE_DUMBFB;
        if unsafe { fbio::ioctl(fd, fbio::WSDISPLAYIO_SMODE, &mode) } < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { fbio::close(fd) };
            return Err(format!("WSDISPLAYIO_SMODE failed: {e}"));
        }
        let mut info = fbio::FbInfo::default();
        if unsafe { fbio::ioctl(fd, fbio::WSDISPLAYIO_GET_FBINFO, &mut info) } < 0 {
            let e = std::io::Error::last_os_error();
            unsafe { fbio::restore(fd) };
            return Err(format!("WSDISPLAYIO_GET_FBINFO failed: {e}"));
        }
        // Map the framebuffer itself, at its offset in the device, as
        // display/fb.rs does: `[base, base + fb_size)` is then exactly the
        // mapping, and `munmap` gets the page-aligned pointer mmap returned.
        let len = info.fb_size as usize;
        let ptr = unsafe {
            fbio::mmap(
                std::ptr::null_mut(),
                len,
                fbio::PROT_READ | fbio::PROT_WRITE,
                fbio::MAP_SHARED,
                fd,
                info.fb_offset as i64,
            )
        };
        if ptr as isize == -1 {
            let e = std::io::Error::last_os_error();
            unsafe { fbio::restore(fd) };
            return Err(format!("mmap failed: {e}"));
        }
        let base = ptr;
        log::info!(
            "framebuffer {}x{}x{} stride={} size={} offset={}",
            info.width, info.height, info.bits_per_pixel, info.stride, info.fb_size, info.fb_offset
        );
        Ok(Present {
            kind: PresentKind::Fb,
            ram: Vec::new(),
            w: info.width as usize,
            h: info.height as usize,
            stride: info.stride as usize,
            fb: Some(FbHandle { ptr: base, len, fd }),
        })
    }

    #[cfg(not(target_os = "netbsd"))]
    fn open_fb() -> Result<Present, String> {
        Err("--present fb needs /dev/ttyE0 and this build is neither NetBSD nor Linux, so \
             the device cannot exist here. Use --present mem and read that stage's caveat: a \
             mem number is a lower bound for the appliance, not its present cost."
            .into())
    }

    #[allow(dead_code)]
    pub fn kind(&self) -> PresentKind {
        self.kind
    }

    /// Size the destination to a frame. A `mem` target takes the frame's
    /// geometry; an `fb` target already has the device's, and a mismatch is a
    /// real finding worth saying out loud rather than a warning to scroll past.
    pub fn fit(&mut self, w: usize, h: usize) {
        if self.kind == PresentKind::Mem {
            self.w = w;
            self.h = h;
            // A stride wider than the row, so the row loop is not a special
            // case and the same code shape runs on both destinations.
            self.stride = w * 4 + 64;
            let need = self.stride * h + 64;
            if self.ram.len() < need {
                self.ram = vec![0u8; need];
            }
        } else if (self.w, self.h) != (w, h) {
            log::warn!(
                "frame is {w}x{h} but the framebuffer is {}x{}: this blit is wrong and the \
                 number is not comparable with an appliance run",
                self.w, self.h
            );
        }
    }

    /// The blit: row by row, honouring the stride. The shape `display/fb.rs`
    /// uses, and the reason the present is not a flat `memcpy`.
    pub fn blit(&mut self, frame: &[u8], w: usize, h: usize, dirty_pct: usize) -> f64 {
        let rows = if dirty_pct == 0 { h } else { (h * dirty_pct) / 100 };
        let row_bytes = w * 4;
        let stride = self.stride;
        let t = std::time::Instant::now();
        match self.kind {
            PresentKind::Mem => {
                let dst = &mut self.ram;
                for y in 0..rows.min(h) {
                    let s = y * row_bytes;
                    let d = y * stride;
                    if s + row_bytes <= frame.len() && d + row_bytes <= dst.len() {
                        dst[d..d + row_bytes].copy_from_slice(&frame[s..s + row_bytes]);
                    }
                }
            }
            PresentKind::Fb => {
                #[cfg(target_os = "netbsd")]
                if let Some(f) = self.fb.as_mut() {
                    let dst = unsafe { std::slice::from_raw_parts_mut(f.ptr, f.len) };
                    for y in 0..rows.min(h) {
                        let s = y * row_bytes;
                        let d = y * stride;
                        if s + row_bytes <= frame.len() && d + row_bytes <= dst.len() {
                            dst[d..d + row_bytes].copy_from_slice(&frame[s..s + row_bytes]);
                        }
                    }
                }
            }
        }
        t.elapsed().as_secs_f64() * 1000.0
    }

    /// One present, recorded as the `present` stage.
    pub fn present(&mut self, rec: &mut Recorder, frame: &[u8], w: usize, h: usize, dirty_pct: usize) {
        rec.stage("present", Unit::PerFrame, &self.kind.caveat(dirty_pct));
        let ms = self.blit(frame, w, h, dirty_pct);
        rec.record("present", ms);
    }

    pub fn to_json(&self, dirty_pct: usize) -> J {
        J::obj(vec![
            ("kind", J::s(self.kind.as_str())),
            ("destination", J::s(format!("{}x{} stride {}", self.w, self.h, self.stride))),
            ("dirty_pct", J::Int(dirty_pct as i64)),
            ("caveat", J::s(self.kind.caveat(dirty_pct))),
        ])
    }
}

#[allow(dead_code)]
pub fn present_stats(rec: &Recorder, trim: f64) -> Option<Spread> {
    rec.spread("present", trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mem_model_says_it_is_a_lower_bound() {
        // A reader who sees only the caveat must not be able to take it for an
        // appliance measurement.
        let c = PresentKind::Mem.caveat(0);
        assert!(c.contains("LOWER BOUND"), "{c}");
        assert!(!PresentKind::Fb.caveat(0).contains("LOWER BOUND"));
    }

    #[test]
    fn fb_is_refused_rather_than_substituted_off_the_appliance() {
        if !(cfg!(target_os = "netbsd")) {
            let e = Present::open(PresentKind::Fb).err().expect("must refuse on a host");
            assert!(e.contains("--present mem"), "{e}");
        }
    }

    #[test]
    fn the_blit_moves_the_bytes_it_was_given() {
        let mut p = Present::open(PresentKind::Mem).unwrap();
        let (w, h) = (8usize, 4usize);
        p.fit(w, h);
        let frame: Vec<u8> = (0..w * h * 4).map(|i| (i % 256) as u8).collect();
        p.blit(&frame, w, h, 0);
        for y in 0..h {
            let got = &p.ram[y * p.stride..y * p.stride + w * 4];
            assert_eq!(got, &frame[y * w * 4..(y + 1) * w * 4], "row {y}");
        }
    }

    #[test]
    fn dirty_pct_writes_only_that_fraction_of_rows() {
        let (w, h) = (8usize, 100usize);
        let frame = vec![1u8; w * h * 4];
        let mut p = Present::open(PresentKind::Mem).unwrap();
        p.fit(w, h);
        for pct in [0usize, 25, 50] {
            p.ram.iter_mut().for_each(|b| *b = 0);
            p.blit(&frame, w, h, pct);
            let rows = if pct == 0 { h } else { h * pct / 100 };
            for y in 0..h {
                assert_eq!(p.ram[y * p.stride], u8::from(y < rows), "pct={pct} row={y}");
            }
        }
    }

    #[test]
    fn the_destination_is_reused_not_reallocated_per_frame() {
        // If the present allocated its own target it would be measuring the
        // allocator, which is the previous stage's job.
        let mut p = Present::open(PresentKind::Mem).unwrap();
        p.fit(16, 16);
        let cap = p.ram.capacity();
        let frame = vec![0u8; 16 * 16 * 4];
        p.blit(&frame, 16, 16, 0);
        p.blit(&frame, 16, 16, 0);
        assert_eq!(p.ram.capacity(), cap);
    }
}
