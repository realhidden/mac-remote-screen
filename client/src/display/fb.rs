//! Native framebuffer display backend.
//!
//! NetBSD exposes `genfb(4)` through wsdisplay, so it is opened through
//! `/dev/ttyE0`, switched to dumb-framebuffer mode, and queried for its geometry
//! before it can be mapped.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::{Display, DisplayError};
use crate::decoder::yuv::rows_equal;

pub fn default_path() -> &'static Path {
    Path::new("/dev/ttyE0")
}

pub struct FramebufferDisplay {
    fd: i32,
    ptr: *mut u8,
    size: usize,
    width: usize,
    height: usize,
    stride: usize,
    pixel_format: PixelFormat,
    base_offset: usize,
    /// Where presents draw: the visible framebuffer alone, or the two buffers `flip` swaps.
    pages: Vec<*mut u8>,
    page_stride: usize,
    /// The page to draw into next.
    back: usize,
    /// Per page, the source rows that changed since it was drawn.
    stale: Vec<Vec<bool>>,
    /// A drawn page that could not be shown (the panel was off).
    unshown: bool,
    #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
    flip: Option<super::flip::Flipper>,
    #[cfg(has_avcodec)]
    nv: Option<super::nv::Nv>,
    #[cfg(has_avcodec)]
    direct: Option<super::direct::Direct>,
    /// Previous frame, kept only to find what changed.
    ///
    /// This is the cost side of the win. At 1366x768x4 that is 4.2 MB of
    /// process memory, and the comparison itself reads both buffers every
    /// frame. What it buys is not writing the unchanged ~95% of the screen,
    /// and the comparison is a sequential read of RAM while the write it
    /// replaces is a strided write into a framebuffer device that is
    /// noticeably slower. fbbench case 5 measures the shape at 25% changed.
    prev: Vec<u8>,
    /// Size of the frame in `prev`; a different one makes every row dirty.
    prev_dims: (usize, usize),
    /// One scaled output row (present_scaled).
    scaled: Vec<u8>,
    /// How many bytes were actually written last frame, for the log.
    last_written: usize,
}

impl FramebufferDisplay {
    #[cfg(target_os = "netbsd")]
    pub fn open(path: &Path) -> Result<Self, DisplayError> {
        let fd = sys_open(path)
            .map_err(|e| DisplayError::Unavailable(format!("open {} -> {e}", path.display())))?;

        Self::open_netbsd(fd, path)
    }

    #[cfg(target_os = "netbsd")]
    fn open_netbsd(fd: i32, path: &Path) -> Result<Self, DisplayError> {
        let mut extended = WsdisplayIoFbInfo::default();
        if ioctl(fd, WSDISPLAYIO_GET_FBINFO, &mut extended).is_ok() {
            log::info!(
                "[MRS 20] wsdisplay fb: {}x{}x{} stride={} size={} offset={} type={} r={}:{} g={}:{} b={}:{} a={}:{}",
                extended.width,
                extended.height,
                extended.bits_per_pixel,
                extended.stride,
                extended.fb_size,
                extended.fb_offset,
                extended.pixel_type,
                extended.red_offset,
                extended.red_size,
                extended.green_offset,
                extended.green_size,
                extended.blue_offset,
                extended.blue_size,
                extended.alpha_offset,
                extended.alpha_size
            );
            // 8 bpp colour-indexed: gffb (the GeForce2 MX of the iMac G4) runs at the depth Open
            // Firmware left and has only rasops8, so there is no 32-bit mode to ask for. Draw
            // through a 3-3-2 palette instead (PixelFormat::rgb332).
            let indexed = extended.bits_per_pixel == 8 && extended.pixel_type == WSFB_CI;
            let bytes = if indexed { 1 } else { 4 };
            if !(extended.bits_per_pixel == 32 || indexed)
                || extended.width == 0
                || extended.height == 0
                || extended.stride < extended.width.saturating_mul(bytes)
            {
                close_fd(fd);
                return Err(DisplayError::Unavailable(format!(
                    "unsupported wsdisplay framebuffer {}x{}x{} stride {}",
                    extended.width, extended.height, extended.bits_per_pixel, extended.stride
                )));
            }

            let pixel_format = if indexed {
                PixelFormat::rgb332()
            } else {
                PixelFormat::from_fbinfo(&extended).map_err(|error| {
                    close_fd(fd);
                    error
                })?
            };
            let visible_size = (extended.stride as usize)
                .checked_mul(extended.height as usize)
                .ok_or_else(|| {
                    close_fd(fd);
                    DisplayError::Unavailable("wsdisplay framebuffer dimensions overflow".into())
                })?;
            if visible_size > extended.fb_size as usize {
                close_fd(fd);
                return Err(DisplayError::Unavailable(format!(
                    "wsdisplay framebuffer is too small: {} bytes for {} visible bytes",
                    extended.fb_size, visible_size
                )));
            }

            log::info!("[MRS 21] switching wsdisplay to graphics mode");
            set_graphics_mode(fd)?;
            if indexed {
                // Leaving graphics mode (Drop) puts the console's own palette back.
                load_rgb332_palette(fd);
                log::info!("[MRS 21] 8 bpp framebuffer: 3-3-2 palette, ordered dithering");
            }
            let size = extended.fb_size as usize;
            let ptr = map_framebuffer_at(fd, size, extended.fb_offset as i64, path)?;
            log::info!("[MRS 22] physical framebuffer mapped successfully");
            arm_exit_cleanup(fd, ptr, size);
            let mut display = Self {
                fd,
                ptr,
                size,
                width: extended.width as usize,
                height: extended.height as usize,
                stride: extended.stride as usize,
                pixel_format,
                base_offset: 0,
                pages: vec![ptr],
                page_stride: extended.stride as usize,
                back: 0,
                stale: vec![Vec::new()],
                unshown: false,
                #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
                flip: None,
                #[cfg(has_avcodec)]
                nv: None,
                #[cfg(has_avcodec)]
                direct: None,
                prev: Vec::new(),
                prev_dims: (0, 0),
                scaled: Vec::new(),
                last_written: 0,
            };
            #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
            display.start_flipping();
            #[cfg(has_avcodec)]
            if indexed {
                display.true_colour();
            } else if display.pixel_format.native_xrgb() && !crate::decoder::avcodec::altivec() {
                let (w, h, used) = (display.width, display.height, extended.fb_offset as usize % (1 << 23) + size);
                let direct = in_driver(|| super::direct::Direct::new(w, h, used));
                log::info!("[MRS 22] pictures go straight to {}, {}x{h}", direct.path(), direct.w);
                display.width = direct.w;
                display.direct = Some(direct);
            }
            return Ok(display);
        }

        // Older drivers may not implement GET_FBINFO. Keep the legacy path,
        // whose de facto 32-bit layout is B8G8R8X8 at mmap offset zero.
        log::info!("[MRS 20] GET_FBINFO unavailable; using legacy framebuffer query");
        let mut info = WsdisplayFbInfo::default();
        ioctl(fd, WSDISPLAYIO_GINFO, &mut info).map_err(|e| {
            close_fd(fd);
            DisplayError::Unavailable(format!("WSDISPLAYIO_GINFO on {} -> {e}", path.display()))
        })?;

        if info.depth != 32 || info.width == 0 || info.height == 0 {
            close_fd(fd);
            return Err(DisplayError::Unavailable(format!(
                "unsupported wsdisplay geometry {}x{}x{}",
                info.width, info.height, info.depth
            )));
        }

        let mut stride: u32 = 0;
        ioctl(fd, WSDISPLAYIO_LINEBYTES, &mut stride).map_err(|e| {
            close_fd(fd);
            DisplayError::Unavailable(format!("WSDISPLAYIO_LINEBYTES -> {e}"))
        })?;

        log::info!("[MRS 21] switching legacy wsdisplay to graphics mode");
        set_graphics_mode(fd)?;

        let size = stride as usize * info.height as usize;
        let ptr = map_framebuffer(fd, size, path)?;
        log::info!("[MRS 22] legacy framebuffer mapped successfully");
        arm_exit_cleanup(fd, ptr, size);
        Ok(Self {
            fd,
            ptr,
            size,
            width: info.width as usize,
            height: info.height as usize,
            stride: stride as usize,
            pixel_format: PixelFormat::bgra8888(),
            base_offset: 0,
            pages: vec![ptr],
            page_stride: stride as usize,
            back: 0,
            stale: vec![Vec::new()],
            unshown: false,
            #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
            flip: None,
            #[cfg(has_avcodec)]
            nv: None,
            #[cfg(has_avcodec)]
            direct: None,
            prev: Vec::new(),
            prev_dims: (0, 0),
            scaled: Vec::new(),
            last_written: 0,
        })
    }

    /// The iMac G4: 32 bits and the video overlay instead of the 256 colours above.
    #[cfg(has_avcodec)]
    fn true_colour(&mut self) {
        let Some(nv) = in_driver(|| super::nv::Nv::open(self.fd, self.width, self.height, self.stride)) else { return };
        self.pages = vec![nv.page];
        self.page_stride = self.width * 4;
        self.pixel_format = PixelFormat { direct_bgra: true, le_words: true, ..PixelFormat::bgra8888() };
        self.nv = Some(nv);
        crate::decoder::OVERLAY.store(true, std::sync::atomic::Ordering::Relaxed);
        log::info!("[MRS 22] GeForce2 MX: 32 bits, video in the overlay");
    }

    /// Draw into two buffers and swap them at the refresh, where the driver can. `MRS_FLIP=0`: no.
    #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
    fn start_flipping(&mut self) {
        if !self.pixel_format.direct_bgra || std::env::var("MRS_FLIP").is_ok_and(|v| v == "0") {
            return;
        }
        match in_driver(|| super::flip::Flipper::open(self.width, self.height)) {
            Ok(f) => {
                self.pages = vec![f.page(0), f.page(1)];
                self.page_stride = f.stride;
                self.stale = vec![Vec::new(); 2];
                self.flip = Some(f);
                log::info!("[MRS 22] two buffers, swapped at the panel's refresh");
            }
            Err(e) => log::info!("[MRS 22] no buffer swap ({e}); copying into the visible framebuffer"),
        }
    }

    /// Back to copying into the visible framebuffer, for good.
    #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
    fn stop_flipping(&mut self, why: &str) {
        log::warn!("[MRS 22] buffer swap given up: {why}; copying into the visible framebuffer");
        in_driver(|| self.flip = None); // puts the console's framebuffer back
        self.pages = vec![self.ptr];
        self.page_stride = self.stride;
        self.back = 0;
        self.stale = vec![vec![true; self.prev_dims.1]];
        self.unshown = false;
    }

    /// Show the page just drawn.
    fn show(&mut self) {
        #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
        if let Some(f) = self.flip.as_mut() {
            // Refused while the panel is off; the next present tries again.
            let r = in_driver(|| f.flip(self.back));
            match &r {
                Err(e) if !self.unshown => log::info!("[MRS 22] buffer swap refused ({e}); trying again with the next frame"),
                Ok(()) if self.unshown => log::info!("[MRS 22] buffer swap works again"),
                _ => {}
            }
            self.unshown = r.is_err();
        }
        if !self.unshown {
            self.back = (self.back + 1) % self.pages.len();
        }
    }

    fn present_scaled(
        &mut self,
        frame: &[u8],
        width: usize,
        height: usize,
        changed: &dyn Fn(usize) -> bool,
    ) -> Result<(), DisplayError> {
        let required = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| DisplayError::Unavailable("frame dimensions overflow".into()))?;
        if width == 0 || height == 0 || frame.len() < required {
            return Err(DisplayError::Unavailable(
                "short or empty BGRA frame".into(),
            ));
        }

        // First frame, or a size change: everything is dirty, and `prev` is sized to match.
        let force = *FULL || self.prev_dims != (width, height);
        if self.prev_dims != (width, height) {
            self.prev.clear();
            self.prev.resize(required, 0);
            self.prev_dims = (width, height);
            for s in &mut self.stale {
                *s = vec![true; height];
            }
        }
        self.settle();
        #[cfg(has_avcodec)]
        if let Some(direct) = self.direct.as_mut() {
            in_driver(|| direct.covered());
        }
        let back = self.back;

        unsafe {
            if width == self.width && height == self.height {
                let row_bytes = width * 4;

                // One pass: compare a row with what is on screen, and only if it
                // differs write it to the framebuffer and to `prev`.
                //
                // This used to be three full-frame passes - diff everything into
                // a row list, write the listed rows, then copy the *whole* frame
                // into `prev` - and the live client measured 20-26 ms per
                // present while `mrsbench` measured the bare framebuffer blit of
                // the same frame at 0.73 ms. The split below is logged, so the
                // next person does not have to infer where it goes.
                let t0 = std::time::Instant::now();
                PROFILE_ROW_BYTES.store(row_bytes as u64, std::sync::atomic::Ordering::Relaxed);
                let base = self.base_offset;
                let stride = self.page_stride;
                let ptr = self.pages[back];
                let direct = self.pixel_format.direct_bgra;
                let mut rows = 0usize;
                // Write time is taken per run of consecutive dirty rows - two
                // clock reads for a fully dirty frame - so it costs nothing
                // measurable and still splits compare from write.
                let mut write_ns = 0u64;
                let mut run_start: Option<std::time::Instant> = None;
                for y in 0..height {
                    let a = y * row_bytes;
                    let src = &frame[a..a + row_bytes];
                    let old = &mut self.prev[a..a + row_bytes];
                    if force || (changed(y) && !rows_equal(src, old)) {
                        old.copy_from_slice(src);
                        self.stale.iter_mut().for_each(|s| s[y] = true);
                    }
                    if !std::mem::take(&mut self.stale[back][y]) {
                        if let Some(t) = run_start.take() {
                            write_ns += t.elapsed().as_nanos() as u64;
                        }
                        continue;
                    }
                    if run_start.is_none() {
                        run_start = Some(std::time::Instant::now());
                    }
                    let dst = ptr.add(base + y * stride);
                    if direct {
                        copy_to_fb(src.as_ptr(), dst, row_bytes);
                    } else if self.pixel_format.native_xrgb() {
                        for (x, p) in src.chunks_exact(4).enumerate() {
                            let v = u32::from_le_bytes([p[0], p[1], p[2], 0]);
                            dst.cast::<u32>().add(x).write_volatile(v);
                        }
                    } else {
                        let bpp = self.pixel_format.bytes();
                        for x in 0..width {
                            self.pixel_format.write_px(src.as_ptr().add(x * 4), dst.add(x * bpp), x, y);
                        }
                    }
                    rows += 1;
                }
                if let Some(t) = run_start.take() {
                    write_ns += t.elapsed().as_nanos() as u64;
                }
                profile::record(t0.elapsed().as_nanos() as u64, write_ns, rows, height);
                self.last_written = rows * row_bytes;
            } else {
                // Scale to the actual GOP/wsdisplay mode. This keeps the image
                // usable when the server resolution differs from the Mac's EFI
                // framebuffer mode.
                //
                // The source column advances by a 32.32 fixed-point step instead of a division
                // per pixel. Rounded up, it is exactly floor(dx * width / self.width); the 16.16
                // step rounded down that was here landed one column short at exact multiples.
                //
                // Rows are diffed as in the 1:1 path, by source row, and each is scaled once
                // into RAM and copied from there to every output row it covers.
                let step = ((width as u64) << 32).div_ceil(self.width as u64);
                let pixel_format = self.pixel_format;
                let bpp = pixel_format.bytes();
                let src_bytes = width * 4;
                let out_bytes = self.width * bpp;
                self.scaled.resize(out_bytes, 0);
                let mut written = 0usize;
                let mut dy = 0;
                while dy < self.height {
                    let sy = dy * height / self.height;
                    let first = dy;
                    while dy < self.height && dy * height / self.height == sy {
                        dy += 1;
                    }
                    let src = &frame[sy * src_bytes..(sy + 1) * src_bytes];
                    let old = &mut self.prev[sy * src_bytes..(sy + 1) * src_bytes];
                    if force || (changed(sy) && !rows_equal(src, old)) {
                        old.copy_from_slice(src);
                        self.stale.iter_mut().for_each(|s| s[sy] = true);
                    }
                    if !std::mem::take(&mut self.stale[back][sy]) {
                        continue;
                    }
                    for y in first..dy {
                        // Only the dithered 8 bpp format depends on the output row.
                        if y == first || pixel_format.indexed {
                            let mut acc: u64 = 0;
                            for dx in 0..self.width {
                                let sx = (acc >> 32) as usize;
                                pixel_format.write_px(
                                    src.as_ptr().add(sx * 4), self.scaled.as_mut_ptr().add(dx * bpp), dx, y);
                                acc += step;
                            }
                        }
                        copy_to_fb(self.scaled.as_ptr(), self.pages[back].add(self.base_offset + y * self.page_stride), out_bytes);
                        written += out_bytes;
                    }
                }
                self.last_written = written;
            }
        }
        if self.last_written > 0 || self.unshown {
            self.show();
        }
        Ok(())
    }
}

impl Drop for FramebufferDisplay {
    fn drop(&mut self) {
        #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
        in_driver(|| drop(self.flip.take()));
        #[cfg(has_avcodec)]
        in_driver(|| {
            super::nv::off();
            super::direct::off();
        });
        #[cfg(target_os = "netbsd")]
        {
            let mut mode = WSDISPLAYIO_MODE_EMUL;
            let _ = ioctl(self.fd, WSDISPLAYIO_SMODE, &mut mode);
        }
        unsafe {
            libc_munmap(self.ptr, self.size);
        }
        close_fd(self.fd);
    }
}

impl Display for FramebufferDisplay {
    fn present(&mut self, frame: &[u8], width: usize, height: usize) -> Result<(), DisplayError> {
        self.present_scaled(frame, width, height, &|_| true)?;
        #[cfg(has_avcodec)]
        if let Some(nv) = self.nv.as_mut() {
            in_driver(|| nv.hide());
        }
        Ok(())
    }

    #[cfg(has_avcodec)]
    fn present_picture(&mut self, p: &crate::decoder::Picture, layer: Option<(&[u8], usize)>) -> Result<(), DisplayError> {
        let t0 = std::time::Instant::now();
        if let Some(direct) = self.direct.as_mut() {
            let (ptr, stride) = (unsafe { self.pages[0].add(self.base_offset) }, self.page_stride);
            let rows = in_driver(|| direct.show(p, layer, ptr, stride));
            self.prev_dims = (0, 0); // the next frame of pixels covers all of it
            let ns = t0.elapsed().as_nanos() as u64;
            PROFILE_ROW_BYTES.store(p.w as u64 * 4, std::sync::atomic::Ordering::Relaxed);
            profile::record(ns, ns, rows, p.h);
            return Ok(());
        }
        let Some(nv) = self.nv.as_mut() else { return Err(DisplayError::Unavailable("no video overlay".into())) };
        let bytes = in_driver(|| nv.show(p));
        let ns = t0.elapsed().as_nanos() as u64;
        PROFILE_ROW_BYTES.store(p.w as u64 * 2, std::sync::atomic::Ordering::Relaxed);
        profile::record(ns, ns, bytes / (p.w * 2).max(1), p.h);
        match layer {
            Some((px, rows)) => self.present_scaled(px, self.width, self.height, &|y| y < rows),
            None => Ok(()),
        }
    }

    fn present_changed(&mut self, frame: &[u8], width: usize, height: usize,
                       changed: &dyn Fn(usize) -> bool) -> Result<(), DisplayError> {
        self.present_scaled(frame, width, height, changed)
    }

    fn settle(&mut self) {
        #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
        if let Some(Err(e)) = self.flip.as_mut().map(|f| f.wait()) {
            self.stop_flipping(&e);
        }
    }

    fn native_size(&self) -> Option<(usize, usize)> {
        Some((self.width, self.height))
    }

    fn set_power(&mut self, on: bool) -> bool {
        #[cfg(target_os = "netbsd")]
        {
            let mut v: u32 = if on { 1 } else { 0 }; // WSDISPLAYIO_VIDEO_ON / OFF
            let fd = self.fd;
            let mut switch = move || ioctl(fd, WSDISPLAYIO_SVIDEO, &mut v).is_ok();
            #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
            if let Some(f) = self.flip.as_mut() {
                let ok = in_driver(|| f.released(switch));
                // The kernel lit the console's framebuffer; ours has to be swapped in again.
                self.unshown = true;
                return ok;
            }
            return in_driver(switch);
        }
        #[cfg(not(target_os = "netbsd"))]
        {
            let _ = on;
            false
        }
    }
}

const O_RDWR: i32 = 2;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 0x01;
#[allow(non_upper_case_globals)]
const MAP_FAILED: *mut u8 = usize::MAX as *mut u8;

#[cfg(target_os = "netbsd")]
#[derive(Default)]
#[repr(C)]
struct WsdisplayFbInfo {
    height: u32,
    width: u32,
    depth: u32,
    cmsize: u32,
}

#[cfg(target_os = "netbsd")]
#[derive(Default)]
#[repr(C)]
struct WsdisplayIoFbInfo {
    fb_size: u64,
    fb_offset: u64,
    width: u32,
    height: u32,
    stride: u32,
    bits_per_pixel: u32,
    pixel_type: u32,
    red_offset: u32,
    red_size: u32,
    green_offset: u32,
    green_size: u32,
    blue_offset: u32,
    blue_size: u32,
    alpha_offset: u32,
    alpha_size: u32,
    flags: u32,
}

#[derive(Clone, Copy)]
struct PixelFormat {
    red_offset: u32,
    red_size: u32,
    green_offset: u32,
    green_size: u32,
    blue_offset: u32,
    blue_size: u32,
    alpha_offset: u32,
    alpha_size: u32,
    direct_bgra: bool,
    /// Pixel words are stored little-endian whatever the CPU. radeonfb on PowerPC leaves the
    /// Radeon's aperture byte swapping off, so the card reads B,G,R,X bytes while wsdisplay
    /// reports the offsets as for a native word; written natively the iBook G4 showed red as
    /// green, green as red and no blue. Nothing in the fbinfo says so: rc sets MRS_FB_LE=1
    /// when the console is on radeonfb.
    le_words: bool,
    /// One byte per pixel, an index into the 3-3-2 palette that load_rgb332_palette sets.
    indexed: bool,
}

#[cfg(target_os = "netbsd")]
fn fb_words_le() -> bool {
    cfg!(target_endian = "little") || std::env::var("MRS_FB_LE").as_deref() == Ok("1")
}

impl PixelFormat {
    #[cfg(target_os = "netbsd")]
    fn bgra8888() -> Self {
        Self {
            red_offset: 16,
            red_size: 8,
            green_offset: 8,
            green_size: 8,
            blue_offset: 0,
            blue_size: 8,
            alpha_offset: 24,
            alpha_size: 8,
            // The raw copy writes B,G,R,A bytes, which is the pixel word only when words are
            // stored little-endian; a big-endian one (PowerPC) takes the per-pixel path.
            direct_bgra: fb_words_le(),
            le_words: fb_words_le(),
            indexed: false,
        }
    }

    /// 8 bpp: R3 G3 B2 bits of the palette index.
    #[cfg(target_os = "netbsd")]
    fn rgb332() -> Self {
        Self {
            red_offset: 5,
            red_size: 3,
            green_offset: 2,
            green_size: 3,
            blue_offset: 0,
            blue_size: 2,
            alpha_offset: 0,
            alpha_size: 0,
            direct_bgra: false,
            le_words: false,
            indexed: true,
        }
    }

    /// 32-bit words X R G B in the byte order of a big-endian CPU: machfb.
    fn native_xrgb(self) -> bool {
        cfg!(target_endian = "big") && !self.indexed && !self.le_words
            && (self.red_offset, self.green_offset, self.blue_offset) == (16, 8, 0)
            && (self.red_size, self.green_size, self.blue_size) == (8, 8, 8)
    }

    fn bytes(self) -> usize {
        if self.indexed { 1 } else { 4 }
    }

    /// One pixel at screen position (x, y), which only the indexed format uses: 256 colours
    /// band visibly, so it is dithered with a 4x4 ordered (Bayer) matrix - the same pixel of
    /// the same frame always maps to the same index, which the dirty-row diff relies on.
    unsafe fn write_px(self, src: *const u8, dst: *mut u8, x: usize, y: usize) {
        if !self.indexed {
            return self.write_bgra(src, dst);
        }
        const BAYER: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let t = BAYER[y & 3][x & 3] * 255;
        // floor(v * (levels - 1) / 255 + t / 16), in integers.
        let q = |v: u8, max: u32| ((v as u32 * max * 16 + t) / (255 * 16)).min(max);
        let (b, g, r) = (*src, *src.add(1), *src.add(2));
        *dst = (q(r, 7) << 5 | q(g, 7) << 2 | q(b, 3)) as u8;
    }

    #[cfg(target_os = "netbsd")]
    fn from_fbinfo(info: &WsdisplayIoFbInfo) -> Result<Self, DisplayError> {
        if info.pixel_type != WSFB_RGB
            || !valid_channel(info.red_offset, info.red_size)
            || !valid_channel(info.green_offset, info.green_size)
            || !valid_channel(info.blue_offset, info.blue_size)
            || (info.alpha_size != 0 && !valid_channel(info.alpha_offset, info.alpha_size))
        {
            return Err(DisplayError::Unavailable(format!(
                "unsupported wsdisplay pixel layout type={} r={}:{} g={}:{} b={}:{} a={}:{}",
                info.pixel_type,
                info.red_offset,
                info.red_size,
                info.green_offset,
                info.green_size,
                info.blue_offset,
                info.blue_size,
                info.alpha_offset,
                info.alpha_size
            )));
        }

        Ok(Self {
            red_offset: info.red_offset,
            red_size: info.red_size,
            green_offset: info.green_offset,
            green_size: info.green_size,
            blue_offset: info.blue_offset,
            blue_size: info.blue_size,
            alpha_offset: info.alpha_offset,
            alpha_size: info.alpha_size,
            le_words: fb_words_le(),
            indexed: false,
            direct_bgra: fb_words_le()
                && info.red_offset == 16
                && info.red_size == 8
                && info.green_offset == 8
                && info.green_size == 8
                && info.blue_offset == 0
                && info.blue_size == 8
                // The alpha test is deliberately loose. The appliance's
                // framebuffer reports a=0:8, i.e. alpha overlapping blue, which
                // is ordinary XRGB8888 where the fourth byte is ignored for
                // display - and the previous requirement of alpha_offset == 24
                // made this false, so the client took the per-pixel write_bgra
                // path for every pixel instead of the row memcpy. Measured on
                // the appliance: 34.6ms/frame versus 7.6ms for the same copy
                // done row-wise, 4.5x, purely from picking the wrong loop.
                //
                // Accepting an overlapping alpha is safe because the per-pixel
                // path wrote the same alpha byte at the same place - a straight
                // copy is not less correct, only different code.
                && (info.alpha_size == 0
                    || info.alpha_offset == 24
                    || (info.alpha_offset == 0 && info.alpha_size == 8)),
        })
    }

    unsafe fn write_bgra(self, src: *const u8, dst: *mut u8) {
        if self.direct_bgra {
            std::ptr::copy_nonoverlapping(src, dst, 4);
            return;
        }

        let blue = *src;
        let green = *src.add(1);
        let red = *src.add(2);
        let alpha = *src.add(3);
        let value = scale_channel(red, self.red_size) << self.red_offset
            | scale_channel(green, self.green_size) << self.green_offset
            | scale_channel(blue, self.blue_size) << self.blue_offset
            | scale_channel(alpha, self.alpha_size) << self.alpha_offset;
        // Native order: wsdisplay reports channel offsets within the pixel word as the
        // CPU sees it, so a big-endian host stores the same word the other way round -
        // unless the card reads its words little-endian (le_words).
        let value = if self.le_words { value.to_le() } else { value };
        std::ptr::write_unaligned(dst.cast::<u32>(), value);
    }
}

fn valid_channel(offset: u32, size: u32) -> bool {
    size > 0 && size <= 8 && offset < 32 && offset + size <= 32
}

fn scale_channel(value: u8, size: u32) -> u32 {
    if size == 0 {
        return 0;
    }
    let maximum = (1u32 << size) - 1;
    (value as u32 * maximum + 127) / 255
}

#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_GINFO: std::ffi::c_ulong = 0x4010_5741;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_SMODE: std::ffi::c_ulong = 0x8004_574c;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_SVIDEO: std::ffi::c_ulong = 0x8004_5745; // _IOW('W', 69, u_int)
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_LINEBYTES: std::ffi::c_ulong = 0x4004_575f;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_GET_FBINFO: std::ffi::c_ulong = 0xc048_5768;
#[cfg(target_os = "netbsd")]
const WSFB_RGB: u32 = 0;
#[cfg(target_os = "netbsd")]
const WSFB_CI: u32 = 1;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_MODE_EMUL: u32 = 0;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_MODE_MAPPED: u32 = 1;
#[cfg(target_os = "netbsd")]
const WSDISPLAYIO_MODE_DUMBFB: u32 = 2;

fn sys_open(path: &Path) -> Result<i32, std::io::Error> {
    unsafe {
        let c = std::ffi::CString::new(path.as_os_str().as_bytes().to_vec())
            .map_err(std::io::Error::other)?;
        let fd = libc_open(c.as_ptr(), O_RDWR);
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(fd)
        }
    }
}

fn map_framebuffer(fd: i32, size: usize, path: &Path) -> Result<*mut u8, DisplayError> {
    map_framebuffer_at(fd, size, 0, path)
}

fn map_framebuffer_at(
    fd: i32,
    size: usize,
    offset: i64,
    path: &Path,
) -> Result<*mut u8, DisplayError> {
    let ptr = unsafe {
        libc_mmap(
            std::ptr::null_mut(),
            size,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            offset,
        )
    };
    if ptr == MAP_FAILED {
        close_fd(fd);
        Err(DisplayError::Unavailable(format!(
            "mmap {} -> {}",
            path.display(),
            std::io::Error::last_os_error()
        )))
    } else {
        Ok(ptr as *mut u8)
    }
}

/// Index = RRRGGGBB, each channel spread over 0..255 (PixelFormat::rgb332 writes the indices).
#[cfg(target_os = "netbsd")]
fn load_rgb332_palette(fd: i32) {
    #[repr(C)]
    struct WsdisplayCmap {
        index: u32,
        count: u32,
        red: *mut u8,
        green: *mut u8,
        blue: *mut u8,
    }
    let (mut r, mut g, mut b) = ([0u8; 256], [0u8; 256], [0u8; 256]);
    for i in 0..256 {
        r[i] = ((i >> 5) * 255 / 7) as u8;
        g[i] = ((i >> 2 & 7) * 255 / 7) as u8;
        b[i] = ((i & 3) * 255 / 3) as u8;
    }
    let mut cmap = WsdisplayCmap { index: 0, count: 256, red: r.as_mut_ptr(), green: g.as_mut_ptr(), blue: b.as_mut_ptr() };
    // _IOW('W', 67, struct wsdisplay_cmap)
    let putcmap = 0x8000_0000 | (std::mem::size_of::<WsdisplayCmap>() as std::ffi::c_ulong & 0x1fff) << 16 | 0x5743;
    if let Err(e) = ioctl(fd, putcmap, &mut cmap) {
        log::warn!("[MRS 21] WSDISPLAYIO_PUTCMAP -> {e}: colours will be the console's palette");
    }
}

#[cfg(target_os = "netbsd")]
fn set_graphics_mode(fd: i32) -> Result<(), DisplayError> {
    let mut mode = WSDISPLAYIO_MODE_DUMBFB;
    if ioctl(fd, WSDISPLAYIO_SMODE, &mut mode).is_err() {
        mode = WSDISPLAYIO_MODE_MAPPED;
        ioctl(fd, WSDISPLAYIO_SMODE, &mut mode).map_err(|e| {
            close_fd(fd);
            DisplayError::Unavailable(format!("WSDISPLAYIO_SMODE -> {e}"))
        })?;
    }
    Ok(())
}

/*
 * Shutdown (init's SIGTERM to everything) never ran `Drop`: the panel kept the last UI frame
 * under the kernel's shutdown messages. On SIGTERM/SIGINT/SIGHUP, blank the mapped framebuffer,
 * hand the display back to the text console, and leave. Only memory stores and syscalls, which
 * is all a signal handler may do.
 */
static EXIT_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static EXIT_PTR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static EXIT_SIZE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static EXIT_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The main thread is in a call that takes the graphics driver's locks / a signal asked us to go /
/// somebody is on the way out. Two threads in there at once (a signal lands on any of them)
/// deadlocked in the kernel: a black screen until the next reboot.
static IN_DRIVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LEAVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run `f`, which calls into the graphics driver. A signal that arrives meanwhile is acted on after
/// it. Main thread only; not nested.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
pub(super) fn in_driver<R>(f: impl FnOnce() -> R) -> R {
    use std::sync::atomic::Ordering::SeqCst;
    IN_DRIVER.store(true, SeqCst);
    // Set before that store was seen: the handler is in the driver, and ends the process.
    let r = if LEAVING.load(SeqCst) { None } else { Some(f()) };
    IN_DRIVER.store(false, SeqCst);
    match r {
        Some(r) if !LEAVING.load(SeqCst) => r,
        _ => {
            exit_cleanup(0);
            loop {
                std::thread::park(); // the handler got there first
            }
        }
    }
}

/// The same blank-and-hand-back as on SIGTERM, then exit with `code`.
pub fn release_and_exit(code: i32) -> ! {
    EXIT_CODE.store(code, std::sync::atomic::Ordering::Relaxed);
    exit_cleanup(0);
    unreachable!()
}

extern "C" fn exit_cleanup(_sig: i32) {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    LEAVING.store(true, SeqCst);
    if IN_DRIVER.load(SeqCst) || GONE.swap(true, SeqCst) {
        return; // `in_driver` finishes the job, or another thread is at it
    }
    let (p, n) = (EXIT_PTR.load(Relaxed), EXIT_SIZE.load(Relaxed));
    if p != 0 {
        // SAFETY: the live mapping of the framebuffer, `n` bytes, set up by `open`.
        unsafe { std::ptr::write_bytes(p as *mut u8, 0, n) };
    }
    #[cfg(all(target_os = "netbsd", any(target_arch = "x86_64", target_arch = "x86")))]
    super::flip::restore();
    #[cfg(has_avcodec)]
    {
        super::nv::off();
        super::direct::off();
    }
    #[cfg(target_os = "netbsd")]
    {
        let fd = EXIT_FD.load(Relaxed);
        if fd >= 0 {
            let mut mode = WSDISPLAYIO_MODE_EMUL;
            // SAFETY: plain syscall on our own descriptor.
            unsafe { libc_ioctl(fd, WSDISPLAYIO_SMODE, &mut mode as *mut u32) };
        }
    }
    // SAFETY: async-signal-safe process exit.
    unsafe { libc_exit(EXIT_CODE.load(Relaxed)) };
}

fn arm_exit_cleanup(fd: i32, ptr: *mut u8, size: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    EXIT_FD.store(fd, Relaxed);
    EXIT_PTR.store(ptr as usize, Relaxed);
    EXIT_SIZE.store(size, Relaxed);
    const SIG_IGN: usize = 1;
    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    for sig in [SIGHUP, SIGINT, SIGTERM] {
        // SAFETY: installs a handler that only touches atomics, the mapping and syscalls.
        let old = unsafe { libc_signal(sig, exit_cleanup as extern "C" fn(i32) as usize) };
        // Started with the hangup ignored (/etc/rc: its own end hangs up on us): keep it so.
        if sig == SIGHUP && old == SIG_IGN {
            // SAFETY: the disposition it had.
            unsafe { libc_signal(sig, SIG_IGN) };
        }
    }
}

fn close_fd(fd: i32) {
    unsafe {
        libc_close(fd);
    }
}

fn ioctl<T>(fd: i32, request: std::ffi::c_ulong, value: &mut T) -> Result<(), std::io::Error> {
    let result = unsafe { libc_ioctl(fd, request, value as *mut T) };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

extern "C" {
    #[link_name = "open"]
    // Variadic like the real open(2) (and like std's own declaration): recent rustc
    // rejects a redeclaration with a different signature.
    fn libc_open(path: *const std::os::raw::c_char, flags: i32, ...) -> i32;
    #[link_name = "mmap"]
    fn libc_mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64)
        -> *mut u8;
    #[link_name = "munmap"]
    fn libc_munmap(addr: *mut u8, len: usize) -> i32;
    #[link_name = "close"]
    fn libc_close(fd: i32) -> i32;
    #[link_name = "_exit"]
    fn libc_exit(status: i32) -> !;
    #[link_name = "signal"]
    fn libc_signal(sig: i32, handler: usize) -> usize;
    /// Shared with `display::hotkey`, which needs `USB_GET_REPORT_DESC` and
    /// friends on the same descriptor. Declaring the C symbol a second time with
    /// a different Rust signature is a warning at best and a link error at
    /// worst, so there is exactly one declaration of it in this binary.
    #[link_name = "ioctl"]
    pub(crate) fn libc_ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
}


/// Copy a row into the framebuffer mapping with plain 16-byte stores.
///
/// Not `memcpy`. Measured on the appliance against the same mapping and rows:
/// NetBSD's libc `memcpy` moved 121 MB/s into it (34.6 ms for a 1366x768
/// frame - the "present is the bottleneck" number this project carried for
/// weeks), `movntdq` 15 ms, and this loop 0.87 ms. The mapping is
/// write-combining and fine; the string-instruction copy is what cannot use it.
///
/// 32-bit x86 used to fall through to `memcpy`, i.e. the slow path above.
#[inline]
unsafe fn copy_to_fb(src: *const u8, dst: *mut u8, n: usize) {
    #[cfg(target_arch = "x86_64")]
    copy_sse2(src, dst, n);
    #[cfg(target_arch = "x86")]
    if is_x86_feature_detected!("sse2") {
        copy_sse2(src, dst, n);
    } else {
        std::ptr::copy_nonoverlapping(src, dst, n);
    }
    #[cfg(has_avcodec)]
    if crate::decoder::avcodec::copy(src, dst, n) {
        return;
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    std::ptr::copy_nonoverlapping(src, dst, n);
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
#[target_feature(enable = "sse2")]
unsafe fn copy_sse2(src: *const u8, dst: *mut u8, n: usize) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{__m128i, _mm_loadu_si128, _mm_storeu_si128};
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_storeu_si128};
    let mut i = 0;
    while i + 64 <= n {
        let a = _mm_loadu_si128(src.add(i) as *const __m128i);
        let b = _mm_loadu_si128(src.add(i + 16) as *const __m128i);
        let c = _mm_loadu_si128(src.add(i + 32) as *const __m128i);
        let d = _mm_loadu_si128(src.add(i + 48) as *const __m128i);
        _mm_storeu_si128(dst.add(i) as *mut __m128i, a);
        _mm_storeu_si128(dst.add(i + 16) as *mut __m128i, b);
        _mm_storeu_si128(dst.add(i + 32) as *mut __m128i, c);
        _mm_storeu_si128(dst.add(i + 48) as *mut __m128i, d);
        // Emits nothing, but stops LLVM's loop-idiom pass from
        // recognising this as a copy and turning it back into memcpy.
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::Release);
        i += 64;
    }
    while i + 16 <= n {
        _mm_storeu_si128(dst.add(i) as *mut __m128i, _mm_loadu_si128(src.add(i) as *const __m128i));
        i += 16;
    }
    while i < n {
        dst.add(i).write_volatile(*src.add(i));
        i += 1;
    }
}

/// Where a present's time goes, logged every 300 presents: the whole call, the
/// part inside runs of dirty rows (write + the compare that found them), and
/// the share of rows that were dirty.
/// Diagnostic: `MRS_PRESENT_FULL=1` writes every row, as `mrsbench` does, so the
/// diff can be A/B'd against the bare blit on a live stream.
static FULL: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var("MRS_PRESENT_FULL").is_ok_and(|v| v == "1"));

static PROFILE_ROW_BYTES: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

mod profile {
    use crate::atomic64::AtomicU64;
    use std::sync::atomic::Ordering::Relaxed;
    static TOTAL: AtomicU64 = AtomicU64::new(0);
    static WRITE: AtomicU64 = AtomicU64::new(0);
    static ROWS: AtomicU64 = AtomicU64::new(0);
    static ALL_ROWS: AtomicU64 = AtomicU64::new(0);
    static N: AtomicU64 = AtomicU64::new(0);

    pub fn record(total_ns: u64, write_ns: u64, rows: usize, height: usize) {
        TOTAL.fetch_add(total_ns, Relaxed);
        WRITE.fetch_add(write_ns, Relaxed);
        ROWS.fetch_add(rows as u64, Relaxed);
        ALL_ROWS.fetch_add(height as u64, Relaxed);
        let n = N.fetch_add(1, Relaxed) + 1;
        if n % 300 == 0 {
            let t = TOTAL.swap(0, Relaxed) as f64 / 300.0 / 1e6;
            let w = WRITE.swap(0, Relaxed) as f64 / 300.0 / 1e6;
            let r = ROWS.swap(0, Relaxed) as f64;
            let a = ALL_ROWS.swap(0, Relaxed).max(1) as f64;
            log::info!(
                "[MRS 23] present: {t:.2} ms mean, {w:.2} ms in dirty runs, {:.0}% of rows dirty ({:.0} MB/s)",
                100.0 * r / a,
                if w > 0.0 { r / 300.0 * super::PROFILE_ROW_BYTES.load(Relaxed) as f64 / (w * 1e3) } else { 0.0 }
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A display on anonymous memory instead of /dev/ttyE0.
    fn fake(width: usize, height: usize) -> FramebufferDisplay {
        const MAP_ANON_PRIVATE: i32 = if cfg!(target_os = "linux") { 0x22 } else { 0x1002 };
        let stride = width * 4 + 64;
        let size = stride * height;
        // SAFETY: a fresh anonymous mapping, unmapped by Drop.
        let ptr = unsafe { libc_mmap(std::ptr::null_mut(), size, PROT_READ | PROT_WRITE, MAP_ANON_PRIVATE, -1, 0) };
        assert_ne!(ptr, MAP_FAILED);
        FramebufferDisplay {
            fd: -1, ptr, size, width, height, stride,
            pixel_format: PixelFormat {
                red_offset: 16, red_size: 8, green_offset: 8, green_size: 8, blue_offset: 0, blue_size: 8,
                alpha_offset: 24, alpha_size: 8, direct_bgra: true, le_words: true, indexed: false,
            },
            base_offset: 0, pages: vec![ptr], page_stride: stride, back: 0, stale: vec![Vec::new()], unshown: false,
            prev: Vec::new(), prev_dims: (0, 0), scaled: Vec::new(), last_written: 0,
        }
    }

    fn check(d: &FramebufferDisplay, frame: &[u8], w: usize, h: usize) {
        for y in 0..d.height {
            for x in 0..d.width {
                let s = (y * h / d.height * w + x * w / d.width) * 4;
                // SAFETY: inside the mapping.
                let got = unsafe { std::slice::from_raw_parts(d.ptr.add(y * d.stride + x * 4), 4) };
                assert_eq!(got, &frame[s..s + 4], "pixel {x},{y} of {w}x{h}");
            }
        }
    }

    /// With two pages each one lags the other by a frame, and still has to end up whole.
    #[test]
    fn swapped_pages_catch_up_on_the_rows_they_missed() {
        let mut d = fake(100, 60);
        let mut second = vec![0u8; d.size];
        d.pages.push(second.as_mut_ptr());
        d.stale.push(Vec::new());
        for (w, h) in [(100usize, 60usize), (50, 30), (100, 60)] {
            let mut f: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 + w) as u8).collect();
            for step in 0..9usize {
                // A different row each time, and now and then none at all.
                let row = (step * 5) % h;
                if step % 4 != 3 {
                    f[row * w * 4] ^= 0xff;
                }
                let drawn = d.back;
                d.present_changed(&f, w, h, &|y| y == row).unwrap();
                // Nothing new to draw or catch up on: the page on screen is already right.
                let shown = if d.last_written > 0 { drawn } else { 1 - drawn };
                let (p, own) = (d.pages[shown], d.ptr);
                d.ptr = p;
                check(&d, &f, w, h);
                d.ptr = own;
            }
        }
    }

    #[test]
    fn native_and_scaled_presents_write_only_what_changed() {
        let mut d = fake(100, 60);
        // 1:1, up, down, and two sizes with the same byte count.
        for (w, h) in [(100usize, 60usize), (50, 30), (64, 48), (48, 64), (100, 60), (200, 90)] {
            let mut f: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 + w) as u8).collect();
            d.present(&f, w, h).unwrap();
            check(&d, &f, w, h);
            assert_eq!(d.last_written, 100 * 60 * 4, "first {w}x{h} frame is written whole");
            d.present(&f, w, h).unwrap();
            assert_eq!(d.last_written, 0, "unchanged {w}x{h} frame is not");
            f[0] ^= 0xff;
            d.present(&f, w, h).unwrap();
            assert!(d.last_written > 0 && d.last_written < 100 * 60 * 4 / 10);
            check(&d, &f, w, h);
            // Row 0 only, and told so.
            f[0] ^= 0xff;
            d.present_changed(&f, w, h, &|y| y == 0).unwrap();
            check(&d, &f, w, h);
        }
    }
}
