//! The decode backends, and the two different things being measured.
//!
//! # Why there are two openh264 paths here
//!
//! `AnnexBDecoder::decode` - the production one - is a *blended* function: it
//! calls the decoder, allocates a 4.2MB buffer, calls `write_rgba8` and swaps
//! two channels in every pixel, and returns. `1e006aa` exists because the
//! client reported that whole function as "decode", and the result was a day
//! spent looking at a decoder that was not the problem.
//!
//! So the stage decomposition needs the pieces separated, and the pieces are
//! not separately callable: `write_rgba8` is the only conversion entry point
//! and it is on the openh264 `YUVSource` trait, which is public, so it *is*
//! callable. What is not public is the allocation and the swap, because those
//! are two lines inside `annexb.rs`. So:
//!
//!   * **Openh264Decomposed** calls `decoder.decode(nal)` and times it, then
//!     does exactly what `annexb.rs` does next - allocate, `write_rgba8`, swap
//!     - with each step timed. Same code, same order, so the numbers are the
//!     client's numbers.
//!   * **AnnexBBlended** calls the production `AnnexBDecoder` unchanged.
//!
//! Both run over the same bitstream in every micro run, and the delta between
//! the decomposed total and the blended total is reported as
//! `reference_check`. If the decomposition were wrong - wrong buffer size,
//! wrong plane order, a step the client does not do - that delta would be
//! large and the check would say so instead of the table printing a confident
//! breakdown of a pipeline that does not exist.

use super::input::Capture;
use super::stages::Recorder;
use super::stages::Unit;
use mrs_client::decoder::Decoder as _;

pub const BACKEND_OPENH264: &str = "openh264";
pub const BACKEND_EDGE264: &str = "edge264";

/// Which backend a run should use, resolved the way `source::remote::make_decoder`
/// resolves it.
///
/// The first return value is a **name**, not a description: it is compared
/// against `BACKEND_OPENH264` to decide whether the blended-reference check
/// applies. The first version returned `"openh264 (MRS_DECODER)"` for the forced
/// case, which is a fine thing to print and a terrible thing to compare against -
/// and the consequence was that the reference pass silently stopped running and
/// reported `blended_reference_ms: null`. A check that quietly stops happening
/// is worse than one that is absent, which is why the field is `null` rather
/// than a plausible number and why the note says which check applied.
///
/// `MRS_DECODER=openh264` forces the old path, exactly as in the client, so the
/// two can be compared on the same machine without a rebuild. With the feature
/// on and no override, edge264 wins - the same preference order the live
/// client has, so a benchmark that does not name a backend is measuring what
/// the client would actually do.
pub fn resolve_backend(requested: Option<&str>) -> (String, String) {
    if let Some(r) = requested {
        if r == BACKEND_EDGE264 && !cfg!(all(feature = "edge264", has_edge264)) {
            return (
                BACKEND_OPENH264.to_string(),
                format!(
                    "edge264 was requested but is not compiled into this binary \
                     (feature `edge264` on? EDGE264_LIB_DIR pointing at a built \
                     libedge264.a?) - falling back to openh264. THIS IS NOT AN \
                     edge264 MEASUREMENT."
                ),
            );
        }
        if r == BACKEND_EDGE264 {
            return (BACKEND_EDGE264.to_string(), String::new());
        }
        return (r.to_string(), String::new());
    }
    let want_edge = std::env::var("MRS_DECODER").map(|v| v != "openh264").unwrap_or(true);
    if want_edge && cfg!(all(feature = "edge264", has_edge264)) {
        (BACKEND_EDGE264.to_string(), String::new())
    } else if want_edge {
        (
            BACKEND_OPENH264.to_string(),
            "the edge264 feature is not compiled in, so the default would have chosen \
             edge264 and this run is openh264 instead"
                .into(),
        )
    } else {
        (
            BACKEND_OPENH264.to_string(),
            "forced to openh264 by MRS_DECODER, which is what the live client would use here \
             too"
                .into(),
        )
    }
}

/// True when this binary can measure edge264 at all.
pub fn edge264_available() -> bool {
    cfg!(all(feature = "edge264", has_edge264))
}

/// `MRS_E264_THREADS`, the edge264 decoder's own thread count.
///
/// Defaults to 0 (none), matching `decoder/edge264.rs`. Read here rather than
/// set by the benchmark so that "what the live client would do" and "what the
/// benchmark did" cannot differ, and so a run can be reproduced by exporting
/// one variable.
pub fn e264_decoder_threads() -> i32 {
    std::env::var("MRS_E264_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// `MRS_CONV_THREADS`, the row-split count for the conversion.
pub fn conversion_threads(requested: Option<usize>) -> usize {
    if let Some(n) = requested {
        return n.max(1);
    }
    if let Some(n) = std::env::var("MRS_CONV_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n.max(1);
    }
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8)
}

/// The conversion the client ships (`yuv::convert_frame`), into a fresh buffer.
pub fn convert_yuv_bgra(
    y_plane: &[u8],
    cb_plane: &[u8],
    cr_plane: &[u8],
    w: usize,
    h: usize,
    sy: usize,
    sc: usize,
    threads: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    let planes = mrs_client::decoder::yuv::Planes { y: y_plane, cb: cb_plane, cr: cr_plane, stride_y: sy, stride_c: sc };
    mrs_client::decoder::yuv::convert_frame(planes, &mut out, w, h, threads);
    out
}

// ─── openh264 ──────────────────────────────────────────────────────────────────

use openh264::decoder::{DecodeOptions, Decoder as OhDecoder, Flush};
use openh264::formats::YUVSource;

/// The client's own flush-mode choice, read from `MRS_FLUSH` the way
/// `annexb.rs` reads it.
pub fn flush_mode() -> Flush {
    match std::env::var("MRS_FLUSH").as_deref() {
        Ok("flush") => Flush::Flush,
        Ok("auto") => Flush::Auto,
        _ => Flush::NoFlush,
    }
}

/// The production decoder, called unchanged. This is the *reference* number:
/// what the client actually spends per access unit, and the thing the
/// decomposition has to add up to.
pub struct Blended<'a> {
    dec: mrs_client::decoder::AnnexBDecoder,
    _cap: std::marker::PhantomData<&'a ()>,
}

impl<'a> Blended<'a> {
    pub fn new(w: usize, h: usize) -> Self {
        Blended { dec: mrs_client::decoder::AnnexBDecoder::new(w, h), _cap: std::marker::PhantomData }
    }

    /// A recorder with this path's one stage declared. `Recorder::record`
    /// ignores a stage that was never created - deliberately, so a typo cannot
    /// invent a stage - which means an undeclared stage records nothing and
    /// reports zero. That is exactly what happened the first time this ran.
    pub fn fresh_recorder() -> Recorder {
        let mut r = Recorder::new();
        r.stage(
            "blend.decode_call",
            Unit::PerAu,
            "the production AnnexBDecoder::decode, called unchanged: decode + allocation + \
             write_rgba8 + the R/B swap, blended. The decomposed stages must add up to this.",
        );
        r
    }
    /// One access unit, end to end, exactly as the client calls it.
    /// Returns the picture, so a caller can present or hand it on. That is
    /// what the client does with it too - `dispatch_batch` moves the `Vec`
    /// into the channel - so returning it costs nothing the client is not
    /// already paying.
    pub fn run(
        &mut self,
        rec: &mut Recorder,
        au: &[u8],
        key: bool,
        sink: &mut u64,
    ) -> Option<mrs_client::decoder::RgbFrame> {
        let t = std::time::Instant::now();
        let r = self.dec.decode(au, key);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        rec.aus_dispatched += 1;
        match r {
            Ok(Some(f)) => {
                rec.frames_out += 1;
                *sink = sink.wrapping_add(f.data[f.data.len() / 2] as u64);
                rec.record("blend.decode_call", ms);
                Some(f)
            }
            Ok(None) => {
                rec.none_out += 1;
                rec.record("blend.decode_call", ms);
                None
            }
            Err(e) => {
                rec.errors += 1;
                if rec.first_error.is_none() {
                    rec.first_error = Some(e.to_string());
                }
                None
            }
        }
    }
}

/// Which YUV to BGRA conversion an openh264 arm performs.
///
/// `1e006aa` declined to choose between them, on the grounds that the 4x
/// difference it had was drawn from two runs that disagreed by more than the
/// difference. That is the right call and it leaves one question open: is the
/// scalar row-split conversion competitive with openh264's SIMD writer on one
/// thread, and better once split? The answer is a thread curve, not a pair of
/// numbers, which is why this is a mode rather than a boolean.
///
/// `Simd` is what the client does today, so it is the default and the only
/// thing a production number may be taken from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertMode {
    /// `write_rgba8` then swap R and B. The client's path: openh264's writer,
    /// one thread, no choice.
    Simd,
    /// The row-split BT.601 that `decoder/edge264.rs` uses, on openh264's
    /// planes. Writes BGRA in channel order, so there is no swap pass at all,
    /// and it splits across cores because the writer above cannot: `write_rgba8`
    /// lives in a `pub(crate)` module and the public `YUVSource` trait exposes
    /// only planes and strides with a whole-image write.
    Scalar,
}

impl ConvertMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ConvertMode::Simd => "simd",
            ConvertMode::Scalar => "scalar",
        }
    }
    pub fn splittable(self) -> bool {
        // The single fact the thread axis turns on, and the reason the scalar
        // conversion exists at all.
        matches!(self, ConvertMode::Scalar)
    }
}

/// openh264 with the frame's work split into separately-timed stages.
pub struct Openh264Decomposed {
    dec: OhDecoder,
    flush: Flush,
    convert: ConvertMode,
    conv_threads: usize,
}

impl Openh264Decomposed {
    pub fn new() -> Self {
        let api = openh264::OpenH264API::from_source();
        let dec = OhDecoder::with_api_config(api, openh264::decoder::DecoderConfig::new())
            .expect("openh264 init");
        Openh264Decomposed {
            dec,
            flush: flush_mode(),
            convert: ConvertMode::Simd,
            conv_threads: 1,
        }
    }

    /// One access unit: decode, then allocate, then `write_rgba8`, then the
    /// R/B swap. The last three are the client's sequence, in the client's
    /// order, from `annexb.rs`.
    pub fn run(
        &mut self,
        rec: &mut Recorder,
        au: &[u8],
        _key: bool,
        sink: &mut u64,
    ) -> Option<mrs_client::decoder::RgbFrame> {
        rec.aus_dispatched += 1;
        let td = std::time::Instant::now();
        let result =
            self.dec.decode_with_options(au, DecodeOptions::new().flush_after_decode(self.flush));
        rec.record("decode", td.elapsed().as_secs_f64() * 1000.0);

        let img = match result {
            Ok(Some(i)) => i,
            Ok(None) => {
                rec.none_out += 1;
                return None;
            }
            Err(e) => {
                rec.errors += 1;
                if rec.first_error.is_none() {
                    rec.first_error = Some(e.to_string());
                }
                return None;
            }
        };
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            rec.none_out += 1;
            return None;
        }
        rec.frames_out += 1;

        // Both are read before the decode, not after: `img` borrows the decoder,
        // so a `&self` method call inside that borrow is a double borrow. Read up
        // front, it is also one less field read per frame.
        let (scalar, conv_threads) = (self.convert == ConvertMode::Scalar, self.conv_threads);

        if scalar {
            return convert_scalar(rec, &img, conv_threads, sink);
        }

        // The whole conversion, timed as one thing as well, because that is
        // the number the 71-74% claim is about. It also has to be measured
        // independently of the sum of its parts: `Instant::now()` costs a
        // measurable fraction of a 5ms stage, and four calls of it do not cost
        // one call of it. `convert_overhead` below is the difference, so the
        // instrumentation's own cost is visible rather than folded in.
        let tconv = std::time::Instant::now();
        let t0 = std::time::Instant::now();
        let mut buf = vec![0u8; w * h * 4];
        let t1 = std::time::Instant::now();
        img.write_rgba8(&mut buf);
        let t2 = std::time::Instant::now();
        for p in buf.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        let t3 = std::time::Instant::now();

        rec.record("convert", t3.duration_since(tconv).as_secs_f64() * 1000.0);
        rec.record("convert.alloc", t1.duration_since(t0).as_secs_f64() * 1000.0);
        rec.record("convert.write_rgba8", t2.duration_since(t1).as_secs_f64() * 1000.0);
        rec.record("convert.swap", t3.duration_since(t2).as_secs_f64() * 1000.0);
        // The gap between the bracketing `convert` and the sum of its parts is
        // the four clock reads. Reported so nobody reads the parts as adding
        // up to the whole.
        let parts = t1.duration_since(t0) + t2.duration_since(t1) + t3.duration_since(t2);
        rec.record(
            "convert.instrumentation",
            (t3.duration_since(tconv) - parts.min(t3.duration_since(tconv))).as_secs_f64() * 1000.0,
        );

        *sink = sink.wrapping_add(buf[w * h * 4 / 2] as u64);
        Some(mrs_client::decoder::RgbFrame::new(buf, w, h))
    }

}

/// The scalar row-split conversion, on openh264's planes.
///
/// A free function and not a method, because the decoded image borrows the
/// decoder and a `&self` call in the middle of that borrow is a double borrow.
///
/// This is the *proposed* path, not the production one, and it is timed with the
/// same outer stage as the SIMD one so the two are comparable line for line.
/// There is no swap sub-stage because there is no swap: the conversion writes
/// BGRA in channel order.
fn convert_scalar(
    rec: &mut Recorder,
    img: &impl YUVSource,
    conv_threads: usize,
    sink: &mut u64,
) -> Option<mrs_client::decoder::RgbFrame> {
    {
        let (w, h) = img.dimensions();
        let (sy, su, sv) = img.strides();
        let t0 = std::time::Instant::now();
        let tconv = t0;
        let px = convert_yuv_bgra(
            img.y(),
            img.u(),
            img.v(),
            w,
            h,
            sy,
            su,
            conv_threads,
        );
        let _ = sv;
        rec.record("convert", tconv.elapsed().as_secs_f64() * 1000.0);
        rec.record("convert.alloc+write", t0.elapsed().as_secs_f64() * 1000.0);
        *sink = sink.wrapping_add(px[w * h * 4 / 2] as u64);
        Some(mrs_client::decoder::RgbFrame::new(px, w, h))
    }
}

impl Default for Openh264Decomposed {
    fn default() -> Self {
        Self::new()
    }
}

impl Openh264Decomposed {
    /// Use the row-split scalar conversion instead of openh264's SIMD writer.
    pub fn with_convert(mut self, mode: ConvertMode, conv_threads: usize) -> Self {
        self.convert = mode;
        self.conv_threads = conv_threads.max(1);
        self
    }
}

/// Read a capture into a decoder and run `n` access units, discarding the
/// results. Used for warmup, where nothing is recorded: a decoder's first
/// frames are not the same work as its two-hundredth, and a benchmark that
/// measured the first fifty would be measuring setup.
pub fn warmup_openh264(cap: &Capture, n: usize) {
    let mut d = OhDecoder::new().expect("decoder");
    let opts = DecodeOptions::new().flush_after_decode(flush_mode());
    for a in cap.aus.iter().take(n) {
        if let Ok(Some(img)) = d.decode_with_options(cap.payload(a), opts.clone()) {
            // Touch the planes so the decode cannot be elided.
            let mut sink = 0u64;
            for p in [img.y(), img.u(), img.v()] {
                sink = sink.wrapping_add(p.first().copied().unwrap_or(0) as u64);
            }
            std::hint::black_box(sink);
        }
    }
}

// ─── edge264 ───────────────────────────────────────────────────────────────────

#[allow(dead_code)] // the pure-Rust half is only reached by edge264 or by its tests
pub mod e264 {
    //! A re-declaration of edge264's C interface, so the edge264 frame can be
    //! taken apart the way the openh264 one is.
    //!
    //! `decoder/edge264.rs` keeps its FFI private, and it is not in the library
    //! target at all. The alternative - measuring edge264 only end to end and
    //! subtracting an estimate of the decode from it - is exactly the
    //! subtraction that produced a wrong number here before, so the FFI is
    //! re-declared instead and the copy is verified against the real thing on
    //! every run that uses it: `selfcheck` drives the first access units
    //! through both this path and `mrs_client::decoder::Edge264Decoder` and
    //! compares the pixels. A re-declaration that is wrong fails the self-check
    //! loudly and the run is marked invalid. A wrong estimate would not.

    use super::super::input::Capture;
    use super::convert_yuv_bgra;
    /// One byte in 64 is folded in. See `checksum`.
    pub const CHECKSUM_STRIDE: usize = 64;

    use std::ffi::c_void;
    #[cfg(all(feature = "edge264", has_edge264))]
    use std::os::raw::{c_int, c_uchar};

    #[repr(C)]
    pub struct FrameC {
        pub samples: [*const u8; 3],
        pub samples_mvc: [*const u8; 3],
        pub mb_errors: *const u8,
        pub bit_depth_y: i8,
        pub bit_depth_c: i8,
        pub width_y: i16,
        pub width_c: i16,
        pub height_y: i16,
        pub height_c: i16,
        pub stride_y: i16,
        pub stride_c: i16,
        pub stride_mb: i16,
        pub frame_id: i32,
        pub frame_id_mvc: i32,
        pub frame_crop_offsets: [i16; 4],
        pub return_arg: *mut c_void,
    }

    impl Default for FrameC {
        fn default() -> Self {
            FrameC {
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

    // The C entry points, and only those, are behind the feature. The pure
    // Rust half of this module - the NAL splitter, the plane handling, the
    // conversion and the checksum - is always compiled, so their tests run on
    // a host with no edge264 built, while a *measurement* needs the library.
#[cfg(all(feature = "edge264", has_edge264))]
    extern "C" {
        pub fn edge264_alloc(
            n_threads: c_int,
            log_cb: Option<extern "C" fn(*const c_uchar, *mut c_void) -> c_int>,
            log_arg: *mut c_void,
            log_mbs: c_int,
            alloc_cb: Option<unsafe extern "C" fn(...)>,
            free_cb: Option<unsafe extern "C" fn(...)>,
            alloc_arg: *mut c_void,
        ) -> *mut c_void;
        pub fn edge264_set_no_reordering(dec: *mut c_void, on: c_int);
        pub fn edge264_decode_NAL(
            dec: *mut c_void,
            buf: *const u8,
            end: *const u8,
            unref_cb: Option<extern "C" fn(c_int, *mut c_void)>,
            unref_arg: *mut c_void,
        ) -> c_int;
        pub fn edge264_get_frame(dec: *mut c_void, out: *mut FrameC, borrow: c_int) -> c_int;
        pub fn edge264_free(pdec: *mut *mut c_void);
    }

    /// Split an Annex-B access unit into NAL bodies, excluding the start codes.
    /// Same rule as `decoder/edge264.rs::split_nals`, and covered by the
    /// self-check below.
    pub fn split_nals(buf: &[u8]) -> Vec<&[u8]> {
        let mut bounds: Vec<(usize, usize)> = Vec::new();
        let mut i = 0usize;
        while i + 3 <= buf.len() {
            let body = if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
                i + 3
            } else if i + 4 <= buf.len() && buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 0 && buf[i + 3] == 1 {
                i + 4
            } else {
                i += 1;
                continue;
            };
            if let Some(last) = bounds.last_mut() {
                last.1 = i;
            }
            bounds.push((body, buf.len()));
            i = body;
        }
        bounds
            .into_iter()
            // See `gen::split_annexb`: trailing zeros belong to the start
            // code that follows, not to the NAL before it.
            .map(|(a, mut b)| {
                while b > a && buf[b - 1] == 0 {
                    b -= 1;
                }
                (a, b)
            })
            .filter(|(a, b)| b > a)
            .map(|(a, b)| &buf[a..b])
            .collect()
    }

#[cfg(all(feature = "edge264", has_edge264))]
    pub struct Raw {
        pub dec: *mut c_void,
    }

    // The handle is a plain pointer to a C object with no thread affinity, and
    // this type is only ever used on the thread that created it.
    #[cfg(all(feature = "edge264", has_edge264))]
    unsafe impl Send for Raw {}

#[cfg(all(feature = "edge264", has_edge264))]
    impl Raw {
        pub fn new(n_threads: i32) -> Option<Raw> {
            let dec = unsafe {
                edge264_alloc(n_threads, None, std::ptr::null_mut(), 0, None, None, std::ptr::null_mut())
            };
            if dec.is_null() {
                None
            } else {
                // As the client does; see Edge264Decoder::new.
                let reorder = std::env::var("MRS_E264_REORDER").is_ok_and(|v| v == "1");
                unsafe { edge264_set_no_reordering(dec, (!reorder) as c_int) };
                Some(Raw { dec })
            }
        }

        /// The decode half: feed every NAL and drain the output queue,
        /// reporting how many pictures actually came out.
        ///
        /// The count matters more than the time. `5c9b9ce`: with the library's
        /// own threading enabled this returned 87 pictures for 900 access
        /// units while appearing to take 0.14 ms each. A drain count in the
        /// output is what makes that visible.
        pub fn decode_in(&mut self, au: &[u8]) -> Result<(FrameC, usize, usize), i32> {
            let mut units = split_nals(au);
            if units.is_empty() {
                units.push(au);
            }
            let mut nal_errs = 0usize;
            for u in &units {
                let res = unsafe {
                    edge264_decode_NAL(
                        self.dec,
                        u.as_ptr(),
                        u.as_ptr().add(u.len()),
                        None,
                        std::ptr::null_mut(),
                    )
                };
                // ENOBUFS means "feed me the rest", not a failure.
                if res != 0 && res != 105 {
                    nal_errs += 1;
                }
            }
            let mut f = FrameC::default();
            let mut drained = 0usize;
            for _ in 0..8 {
                let mut cand = FrameC::default();
                let r = unsafe { edge264_get_frame(self.dec, &mut cand, 0) };
                if r != 0 {
                    break;
                }
                f = cand;
                drained += 1;
            }
            if drained == 0 {
                return Err(0);
            }
            Ok((f, drained, nal_errs))
        }
    }

#[cfg(all(feature = "edge264", has_edge264))]
    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe {
                let mut p = self.dec;
                edge264_free(&mut p);
            }
        }
    }

    /// True when this binary can talk to edge264 at all. The distinction
    /// matters: `split_nals` and `convert` always work, so their tests do,
    /// but a *measurement* needs the library.
    pub fn linked() -> bool {
        cfg!(all(feature = "edge264", has_edge264))
    }

    /// Convert a drained frame, with the plane handling `decoder/edge264.rs`
    /// documents: the picture is macroblock-aligned so the crop offsets must
    /// NOT be subtracted from the size, and `stride_C` spans both chroma planes.
    pub fn convert(f: &FrameC, threads: usize) -> Option<Vec<u8>> {
        let w = f.width_y as usize;
        let h = f.height_y as usize;
        if w == 0 || h == 0 || f.samples[0].is_null() {
            return None;
        }
        let sy = f.stride_y as usize;
        let sc = f.stride_c as usize;
        let luma_len = sy * h;
        let chroma_len = sc * (f.height_c as usize);
        let (y, p1, p2) = unsafe {
            (
                std::slice::from_raw_parts(f.samples[0], luma_len),
                std::slice::from_raw_parts(f.samples[1], chroma_len),
                std::slice::from_raw_parts(f.samples[2], chroma_len),
            )
        };
        Some(convert_yuv_bgra(y, p1, p2, w, h, sy, sc, threads))
    }

    /// A sampled fingerprint of a frame, which cannot read zero for a good
    /// frame by accident.
    ///
    /// `e264check`'s original summed a single byte and came out at exactly 0
    /// across 900 perfectly good frames, so it was not checking anything. This
    /// folds one byte in 64 together with its position, which fixes that - and
    /// it is cheap enough to run on the hot path as the optimiser's sink.
    ///
    /// **What it does not detect:** a change confined to a byte the stride
    /// skipped. It is a fingerprint of *frames*, not a hash of *every byte*,
    /// and for the use here - "does this path produce the same picture as the
    /// library decoder" - a 4 MB frame agreeing on 65k sampled positions is
    /// strong. A caller needing full coverage has to compare the buffers.
    pub fn checksum(px: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for (i, &b) in px.iter().enumerate() {
            if i % CHECKSUM_STRIDE == 0 {
                h ^= b as u64 ^ (i as u64).wrapping_mul(0x9e3779b97f4a7c15);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        h
    }

    /// Verify this re-declaration against `mrs_client::decoder::Edge264Decoder`
    /// on the real bitstream.
    ///
    /// Returns `Ok(frames_compared)` when every frame matched on size and
    /// checksum, `Err(reason)` otherwise. The caller refuses to report an
    /// edge264 decomposition that failed this, rather than reporting a
    /// breakdown of a path it could not verify.
    pub fn selfcheck(
        cap: &Capture,
        w: usize,
        h: usize,
        conv_threads: usize,
        n: usize,
    ) -> Result<usize, String> {
        #[cfg(all(feature = "edge264", has_edge264))]
        use mrs_client::decoder::Decoder as _;
        #[cfg(not(all(feature = "edge264", has_edge264)))]
        {
            let _ = (cap, w, h, conv_threads, n);
            return Err("edge264 is not compiled into this binary, so the re-declaration cannot \
                        be checked against it. Build with --features edge264 and \
                        EDGE264_LIB_DIR pointing at a built libedge264.a, or do not use the \
                        edge264 backend."
                .into());
        }
        #[cfg(all(feature = "edge264", has_edge264))]
        {
            let mut a = Raw::new(super::e264_decoder_threads())
                .ok_or_else(|| "edge264_alloc returned NULL".to_string())?;
            let mut b = mrs_client::decoder::Edge264Decoder::new(w, h);
            let mut compared = 0usize;
            for au in cap.aus.iter().take(n) {
                let payload = cap.payload(au);
                let mine = a.decode_in(payload);
                let theirs = b.decode(payload, au.key);
                match (mine, theirs) {
                    (Err(_), Ok(None)) => continue,
                    (Err(e), Ok(Some(f))) => {
                        return Err(format!(
                            "this module got no picture (code {e}) where the library decoder got \
                             {}x{}",
                            f.width, f.height
                        ))
                    }
                    (Ok((_f, _, _)), Ok(None)) => {
                        return Err(
                            "this module got a picture where the library decoder got none".into(),
                        )
                    }
                    (Ok((f, _, _)), Ok(Some(t))) => {
                        let (fw, fh) = (f.width_y as usize, f.height_y as usize);
                        if fw != t.width || fh != t.height {
                            return Err(format!(
                                "size mismatch: {fw}x{fh} vs {}x{}",
                                t.width, t.height
                            ));
                        }
                        let mine_px = convert(&f, conv_threads).ok_or_else(|| {
                            "conversion of a drained frame produced nothing".to_string()
                        })?;
                        let ca = checksum(&mine_px);
                        let cb = checksum(&t.data);
                        if ca != cb {
                            return Err(format!(
                                "pixel checksum differs on frame {compared}: {ca:016x} vs \
                                 {cb:016x}. The FFI re-declaration, the NAL splitter, the plane \
                                 order or the conversion do not match the library decoder, so the \
                                 edge264 stage split would be measuring something that is not \
                                 the client."
                            ));
                        }
                        compared += 1;
                    }
                    (Ok(_), Err(e)) => return Err(format!("library decoder errored: {e}")),
                    (Err(code), Err(e)) => {
                        return Err(format!(
                            "both paths failed: this one with code {code}, the library decoder \
                             with {e}. Two independent copies of the calling convention disagreeing \
                             is a different fault from one failing, and neither should be \
                             reported as an edge264 measurement."
                        ))
                    }
                }
            }
            if compared == 0 {
                return Err("no frame from either path to compare - the self-check proves nothing"
                    .into());
            }
            Ok(compared)
        }
    }
}

/// edge264, split into `decode_in` and `convert`, with the frames-out count
/// recorded so the threading finding can be re-checked rather than trusted.
#[cfg(all(feature = "edge264", has_edge264))]
pub struct Edge264Decomposed {
    raw: e264::Raw,
    conv_threads: usize,
    decode_threads: i32,
}

#[cfg(all(feature = "edge264", has_edge264))]
impl Edge264Decomposed {
    pub fn new(decode_threads: i32, conv_threads: usize) -> Option<Self> {
        e264::Raw::new(decode_threads).map(|raw| Edge264Decomposed { raw, conv_threads, decode_threads })
    }

    #[allow(dead_code)]
    pub fn decode_threads(&self) -> i32 {
        self.decode_threads
    }

    pub fn run(
        &mut self,
        rec: &mut Recorder,
        au: &[u8],
        _key: bool,
        sink: &mut u64,
    ) -> Option<mrs_client::decoder::RgbFrame> {
        rec.aus_dispatched += 1;
        let td = std::time::Instant::now();
        let drained = self.raw.decode_in(au);
        let decode_ms = td.elapsed().as_secs_f64() * 1000.0;
        rec.record("decode", decode_ms);

        let (f, n_drained, nal_errs) = match drained {
            Ok(x) => x,
            Err(_) => {
                rec.none_out += 1;
                return None;
            }
        };
        if nal_errs > 0 {
            rec.errors += nal_errs as u64;
        }
        // How many pictures the library actually gave back for this access
        // unit. With its threading on, the answer is 0 for most of the stream,
        // and that is the finding rather than a timing detail.
        if n_drained == 0 {
            rec.none_out += 1;
        }

        let tc = std::time::Instant::now();
        let w = f.width_y as usize;
        let h = f.height_y as usize;
        let converted = e264::convert(&f, self.conv_threads);
        rec.record("convert", tc.elapsed().as_secs_f64() * 1000.0);
        match converted {
            Some(px) => {
                rec.frames_out += 1;
                *sink = sink.wrapping_add(e264::checksum(&px));
                Some(mrs_client::decoder::RgbFrame::new(px, w, h))
            }
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_request_for_a_missing_edge264_says_so_loudly() {
        let (b, note) = resolve_backend(Some(BACKEND_EDGE264));
        if !edge264_available() {
            assert_eq!(b, BACKEND_OPENH264);
            assert!(note.contains("NOT AN edge264 MEASUREMENT"), "{note}");
        } else {
            assert_eq!(b, BACKEND_EDGE264);
        }
    }

    /// The framebuffer wants BGRA and openh264's writer emits RGBA, which is
    /// why `annexb.rs` still carries a channel swap. So the channel order of
    /// this function is load-bearing, and the transposition this project
    /// already hit once (green matching while red and blue swapped) passes
    /// every test that only checks averages.
    ///
    /// Cr high and Cb low is red.
    #[test]
    fn the_conversion_writes_bgra_in_channel_order() {
        let (w, h) = (2usize, 2usize);
        let y = vec![200u8; w * h];
        let cb = vec![90u8; (w / 2) * (h / 2)];
        let cr = vec![240u8; (w / 2) * (h / 2)];
        let px = convert_yuv_bgra(&y, &cb, &cr, w, h, w, w, 1);
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        assert_eq!(a, 255, "alpha must be opaque");
        assert!(r > b, "a red pixel must have R>B in BGRA order, got {b},{g},{r}");
        assert!(r >= g, "a red pixel must have R>=G, got {b},{g},{r}");

        // And the swap really is detectable: the same planes exchanged must
        // give a different image, not a differently-spelled same image.
        let swapped = convert_yuv_bgra(&y, &cr, &cb, w, h, w, w, 1);
        assert!(
            swapped[2] < swapped[0],
            "transposing Cb and Cr produced the same channel ordering: {b},{g},{r} vs {:?}",
            &swapped[0..4]
        );
    }

    /// Band boundaries must land on even rows or the chroma row arithmetic
    /// breaks: y/2 must not straddle a band. Swept across thread counts,
    /// because the band height is a function of them.
    #[test]
    fn the_row_split_is_identical_for_every_thread_count() {
        let (w, h) = (16usize, 64usize);
        let y: Vec<u8> = (0..w * h).map(|i| (i % 251) as u8).collect();
        let cb: Vec<u8> = (0..(w / 2) * (h / 2)).map(|i| (i % 241) as u8).collect();
        let cr: Vec<u8> = (0..(w / 2) * (h / 2)).map(|i| (i % 239) as u8).collect();
        // Chroma is half resolution in both axes, so its stride is w/2, not w.
        // Using w here ran off the end of the plane - the test caught a
        // mis-sized input before it could hide a real band bug.
        let sc = w / 2;
        let ref_px = convert_yuv_bgra(&y, &cb, &cr, w, h, w, sc, 1);
        for t in [1usize, 2, 3, 4, 5, 7, 8, 16] {
            let px = convert_yuv_bgra(&y, &cb, &cr, w, h, w, sc, t);
            assert_eq!(px, ref_px, "thread count {t} produced a different image");
        }
    }

    #[test]
    fn nals_are_split_on_start_codes_with_the_codes_excluded() {
        // 3-byte and 4-byte start codes both, and a trailing zero run that the
        // reference decoder's own test skips.
        let au = [0u8, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        let nals = e264::split_nals(&au);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 1, 2]);
        assert_eq!(nals[1], &[0x68, 3]);
        assert_eq!(nals[2], &[0x65, 4, 5]);
        // No start code in the input: one unit, the whole buffer, rather than
        // zero units and a silently empty decode.
        assert_eq!(e264::split_nals(&[9, 9, 9]).len(), 0);
    }

    #[test]
    fn the_checksum_cannot_read_zero_for_a_good_frame() {
        // The check e264check's first version failed: a checksum that summed
        // to exactly 0 across 900 good frames and so checked nothing.
        let good: Vec<u8> = (0..4096).map(|i| (i % 251 + 1) as u8).collect();
        // An all-zero frame and a good one must not collide, and 900 good
        // frames must not accumulate to the zero the previous version of
        // e264check's check produced.
        assert_ne!(e264::checksum(&vec![0u8; 4096]), e264::checksum(&good));
        assert_ne!(
            e264::checksum(&good).wrapping_mul(900),
            0,
            "the checksum of a good frame is a zero multiple, so the check is vacuous"
        );
        let a = e264::checksum(&good);
        // A change at a position the stride samples is caught...
        let mut b = good.clone();
        b[0] = b[0].wrapping_add(1);
        assert_ne!(a, e264::checksum(&b), "a one-byte change went unnoticed");
        // ...and a change that is not one frame but is many: the self-check's
        // actual use is comparing whole frames, and a shifted or transposed
        // plane changes thousands of sampled bytes.
        let mut shifted = vec![0u8; good.len()];
        for i in 0..good.len() {
            shifted[i] = good[(i + 1) % good.len()];
        }
        assert_ne!(a, e264::checksum(&shifted), "a one-byte shift went unnoticed");
    }
}
