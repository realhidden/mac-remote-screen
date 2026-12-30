//! libavcodec backend for PowerPC Macs (client/native/av.c), in two builds: with AltiVec and for the G3. Hands out the decoded
//! picture itself where the display takes it (`OVERLAY`), else converts like the other backends.

use super::{beam, yuv, DecodeError, Decoder, Picture, RgbFrame, OVERLAY};
use std::ffi::c_void;
use std::sync::{atomic::Ordering, Arc};

#[repr(C)]
pub struct PicC {
    pub y: *const u8,
    pub cb: *const u8,
    pub cr: *const u8,
    pub sy: i32,
    pub sc: i32,
    pub w: i32,
    pub h: i32,
    pub frame: *mut c_void,
}

#[repr(C)]
struct BeamC {
    dst: *mut u8,
    at: *const u32,
    seq: u32,
    written: *mut u8,
    have: u32,
    n: i32,
}

extern "C" {
    fn mrs_has_altivec() -> i32;
    fn mrs_av_open() -> *mut c_void;
    fn mrs_av_close(d: *mut c_void);
    fn mrs_av_decode(d: *mut c_void, nal: *const u8, len: i32, room: i32, out: *mut PicC, mb: *mut u8, cap: i32, beam: *const BeamC) -> i32;
    fn mrs_av_unref(frame: *mut c_void);
    fn g3_av_open() -> *mut c_void;
    fn g3_av_close(d: *mut c_void);
    fn g3_av_decode(d: *mut c_void, nal: *const u8, len: i32, room: i32, out: *mut PicC, mb: *mut u8, cap: i32, beam: *const BeamC) -> i32;
    fn g3_av_unref(frame: *mut c_void);
    fn mrs_vmx_copy(dst: *mut u8, src: *const u8, n: i32);
    fn mrs_vmx_equal(a: *const u8, b: *const u8, n: i32) -> i32;
}

pub fn altivec() -> bool {
    static HAS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| unsafe { mrs_has_altivec() != 0 });
    *HAS
}

/// Copy `n` bytes to video memory in 16-byte stores. False, with nothing done, where AltiVec cannot.
#[allow(dead_code)] // the display, which the library lacks
pub unsafe fn copy(src: *const u8, dst: *mut u8, n: usize) -> bool {
    let ok = altivec() && n % 16 == 0 && dst as usize % 16 == 0;
    if ok {
        mrs_vmx_copy(dst, src, n as i32);
    }
    ok
}

/// Whether two rows are the same; `None` where AltiVec cannot say.
pub fn equal(a: &[u8], b: &[u8]) -> Option<bool> {
    let ok = altivec() && a.len() == b.len() && a.len() % 16 == 0 && (a.as_ptr() as usize | b.as_ptr() as usize) % 16 == 0;
    // SAFETY: both are valid for the length, which is checked with the alignment.
    ok.then(|| unsafe { mrs_vmx_equal(a.as_ptr(), b.as_ptr(), a.len() as i32) != 0 })
}

/// Macroblocks of the largest picture tracked: 1920x1088.
const MBS: usize = 120 * 68;

pub struct AvDecoder {
    dec: *mut c_void,
    size: (usize, usize),
    convert: yuv::Converter,
    changed: Vec<u8>,
    /// The macroblocks that went to video memory while the picture was decoded.
    written: Vec<u8>,
    changed_at: Vec<u32>,
    stream: u64,
    seq: u32,
}

// SAFETY: used by one thread at a time; the library has no thread of its own here.
unsafe impl Send for AvDecoder {}

impl AvDecoder {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        // SAFETY: plain constructor; null when it fails.
        let dec = unsafe { if altivec() { mrs_av_open() } else { g3_av_open() } };
        (!dec.is_null()).then(|| AvDecoder {
            dec, size: (width, height), convert: yuv::Converter::new(),
            changed: vec![0; MBS], written: Vec::new(), changed_at: Vec::new(), stream: 0, seq: 0,
        })
    }
}

impl Drop for AvDecoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl Decoder for AvDecoder {
    fn decode(&mut self, nal: &[u8], keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        self.decode_in(nal, 0..nal.len(), keyframe)
    }

    fn decode_in(&mut self, buf: &[u8], nal: std::ops::Range<usize>, _keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        let room = (buf.len() - nal.end).min(super::ROOM) as i32;
        let nal = &buf[nal];
        if self.dec.is_null() {
            return Err(DecodeError::Unsupported("libavcodec closed"));
        }
        let mut p = PicC { y: std::ptr::null(), cb: std::ptr::null(), cr: std::ptr::null(), sy: 0, sc: 0, w: 0, h: 0, frame: std::ptr::null_mut() };
        let t0 = std::time::Instant::now();
        let mbs = self.changed_at.len();
        let direct = if OVERLAY.load(Ordering::Relaxed) && mbs > 0 && mbs <= MBS && Picture::fits_overlay(self.size.0, self.size.1) {
            beam::begin(self.stream)
        } else {
            None
        };
        self.written.clear();
        self.written.resize(mbs, 0);
        let to = BeamC {
            dst: direct.map_or(std::ptr::null_mut(), |(dst, _)| dst), at: self.changed_at.as_ptr(), seq: self.seq + 1,
            written: self.written.as_mut_ptr(), have: direct.map_or(0, |(_, have)| have), n: mbs as i32,
        };
        // SAFETY: `nal` with `room` bytes after it, `changed` and what `to` points at are valid for the lengths given, and `dst` is
        // the decoder's until `end`; `p` is filled when it returns 1 or 2.
        let r = unsafe {
            let decode = if altivec() { mrs_av_decode } else { g3_av_decode };
            decode(self.dec, nal.as_ptr(), nal.len() as i32, room, &mut p, self.changed.as_mut_ptr(), MBS as i32, &to)
        };
        let ns = t0.elapsed().as_nanos() as u64;
        let end = |id| if direct.is_some() { beam::end(id) };
        if r <= 0 {
            end(None);
        }
        if r < 0 {
            // As with openh264: pictures come again from the next keyframe on.
            crate::timing::record_decode_err(ns);
            return Ok(None);
        }
        if r == 0 {
            crate::timing::record_decode_none(ns);
            return Ok(None);
        }
        crate::timing::record_decode_some(ns, nal.len());
        let (w, h) = (p.w as usize, p.h as usize);
        let mbs = w.div_ceil(16) * h.div_ceil(16);
        if self.changed_at.len() != mbs || self.size != (w, h) {
            static STREAMS: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(1 << 32);
            self.stream = STREAMS.fetch_add(1, Ordering::Relaxed);
            self.size = (w, h);
            self.seq = 0;
            self.changed_at = vec![1; mbs];
        }
        self.seq += 1;
        for (at, &c) in self.changed_at.iter_mut().zip(&self.changed) {
            if c != 0 || mbs > MBS {
                *at = self.seq;
            }
        }
        // Its size as before, and nothing missing.
        let have = direct.map_or(0, |(_, have)| have);
        let whole = r == 2 && self.seq > 1 && self.changed_at.iter().zip(&self.written).all(|(&at, &w)| at <= have || w != 0);
        end(whole.then_some((self.stream, self.seq)));
        let pic = Picture {
            y: p.y, cb: p.cb, cr: p.cr, stride_y: p.sy as usize, stride_c: p.sc as usize, w, h,
            stream: self.stream, seq: self.seq, changed_at: self.changed_at.clone(),
            owner: p.frame, free: if altivec() { |f| unsafe { mrs_av_unref(f) } } else { |f| unsafe { g3_av_unref(f) } },
        };
        if OVERLAY.load(Ordering::Relaxed) && Picture::fits_overlay(w, h) {
            let mut f = RgbFrame::new(Vec::new(), w, h);
            f.picture = Some(Arc::new(pic));
            return Ok(Some(f));
        }
        let ch = h.div_ceil(2);
        // SAFETY: the planes stay valid while `pic` lives, which is to the end of this function.
        let planes = unsafe {
            yuv::Planes {
                y: std::slice::from_raw_parts(pic.y, pic.stride_y * h),
                cb: std::slice::from_raw_parts(pic.cb, pic.stride_c * ch),
                cr: std::slice::from_raw_parts(pic.cr, pic.stride_c * ch),
                stride_y: pic.stride_y,
                stride_c: pic.stride_c,
            }
        };
        Ok(Some(self.convert.frame(planes, w, h)))
    }

    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn close(&mut self) {
        if !self.dec.is_null() {
            // SAFETY: opened by `new`, closed once.
            unsafe { if altivec() { mrs_av_close(self.dec) } else { g3_av_close(self.dec) } };
            self.dec = std::ptr::null_mut();
        }
    }
}
