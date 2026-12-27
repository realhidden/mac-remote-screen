//! 4:2:0 -> 32-bit pixel conversion, one row at a time.
//!
//! This is the client's single largest cost: measured on the appliance with
//! `mrsbench micro`, 14 ms of a 19 ms frame at 1366x768, against 5.7 ms for the
//! decode itself. The loop it replaces was a per-pixel scalar body with three
//! bounds-checked loads and four byte stores, roughly 95 cycles a pixel.
//!
//! The arithmetic is exactly the old loop's, and the SSE2 path is bit-identical
//! to the scalar one (the tests compare every byte). That matters more than it
//! sounds: a previous hand-written SSE2 attempt produced horizontal stripes and
//! a zeroed alpha channel, and nobody could say which part was wrong.
//!
//! Output bytes per pixel, in memory order:
//!   0 (blue):  (298*(Y-16) + 516*Cb + 128) >> 8
//!   1 (green): (298*(Y-16) - 100*Cb - 208*Cr + 128) >> 8
//!   2 (red):   (298*(Y-16) + 409*Cr + 128) >> 8
//!   3: 255
//! each clamped to 0..=255, Cb and Cr centred on 128. Limited-range BT.601, which is what the
//! Mac side asks its encoder for (H264Encoder.swift).
//!
//! These weights sat on the wrong planes until 2026-12: blue got red's 409 and the caller
//! swapped the planes to compensate, so hues were roughly right and every saturated colour was
//! off (pure blue showed as 199). `primaries_come_out_right` pins it.

use super::{RgbFrame, Rows};
use crate::atomic64::AtomicU64;
use std::sync::atomic::Ordering;

/// Convert one row. `y` has at least `w` samples, `a` (Cb) and `b` (Cr) at least
/// `(w + 1) / 2`, and `out` exactly `w * 4` bytes.
pub fn convert_row(y: &[u8], a: &[u8], b: &[u8], out: &mut [u8], w: usize) {
    let y = &y[..w];
    let a = &a[..(w + 1) / 2];
    let b = &b[..(w + 1) / 2];
    let out = &mut out[..w * 4];
    // SSE2 is part of the x86_64 baseline, so there is nothing to detect there;
    // 32-bit x86 (the Core Solo/Duo Macs) may not have it, so ask.
    #[cfg(target_arch = "x86_64")]
    let done = unsafe { sse2::convert(y, a, b, out, w) };
    #[cfg(target_arch = "x86")]
    let done = if is_x86_feature_detected!("sse2") { unsafe { sse2::convert(y, a, b, out, w) } } else { 0 };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    let done = 0;
    scalar(&y[done..], &a[done / 2..], &b[done / 2..], &mut out[done * 4..], w - done);
}

/// A 4:2:0 picture's planes. `stride_c` is the row stride of both chroma planes.
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub y: &'a [u8],
    pub cb: &'a [u8],
    pub cr: &'a [u8],
    pub stride_y: usize,
    pub stride_c: usize,
}

/// How many threads a frame's conversion is split across: the core count, capped at 8.
/// Override with MRS_CONV_THREADS.
pub fn threads() -> usize {
    if let Some(n) = std::env::var("MRS_CONV_THREADS").ok().and_then(|v| v.parse::<usize>().ok()) {
        return n.max(1);
    }
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8)
}

/// Convert a whole frame into `out` (`w * h * 4` bytes), split into row bands. The calling
/// thread takes the last band, so one thread means no spawn and two mean one.
pub fn convert_frame(p: Planes, out: &mut [u8], w: usize, h: usize, threads: usize) {
    convert_rows(p, out, w, h, threads, |_| true);
}

/// `convert_frame` for the row pairs `wanted` says; the others are left as they are in `out`.
fn convert_rows(p: Planes, out: &mut [u8], w: usize, h: usize, threads: usize, wanted: impl Fn(usize) -> bool + Sync) {
    let wanted = &wanted;
    let row_bytes = w * 4;
    // Even, so no band starts in the middle of a chroma row.
    let rows = (h.div_ceil(threads.max(1)) + 1).max(2) & !1;
    let band = move |r0: usize, dst: &mut [u8]| {
        for (j, row) in dst.chunks_exact_mut(row_bytes).enumerate() {
            if !wanted((r0 + j) / 2) {
                continue;
            }
            let c = (r0 + j) / 2 * p.stride_c;
            convert_row(&p.y[(r0 + j) * p.stride_y..], &p.cb[c..], &p.cr[c..], row, w);
        }
    };
    std::thread::scope(|s| {
        let mut bands = out[..h * row_bytes].chunks_mut(rows * row_bytes).enumerate().peekable();
        while let Some((i, dst)) = bands.next() {
            if bands.peek().is_some() {
                s.spawn(move || band(i * rows, dst));
            } else {
                band(i * rows, dst);
            }
        }
    });
}

/// Turns decoded pictures into frames, converting only what changed.
///
/// Most of a desktop stands still from one frame to the next, and what the encoder skipped
/// decodes to the very same samples. Comparing 4:2:0 rows with the previous picture reads 3 MB
/// at 1366x768; converting them all writes 4.2 MB, and finding out afterwards, in `present`,
/// that most were unchanged read another 8.4.
pub struct Converter {
    threads: usize,
    size: (usize, usize),
    stream: u64,
    seq: u32,
    changed_at: Vec<u32>,
    /// The previous picture, rows packed.
    y: Vec<u8>,
    cb: Vec<u8>,
    cr: Vec<u8>,
}

impl Converter {
    pub fn new() -> Self {
        Converter {
            threads: threads(), size: (0, 0), stream: 0, seq: 0,
            changed_at: Vec::new(), y: Vec::new(), cb: Vec::new(), cr: Vec::new(),
        }
    }

    pub fn frame(&mut self, p: Planes, w: usize, h: usize) -> RgbFrame {
        static STREAMS: AtomicU64 = AtomicU64::new(1);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if self.size != (w, h) {
            self.size = (w, h);
            self.stream = STREAMS.fetch_add(1, Ordering::Relaxed);
            self.seq = 0;
            // Changed in the first frame, whatever the comparison below says.
            self.changed_at = vec![1; ch];
            self.y = vec![0; w * h];
            self.cb = vec![0; cw * ch];
            self.cr = vec![0; cw * ch];
        }
        self.seq += 1;
        for r in 0..ch {
            let c = r * p.stride_c..r * p.stride_c + cw;
            let mut changed = update(&mut self.cb[r * cw..(r + 1) * cw], &p.cb[c.clone()]);
            changed |= update(&mut self.cr[r * cw..(r + 1) * cw], &p.cr[c]);
            for l in 2 * r..(2 * r + 2).min(h) {
                changed |= update(&mut self.y[l * w..(l + 1) * w], &p.y[l * p.stride_y..l * p.stride_y + w]);
            }
            if changed {
                self.changed_at[r] = self.seq;
            }
        }

        let mut f = super::pool::take(w, h, self.stream);
        let mut rows = f.rows.take().unwrap_or(Rows { stream: self.stream, seq: 0, changed_at: Vec::new() });
        let have = rows.seq;
        let stale = self.changed_at.iter().filter(|&&at| at > have).count();
        // Below about an eighth of a megapixel, starting threads costs more than they save.
        let threads = if stale * 2 * w < 128 * 1024 { 1 } else { self.threads };
        convert_rows(p, &mut f.data, w, h, threads, |r| self.changed_at[r] > have);
        rows.seq = self.seq;
        rows.changed_at.clone_from(&self.changed_at);
        f.rows = Some(rows);
        f
    }
}

/// Make `old` equal to `new`; whether it was not already.
#[inline]
fn update(old: &mut [u8], new: &[u8]) -> bool {
    if rows_equal(old, new) {
        return false;
    }
    old.copy_from_slice(new);
    true
}

/// Whether two rows are identical. Compared in 64-byte blocks folded with OR of
/// XORs, which the compiler vectorises; a byte-wise `memcmp` from libc is not a
/// given on every target this runs on.
#[inline]
pub fn rows_equal(a: &[u8], b: &[u8]) -> bool {
    #[cfg(has_avcodec)]
    if let Some(same) = super::avcodec::equal(a, b) {
        return same;
    }
    if a.len() != b.len() {
        return false;
    }
    let mut ca = a.chunks_exact(64);
    let mut cb = b.chunks_exact(64);
    for (x, y) in (&mut ca).zip(&mut cb) {
        let mut acc = 0u64;
        for i in 0..8 {
            let p = u64::from_ne_bytes(x[i * 8..i * 8 + 8].try_into().unwrap());
            let q = u64::from_ne_bytes(y[i * 8..i * 8 + 8].try_into().unwrap());
            acc |= p ^ q;
        }
        if acc != 0 {
            return false;
        }
    }
    ca.remainder() == cb.remainder()
}

#[inline(always)]
fn clamp8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// The reference. `done` above is always even, so chroma stays aligned.
pub fn scalar(y: &[u8], a: &[u8], b: &[u8], out: &mut [u8], w: usize) {
    for x in 0..w {
        let yy = 298 * (y[x] as i32 - 16);
        let aa = a[x / 2] as i32 - 128;
        let bb = b[x / 2] as i32 - 128;
        let o = &mut out[x * 4..x * 4 + 4];
        o[0] = clamp8((yy + 516 * aa + 128) >> 8);
        o[1] = clamp8((yy - 100 * aa - 208 * bb + 128) >> 8);
        o[2] = clamp8((yy + 409 * bb + 128) >> 8);
        o[3] = 255;
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod sse2 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    /// Converts the largest multiple of 16 pixels and returns how many.
    ///
    /// Everything is done in exact i32 via `pmaddwd`, which multiplies i16
    /// pairs and sums each pair into an i32 - so a three-term sum is two
    /// interleaved pairs, and there is no fixed-point approximation to drift
    /// from the scalar result. The clamp is the saturation in the two packs.
    #[target_feature(enable = "sse2")]
    pub unsafe fn convert(y: &[u8], a: &[u8], b: &[u8], out: &mut [u8], w: usize) -> usize {
        let n = w / 16 * 16;
        let zero = _mm_setzero_si128();
        let c16 = _mm_set1_epi16(16);
        let c128 = _mm_set1_epi16(128);
        let round = _mm_set1_epi32(128);
        let alpha = _mm_set1_epi8(-1);
        // (Y', A) . (298, 516)            -> byte 0
        let k0 = _mm_set1_epi32((516 << 16) | 298);
        // (Y', G2) . (298, 2), G2 = -50A - 104B, which fits i16 where the
        // unhalved -100A - 208B (up to 39424) would not -> byte 1
        let k1 = _mm_set1_epi32((2 << 16) | 298);
        // (Y', B) . (298, 409)            -> byte 2
        let k2 = _mm_set1_epi32((409 << 16) | 298);
        let m50 = _mm_set1_epi16(-50);
        let m104 = _mm_set1_epi16(-104);

        let mut x = 0;
        while x < n {
            let yv = _mm_loadu_si128(y.as_ptr().add(x) as *const __m128i);
            let av = _mm_loadl_epi64(a.as_ptr().add(x / 2) as *const __m128i);
            let bv = _mm_loadl_epi64(b.as_ptr().add(x / 2) as *const __m128i);
            // 8 chroma samples as i16, centred.
            let a16 = _mm_sub_epi16(_mm_unpacklo_epi8(av, zero), c128);
            let b16 = _mm_sub_epi16(_mm_unpacklo_epi8(bv, zero), c128);
            let g16 = _mm_add_epi16(_mm_mullo_epi16(a16, m50), _mm_mullo_epi16(b16, m104));
            // 16 luma samples as i16, minus 16 (range -16..239).
            let ylo = _mm_sub_epi16(_mm_unpacklo_epi8(yv, zero), c16);
            let yhi = _mm_sub_epi16(_mm_unpackhi_epi8(yv, zero), c16);

            // One channel for all 16 pixels: 4 x i32 quarters, packed to u8.
            let chan = |c16v: __m128i, k: __m128i| -> __m128i {
                // Duplicate each chroma sample for the two pixels it covers.
                let clo = _mm_unpacklo_epi16(c16v, c16v); // pixels 0..7
                let chi = _mm_unpackhi_epi16(c16v, c16v); // pixels 8..15
                let q = |yy: __m128i, cc: __m128i, hi: bool| -> __m128i {
                    let pair = if hi { _mm_unpackhi_epi16(yy, cc) } else { _mm_unpacklo_epi16(yy, cc) };
                    _mm_srai_epi32(_mm_add_epi32(_mm_madd_epi16(pair, k), round), 8)
                };
                let p0 = _mm_packs_epi32(q(ylo, clo, false), q(ylo, clo, true));
                let p1 = _mm_packs_epi32(q(yhi, chi, false), q(yhi, chi, true));
                _mm_packus_epi16(p0, p1)
            };
            let c0 = chan(a16, k0);
            let c1 = chan(g16, k1);
            let c2 = chan(b16, k2);

            // Interleave to [c0 c1 c2 ff] per pixel.
            let lo01 = _mm_unpacklo_epi8(c0, c1);
            let hi01 = _mm_unpackhi_epi8(c0, c1);
            let lo2a = _mm_unpacklo_epi8(c2, alpha);
            let hi2a = _mm_unpackhi_epi8(c2, alpha);
            let dst = out.as_mut_ptr().add(x * 4) as *mut __m128i;
            _mm_storeu_si128(dst, _mm_unpacklo_epi16(lo01, lo2a));
            _mm_storeu_si128(dst.add(1), _mm_unpackhi_epi16(lo01, lo2a));
            _mm_storeu_si128(dst.add(2), _mm_unpacklo_epi16(hi01, hi2a));
            _mm_storeu_si128(dst.add(3), _mm_unpackhi_epi16(hi01, hi2a));
            x += 16;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u32) -> u8 {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (*seed >> 24) as u8
    }

    /// BT.601 limited-range red, green, blue, white, grey -> B,G,R within rounding.
    #[test]
    fn primaries_come_out_right() {
        for (ycc, bgr) in [
            ([81u8, 90, 240], [0u8, 0, 255]),
            ([145, 54, 34], [0, 255, 0]),
            ([41, 240, 110], [255, 0, 0]),
            ([235, 128, 128], [255, 255, 255]),
            ([126, 128, 128], [128, 128, 128]),
        ] {
            let mut out = [0u8; 16 * 4];
            convert_row(&[ycc[0]; 16], &[ycc[1]; 8], &[ycc[2]; 8], &mut out, 16);
            for c in 0..3 {
                assert!(out[c].abs_diff(bgr[c]) <= 2, "{ycc:?} -> {:?}, want {bgr:?}", &out[..3]);
            }
        }
    }

    /// However many bands, the same picture, odd sizes and padded strides included.
    #[test]
    fn frame_is_the_same_for_any_thread_count() {
        let mut seed = 3u32;
        for (w, h) in [(33usize, 1usize), (33, 7), (64, 48), (70, 51)] {
            let (sy, sc) = (w + 5, w / 2 + 9);
            let y: Vec<u8> = (0..sy * h).map(|_| lcg(&mut seed)).collect();
            let cb: Vec<u8> = (0..sc * h.div_ceil(2)).map(|_| lcg(&mut seed)).collect();
            let cr: Vec<u8> = (0..sc * h.div_ceil(2)).map(|_| lcg(&mut seed)).collect();
            let mut want = vec![0u8; w * h * 4];
            for r in 0..h {
                let c = r / 2 * sc;
                scalar(&y[r * sy..], &cb[c..], &cr[c..], &mut want[r * w * 4..], w);
            }
            for t in [1, 2, 3, 4, 8, 100] {
                let mut got = vec![0u8; w * h * 4];
                convert_frame(Planes { y: &y, cb: &cb, cr: &cr, stride_y: sy, stride_c: sc }, &mut got, w, h, t);
                assert_eq!(got, want, "{w}x{h} on {t} threads");
            }
        }
    }

    /// Whatever changed, and however old the recycled buffer, a frame equals a full conversion;
    /// and `changed_at` never misses a row that differs from an earlier frame.
    #[test]
    fn converting_only_changes_gives_the_whole_picture() {
        let (w, h) = (70usize, 51usize);
        let (cw, ch) = (35usize, 26usize);
        let mut seed = 11u32;
        let mut rnd = |n: usize| (lcg(&mut seed) as usize) << 8 | lcg(&mut seed) as usize % n.max(1) & 0xff;
        let (mut y, mut cb, mut cr) = (vec![50u8; w * h], vec![90u8; cw * ch], vec![200u8; cw * ch]);
        let mut c = Converter::new();
        let mut held: std::collections::VecDeque<RgbFrame> = Default::default();
        let mut skipped = 0;
        for n in 0..300 {
            for _ in 0..rnd(4) % 4 {
                match rnd(3) % 3 {
                    0 => { let i = rnd(251) % (w * h); y[i] ^= 0x55 }
                    1 => { let i = rnd(251) % (cw * ch); cb[i] ^= 0x55 }
                    _ => { let i = rnd(251) % (cw * ch); cr[i] ^= 0x55 }
                }
            }
            let p = Planes { y: &y, cb: &cb, cr: &cr, stride_y: w, stride_c: cw };
            let f = c.frame(p, w, h);
            let mut want = vec![0u8; w * h * 4];
            convert_frame(p, &mut want, w, h, 1);
            assert_eq!(f.data, want, "frame {n}");
            let rows = f.rows.as_ref().unwrap();
            for old in &held {
                let seq = old.rows.as_ref().unwrap().seq;
                for r in 0..h {
                    let a = r * w * 4..(r + 1) * w * 4;
                    if rows.changed_at[r / 2] <= seq {
                        assert_eq!(f.data[a.clone()], old.data[a], "frame {n} row {r} since {seq}");
                        skipped += 1;
                    }
                }
            }
            held.push_back(f);
            // Hold on to a varying number of frames, so the recycled one varies in age.
            while held.len() > 1 + n / 50 % 4 {
                super::super::pool::give(held.pop_front().unwrap());
            }
        }
        assert!(skipped > 1000, "nothing was ever unchanged");
    }

    /// Every byte, against the reference, over random planes, the extremes,
    /// and widths that exercise the SIMD body, the scalar tail and odd sizes.
    #[test]
    fn matches_the_scalar_reference_exactly() {
        let mut seed = 7u32;
        for w in [1usize, 2, 15, 16, 17, 31, 32, 33, 100, 1366, 1367] {
            for pass in 0..4 {
                let cw = (w + 1) / 2;
                let gen = |seed: &mut u32, n: usize| -> Vec<u8> {
                    (0..n)
                        .map(|i| match pass {
                            0 => lcg(seed),
                            1 => 0,
                            2 => 255,
                            _ => if i % 2 == 0 { 0 } else { 255 },
                        })
                        .collect()
                };
                let y = gen(&mut seed, w);
                let a = gen(&mut seed, cw);
                let b: Vec<u8> = gen(&mut seed, cw).into_iter().rev().collect();
                let mut want = vec![0u8; w * 4];
                let mut got = vec![0u8; w * 4];
                scalar(&y, &a, &b, &mut want, w);
                convert_row(&y, &a, &b, &mut got, w);
                assert_eq!(got, want, "width {w} pass {pass}");
            }
        }
    }
}
