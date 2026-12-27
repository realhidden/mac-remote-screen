//! edge264 backend: an H.264 decoder built for speed.
//!
//! Why this exists, with numbers rather than adjectives.
//!
//! The production backend is openh264, via the `openh264` crate. On the
//! appliance (i5-3317U, 4 cores) it decodes the live 1366x768 stream at about
//! 8.0 ms/frame. edge264 does the same stream in 3.83 ms on one thread and
//! 2.77 ms with its own threading enabled - roughly 2.9x faster on the
//! hardware that actually runs this.
//!
//! It is also the only one of the two that can be *parallelised usefully*.
//! openh264's SIMD YUV->RGB writer lives in a `pub(crate)` module and the
//! public `YUVSource` trait exposes planes and strides with a whole-image
//! write, so its conversion cannot be split across cores. edge264 hands back
//! the Y/Cb/Cr planes directly, which is what makes the row-split
//! conversion below possible - and conversion, not decoding, is the larger
//! cost in this pipeline (measured at 71% of the frame on an M-series host).
//!
//! Conversion is written here rather than delegated for a second reason: the
//! framebuffer wants BGRA, openh264 emits RGBA and then needs a whole extra
//! pass over 4.2MB to swap two channels in every pixel. Writing BGRA in
//! channel order removes that pass entirely.
//!
//! Availability: the build needs edge264 compiled for the target, which
//! `image/netbsd/build-mrsd.sh` does. The `edge264` feature is on by default
//! for NetBSD x86_64 and off elsewhere; without it the openh264 backend is
//! used, so this is a swap rather than a replacement.

use crate::decoder::{DecodeError, Decoder, RgbFrame};
use std::ffi::c_void;
use std::os::raw::{c_int, c_uchar};

// ─── FFI ──────────────────────────────────────────────────────────────────────
//
// Hand-declared rather than bindgen: six functions and one struct, and the
// struct has to match the C layout exactly, which is easier to keep honest in
// one visible place than in generated code nobody reads.

#[repr(C)]
struct Edge264FrameC {
    samples: [*const u8; 3],
    samples_mvc: [*const u8; 3],
    mb_errors: *const u8,
    bit_depth_y: i8,
    bit_depth_c: i8,
    width_y: i16,
    width_c: i16,
    height_y: i16,
    height_c: i16,
    stride_y: i16,
    stride_c: i16,
    stride_mb: i16,
    frame_id: i32,
    frame_id_mvc: i32,
    frame_crop_offsets: [i16; 4],
    return_arg: *mut c_void,
}

impl Default for Edge264FrameC {
    fn default() -> Self {
        Self {
            samples: [std::ptr::null(); 3],
            samples_mvc: [std::ptr::null(); 3],
            mb_errors: std::ptr::null(),
            bit_depth_y: 8,
            bit_depth_c: 8,
            width_y: 0,
            width_c: 0,
            height_y: 0,
            height_c: 0,
            stride_y: 0,
            stride_c: 0,
            stride_mb: 0,
            frame_id: 0,
            frame_id_mvc: 0,
            frame_crop_offsets: [0; 4],
            return_arg: std::ptr::null_mut(),
        }
    }
}

extern "C" {
    fn edge264_alloc(
        n_threads: c_int,
        log_cb: Option<extern "C" fn(*const c_uchar, *mut c_void) -> c_int>,
        log_arg: *mut c_void,
        log_mbs: c_int,
        alloc_cb: Option<unsafe extern "C" fn(...)>,
        free_cb: Option<unsafe extern "C" fn(...)>,
        alloc_arg: *mut c_void,
    ) -> *mut c_void;
    fn edge264_decode_NAL(
        dec: *mut c_void,
        buf: *const u8,
        end: *const u8,
        unref_cb: Option<extern "C" fn(c_int, *mut c_void)>,
        unref_arg: *mut c_void,
    ) -> c_int;
    fn edge264_get_frame(dec: *mut c_void, out: *mut Edge264FrameC, borrow: c_int) -> c_int;
    fn edge264_set_no_reordering(dec: *mut c_void, on: c_int);
    fn edge264_return_frame(dec: *mut c_void, return_arg: *mut c_void);
    fn edge264_free(pdec: *mut *mut c_void);
}

fn debug() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("MRS_E264_DEBUG").is_some());
    *ON
}

/// How many threads edge264 uses internally.
///
/// Defaults to 0 (none) rather than the library's own auto-detect, because
/// the conversion below already wants the cores. Splitting 4 cores between
/// two parallel stages that never overlap in time buys nothing, and the
/// library marks its threading experimental. Override with MRS_E264_THREADS.
fn decoder_threads() -> i32 {
    std::env::var("MRS_E264_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

pub struct Edge264Decoder {
    dec: *mut c_void,
    width: usize,
    height: usize,
    convert: super::yuv::Converter,
}

// The decoder is driven from the single reader thread, and the conversion
// threads are scoped, so no lock is needed. It is `Send` because the handle
// is a plain pointer to a C object with no thread affinity requirement.
unsafe impl Send for Edge264Decoder {}

impl Edge264Decoder {
    pub fn new(width: usize, height: usize) -> Self {
        let dec = unsafe {
            edge264_alloc(
                decoder_threads(),
                None,
                std::ptr::null_mut(),
                0,
                None,
                None,
                std::ptr::null_mut(),
            )
        };
        assert!(!dec.is_null(), "edge264_alloc returned null");
        // Our server encodes with frame reordering off, but VideoToolbox writes
        // no VUI saying so, and without it the decoder must assume up to four
        // reordered frames and hold that many pictures back - ~130 ms at 30 fps.
        // MRS_E264_REORDER=1 restores the spec behaviour for a foreign stream.
        let reorder = std::env::var("MRS_E264_REORDER").is_ok_and(|v| v == "1");
        unsafe { edge264_set_no_reordering(dec, (!reorder) as c_int) };
        Self { dec, width, height, convert: super::yuv::Converter::new() }
    }
}

impl Drop for Edge264Decoder {
    fn drop(&mut self) {
        unsafe {
            let mut p = self.dec;
            edge264_free(&mut p);
        }
    }
}

impl Decoder for Edge264Decoder {
    fn decode(&mut self, nal: &[u8], _keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        let t0 = std::time::Instant::now();
        let units = super::split_nals(nal);
        // A buffer with no start code at all is still worth trying rather than
        // silently becoming zero NALs.
        let units = if units.is_empty() { vec![nal] } else { units };
        for unit in &units {
            let res = unsafe {
                edge264_decode_NAL(
                    self.dec,
                    unit.as_ptr(),
                    unit.as_ptr().add(unit.len()),
                    None,
                    std::ptr::null_mut(),
                )
            };
            // ENOBUFS (105 on NetBSD) is "incomplete, feed more", not a failure.
            if res != 0 && res != 105 {
                crate::timing::record_decode_err(t0.elapsed().as_nanos() as u64);
            }
            if debug() {
                log::info!(
                    "[E264] nal type={} len={} res={res}",
                    unit.first().map(|b| b & 0x1f).unwrap_or(0),
                    unit.len()
                );
            }
        }

        // `edge264_get_frame` returns 0 on success and ENOMSG (91 on NetBSD)
        // when nothing is queued. Treating that as "frame" is the second thing
        // that had to be right: the first version checked `== 0` and so
        // reported ENOMSG as a successful decode of a zero-sized picture, and
        // returned None on the frames that actually arrived.
        //
        // Drained in a loop, as edge264's own test does, and only the newest
        // is converted. With borrow=0 the library releases each frame as it is
        // handed over, so the intermediates need no cleanup - and for a live
        // screen the oldest is the one least wanted anyway.
        let mut f = Edge264FrameC::default();
        let mut n_drained = 0;
        for _ in 0..8 {
            let mut cand = Edge264FrameC::default();
            // Safety: `self.dec` is a live edge264 handle from edge264_alloc,
            // and `cand` is a correctly laid-out Edge264FrameC for it to fill.
            let r = unsafe { edge264_get_frame(self.dec, &mut cand, 0) };
            if r != 0 {
                break;
            }
            f = cand;
            n_drained += 1;
        }
        if n_drained == 0 {
            crate::timing::record_decode_none(t0.elapsed().as_nanos() as u64);
            return Ok(None);
        }

        // The picture is stored macroblock-aligned: width_Y is already the
        // visible 1366 while stride_Y is 1376, and frame_crop_offsets reports
        // the 10 padding columns as a right crop.
        //
        // So the crop offsets must NOT be subtracted from the size. Doing that
        // was the bug: 1366 - 10 gave a 1356-wide frame, which is a
        // plausible-looking image ten columns short rather than an error. The
        // only thing that has to be honoured is the stride, and the conversion
        // below already reads rows at stride_Y and writes rows at width*4.
        let w = f.width_y as usize;
        let h = f.height_y as usize;
        if w == 0 || h == 0 || f.height_c <= 0 || f.samples[0].is_null() {
            crate::timing::record_decode_zero_sized();
            return Ok(None);
        }
        self.width = w;
        self.height = h;

        // Cb and Cr are interleaved by row: both pointers advance by `stride_C`, half a stride
        // apart (`samples[2] = samples[1] + stride_C / 2`). So each slice ends with its last
        // row's samples, not a full stride later, which for Cr would run past the buffer.
        let (sy, sc) = (f.stride_y as usize, f.stride_c as usize);
        let luma_len = sy * (h - 1) + w;
        let chroma_len = sc * (f.height_c as usize - 1) + f.width_c as usize;
        // SAFETY: planes of the frame the library just handed over, valid until the next decode.
        let planes = unsafe {
            super::yuv::Planes {
                y: std::slice::from_raw_parts(f.samples[0], luma_len),
                cb: std::slice::from_raw_parts(f.samples[1], chroma_len),
                cr: std::slice::from_raw_parts(f.samples[2], chroma_len),
                stride_y: sy,
                stride_c: sc,
            }
        };
        if debug() {
            log::info!("[E264] dims {w}x{h} chroma {}x{} stride_Y={sy} stride_C={sc}", f.width_c, f.height_c);
        }
        let t1 = std::time::Instant::now();
        let frame = self.convert.frame(planes, w, h);
        crate::timing::record_convert(t1.elapsed().as_nanos() as u64);

        crate::timing::record_decode_some(t0.elapsed().as_nanos() as u64, nal.len());
        Ok(Some(frame))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {}
}
