//! H.264 Annex-B decoder backed by the `openh264` crate (C library built from source).
//!
//! Converts decoded YUV420 frames to BGRA (matching the Linux framebuffer pixel order)
//! so the display can write them directly without further conversion.

use openh264::decoder::{Decoder as OpenH264Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;

use super::{DecodeError, Decoder, RgbFrame};

pub struct AnnexBDecoder {
    width: usize,
    height: usize,
    inner: Option<OpenH264Decoder>,
    convert: super::yuv::Converter,
}

impl AnnexBDecoder {
    pub fn new(width: usize, height: usize) -> Self {
        AnnexBDecoder {
            width,
            height,
            inner: None,
            convert: super::yuv::Converter::new(),
        }
    }

    fn ensure_decoder(&mut self) -> Result<&mut OpenH264Decoder, DecodeError> {
        if self.inner.is_none() {
            // Flush-after-every-decode is openh264-rust's default. It is also
            // the crate's own documented hazard: "flushing when you shouldn't
            // have, although we cannot exactly tell you when that is." With a
            // live paced stream the decoder is being asked to force a picture
            // out on every single AU, which is what a 16fps source with a
            // periodic IDR does not want.
            //
            // None of this was the original bug - the FPS report draining the
            // decode counters is - but it is a real and separately suspicious
            // default sitting on the hot path.
            let api = openh264::OpenH264API::from_source();
            // MRS_FLUSH=auto|flush|noflush, so the three behaviours can be
            // compared on the live stream without a rebuild per trial.
            let flush = match std::env::var("MRS_FLUSH").as_deref() {
                Ok("flush") => Flush::Flush,
                Ok("auto") => Flush::Auto,
                _ => Flush::NoFlush,
            };
            let config = DecoderConfig::new().flush_after_decode(flush);
            self.inner = Some(
                OpenH264Decoder::with_api_config(api, config)
                    .map_err(|_| DecodeError::Unsupported("openh264 init"))?,
            );
        }
        Ok(self.inner.as_mut().expect("decoder created above"))
    }
}

// Read once: these sit on the path of every frame.
static TRACE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("MRS_TRACE").is_some());
static DUMP: std::sync::LazyLock<Option<std::ffi::OsString>> = std::sync::LazyLock::new(|| std::env::var_os("MRS_DUMP"));

thread_local! {
    /// Opened lazily on first use, so a run without MRS_DUMP touches no files.
    static DUMP_FILE: std::cell::RefCell<Option<std::fs::File>> =
        const { std::cell::RefCell::new(None) };
}

impl Decoder for AnnexBDecoder {
    fn decode(&mut self, nal: &[u8], _keyframe: bool) -> Result<Option<RgbFrame>, DecodeError> {
        // Diagnostic trace of what actually reaches the decoder, so it can be
        // compared byte-for-byte against a capture. Enabled only when MRS_TRACE
        // is set, because this is the live hot path.
        //
        // This exists because "the same bytes decode live and fail from a file"
        // has resisted every explanation so far - same call, same constructor,
        // same bytes by inspection, flush and pacing both ruled out. The only
        // thing left is to stop asserting the bytes are the same and measure it.
        static SEQ: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);
        let tracing = *TRACE;
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if tracing && seq < 12 {
            // FNV-1a: no dependency, and enough to compare against a capture.
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in nal {
                h ^= b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            log::info!(
                "[TRACE] au={seq} key={_keyframe} len={} fnv={h:016x} first16={:02x?} last16={:02x?}",
                nal.len(),
                &nal[..16.min(nal.len())],
                &nal[nal.len().saturating_sub(16)..]
            );
        }
        // Dump exactly what reached the decoder, in the same MRSR framing
        // capstream writes. This exists so a capture can be produced by the
        // process that is known to decode it, which removes the separate capture
        // tool from the comparison entirely: if this file replays and a
        // capstream file does not, the bug is in the capture tool, not in the
        // decoder, the framing or the stream.
        if let Some(path) = DUMP.as_ref() {
            let mut rec = Vec::with_capacity(20 + nal.len());
            rec.extend_from_slice(b"MRSR");
            rec.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            rec.push(u8::from(_keyframe));
            rec.extend_from_slice(&[0u8; 7]);
            rec.extend_from_slice(nal);
            DUMP_FILE.with(|cell| {
                use std::io::Write;
                let mut b = cell.borrow_mut();
                if b.is_none() {
                    match std::fs::File::create(path) {
                        Ok(f) => {
                            log::info!("[MRS 43] dumping access units to {path:?}");
                            *b = Some(f);
                        }
                        Err(e) => {
                            log::error!("MRS_DUMP create {path:?}: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                if let Some(f) = b.as_mut() {
                    if f.write_all(&rec).is_err() {
                        log::error!("dump write failed");
                    }
                    let _ = f.flush();
                }
            });
        }

        self.ensure_decoder()?;
        let AnnexBDecoder { inner, convert, .. } = self;
        let decoder = inner.as_mut().expect("created above");
        // Time the decode call and record *which outcome it had*. A call that
        // yields a picture and a call that yields nothing are different work;
        // averaging them together is how a decoder that never actually decoded
        // anything came to be reported as costing 110ms a frame.
        let t0 = std::time::Instant::now();
        let result = decoder.decode(nal);
        let elapsed = t0.elapsed().as_nanos() as u64;
        // How far we are from the last recovery point. H.264 can legitimately
        // fail every inter-predicted frame after a missing reference, right up
        // to the next IDR, so "this errored" means very little without it: an
        // error one frame after an IDR is a different problem from one five
        // hundred frames downstream.
        static DSEQ: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);
        static LAST_IDR: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);
        let seq = DSEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if _keyframe {
            LAST_IDR.store(seq, std::sync::atomic::Ordering::Relaxed);
        }
        let frame = match result {
            Ok(f) => f,
            Err(e) => {
                let since = seq
                    .wrapping_sub(LAST_IDR.load(std::sync::atomic::Ordering::Relaxed));
                let nal_type = nal
                    .windows(4)
                    .position(|w| w == [0, 0, 0, 1])
                    .map(|i| nal.get(i + 4).map(|b| b & 0x1f).unwrap_or(0))
                    .unwrap_or(0);
                crate::timing::record_decode_err(elapsed);
                // MRS_TRACE_ALL lifts the 12-frame cap on error reporting, so
                // a run can be checked end to end instead of only its opening
                // frames. The cap exists because the success trace is on the
                // hot path; errors are not, and the ones worth finding are the
                // late ones.
                let trace_all = std::env::var_os("MRS_TRACE_ALL").is_some();
                if trace_all || std::env::var_os("MRS_TRACE").is_some() {
                    log::info!(
                        "[ERR] seq={seq} since_idr={since} key={_keyframe} len={} \
                         first_nal_type={nal_type} elapsed={:.1}ms: {e}",
                        nal.len(),
                        elapsed as f64 / 1e6
                    );
                }
                return Ok(None);
            }
        };
        let Some(yuv) = frame else {
            crate::timing::record_decode_none(elapsed);
            return Ok(None);
        };
        crate::timing::record_decode_some(elapsed, nal.len());

        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 {
            // Recorded, because this used to be a silent return and that is
            // exactly what made it cost an afternoon.
            //
            // openh264 hands back a buffer whose reported size is zero for
            // frames it consumed but did not turn into a picture. Returning
            // None here without counting meant 131 of every 135 frames
            // dispatched to the decoder simply vanished: "decode 4/135",
            // "dropped 0", "late 0", nothing anywhere accounting for them.
            // The pipeline was not slow, it was discarding almost everything
            // it was fed and the counters all pointed somewhere else.
            crate::timing::record_decode_zero_sized();
            return Ok(None);
        }

        // The client's own converter, straight to BGRA: openh264's writer emits RGBA, which took
        // a second pass over the frame to swap, runs on one core only, and allocated 4.2 MB per
        // frame. On the 32-bit Macs (this is their decoder) conversion was most of the frame.
        let (sy, sc, _) = yuv.strides();
        let planes = super::yuv::Planes { y: yuv.y(), cb: yuv.u(), cr: yuv.v(), stride_y: sy, stride_c: sc };
        Ok(Some(convert.frame(planes, w, h)))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {
        self.inner = None;
    }
}
