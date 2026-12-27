//! Offline decoder benchmark: RAM in, decode, nothing else.
//!
//! The question is whether the 108.9ms/frame mrsd reports for H.264 decode is
//! really the decoder, or whether that instrumentation was quietly including
//! something else. So this strips everything away: the bitstream is read into
//! RAM up front, there is no network, no framebuffer, no pixel conversion and no
//! per-frame allocation, and the decoded planes are only touched far enough that
//! the optimiser cannot delete the work.
//!
//! The bitstream is the exact production one, captured with capstream. Synthetic
//! 720p would not settle it: H.264 cost moves with profile, CABAC vs CAVLC,
//! reference structure, slice count and the encoder's rate-control decisions.
//!
//! Run: ./decbench <file> [frames] [warmup]

use openh264::decoder::{DecodeOptions, Decoder, Flush};
// DecodedYUV keeps y/u/v private and exposes them through this trait.
use openh264::formats::YUVSource;
use std::time::Instant;

/// Read a file into RAM. A streaming reader would fold disk and decode together
/// and measure the wrong thing.
fn slurp(path: &str) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("cannot read {path}: {e}");
        std::process::exit(1);
    })
}

/// Header length capstream.rs and decoder/annexb.rs (MRS_DUMP) both write.
/// Kept as a named constant because the reader and the two writers drifting
/// apart is what silently fed the decoder garbage.
///
/// The live wire protocol is a different 10-byte header
/// (common::FRAME_HEADER_LEN) and is unrelated to this file format; do not
/// "unify" the two.
///
/// ```
/// // magic (4) + payload_len (4) + flags (1) + reserved (7)
/// assert_eq!(4 + 4 + 1 + 7, CONTAINER_HEADER_LEN);
/// ```
const CONTAINER_HEADER_LEN: usize = 16;

/// Split the captured container into (flags, payload) pairs.
fn parse(buf: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + CONTAINER_HEADER_LEN <= buf.len() {
        if &buf[i..i + 4] != b"MRSR" {
            i += 1;
            continue;
        }
        let len = u32::from_be_bytes(buf[i + 4..i + 8].try_into().unwrap()) as usize;
        let flags = buf[i + 8];
        if i + CONTAINER_HEADER_LEN + len > buf.len() { break; }
        out.push((flags, &buf[i + CONTAINER_HEADER_LEN..i + CONTAINER_HEADER_LEN + len]));
        i += CONTAINER_HEADER_LEN + len;
    }
    out
}

/// Process CPU time in seconds, from /proc/self/stat. Avoids a libc dependency.
fn cpu_seconds() -> f64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 15 { return 0.0; }
    let ticks: f64 = f[13].parse().unwrap_or(0.0) + f[14].parse().unwrap_or(0.0);
    ticks / 100.0 // NetBSD/Linux USER_HZ
}

fn main() {
    // Without this, every log::info! in the crate is silently dropped. That
    // matters here because MRS_TRACE exists precisely to make the decoder
    // explain itself, and it looked like it "never fired" when in fact the
    // logger had never been started. A diagnostic that appears not to work is
    // indistinguishable from one that was never wired up.
    env_logger::builder()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    let a: Vec<String> = std::env::args().collect();
    let path = a.get(1).cloned().unwrap_or_else(|| "/tmp/prod.h264".into());
    let want: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(200);
    let warmup: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(30);

    let buf = slurp(&path);
    let frames = parse(&buf);
    let total_bytes: usize = frames.iter().map(|(_, p)| p.len()).sum();
    println!("bitstream : {path}");
    println!("frames    : {} ({:.1} kB/frame mean)", frames.len(),
             total_bytes as f64 / frames.len() as f64 / 1024.0);

    // Optional: pace the loop like the live client does.
    let pace_us: u64 = a.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let flush_mode = match a.get(5).map(String::as_str) {
        Some("flush") => Flush::Flush,
        Some("auto") => Flush::Auto,
        _ => Flush::NoFlush,
    };
    // "convert" adds the YUV -> BGRA step that the real client performs, timed
    // separately from the decode.
    //
    // The two are measured apart on purpose. Decode alone is what this benchmark
    // was built for, and folding the conversion into the same number is what
    // makes a change to either one impossible to evaluate. The framebuffer
    // contract is BGRA while openh264's SIMD writer emits RGBA, so the channel
    // reordering in between is not optional - it is only slow if it is slow.
    let convert = a.get(5).map(String::as_str) == Some("convert");
    // "par:N" splits the YUV->BGRA conversion across N threads by row range.
    let threads: usize = a.get(5)
        .and_then(|s| s.strip_prefix("par:"))
        .or_else(|| a.get(5).and_then(|s| s.strip_prefix("scl:")).map(|_| "0"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // scl:N = scalar BT.601 across N threads, writing BGRA directly.
    //
    // openh264's own writer is faster than scalar on one thread but cannot be
    // split across cores: it lives in a pub(crate) module, and the public
    // YUVSource trait exposes only y/u/v/dimensions/strides, with the write
    // method covering the whole image. So the only way to use more than one
    // core for this step is to do the conversion here - which also removes the
    // R/B swap, because BGRA can be written in channel order directly.
    let scalar = a.get(5).map(String::as_str).map(|s| s.starts_with("scl:")).unwrap_or(false);
    let mut conv_ms: Vec<f64> = Vec::with_capacity(want);
    let mut alloc_ms: Vec<f64> = Vec::with_capacity(want);
    let mut write_ms: Vec<f64> = Vec::with_capacity(want);
    let mut swap_ms: Vec<f64> = Vec::with_capacity(want);
    println!("flush mode: {flush_mode:?}   pacing: {pace_us} us/frame   convert: {convert}");

    let mut dec = Decoder::new().expect("decoder");
    let n = want.min(frames.len());

    // Warm up: let the CPU climb and the caches fill, and let the decoder settle
    // on a format so the first real frame is not paying setup.
    let mut sink: u64 = 0;
    for (_flags, payload) in frames.iter().take(warmup.min(frames.len())) {
        if let Ok(Some(img)) = dec.decode(payload) {
            // Touch the planes so the work cannot be optimised away. No
            // conversion - that is deliberately excluded from this measurement.
            sink = sink.wrapping_add(img.y().first().copied().unwrap_or(0) as u64);
            sink = sink.wrapping_add(img.u().first().copied().unwrap_or(0) as u64);
            sink = sink.wrapping_add(img.v().first().copied().unwrap_or(0) as u64);
        }
    }

    // A silent zero-frame result is the worst possible outcome here, so report
    // which of the three things happened: a frame, None, or an error - and say
    // what the error was. Guessing at "the decoder is slow" when it never
    // decoded anything at all is how the previous investigation went wrong.
    // Per-access-unit outcome trace, for finding which frames actually decode
    // rather than only how many. A count of 24 from 217 says nothing about
    // *which* 24, and the interesting shape - successes clustered after each
    // keyframe, or evenly spread - points at different faults entirely.
    let trace_au = std::env::var_os("DECBENCH_TRACE").is_some();
    let mut n_none = 0usize;
    let mut n_err = 0usize;
    let mut first_err = String::new();
    let mut first_flags: Option<u8> = None;
    let mut times_ms: Vec<f64> = Vec::with_capacity(n);
    let c0 = cpu_seconds();
    let t0 = Instant::now();
    let mut decoded = 0usize;
    let mut au_index = 0usize;
    for (flags, payload) in frames.iter().take(n) {
        let this_au = au_index;
        au_index += 1;
        if first_flags.is_none() { first_flags = Some(*flags); }
        let t = Instant::now();
        // The crate warns that the default pair - Flush on the config, Auto
        // here - triggers a flush after every decode, and that can produce
        // decoder errors. The live client is paced at ~66ms a frame so it never
        // notices; a flat loop hits the difference immediately. The field is
        // private, so it goes through the builder.
        let opts = DecodeOptions::new().flush_after_decode(flush_mode);
        match dec.decode_with_options(payload, opts) {
            Ok(Some(img)) => {
                if threads > 0 && scalar {
                    let (w, h) = img.dimensions();
                    let (sy, su, sv) = img.strides();
                    let (yp, up, vp) = (img.y(), img.u(), img.v());
                    let mut buf = vec![0u8; w * h * 4];
                    let rows = h.div_ceil(threads.max(1));
                    let tc = Instant::now();
                    std::thread::scope(|s| {
                        for (i, band) in buf.chunks_mut(rows * w * 4).enumerate() {
                            let r0 = i * rows;
                            let r1 = (r0 + rows).min(h);
                            if r0 >= r1 { break; }
                            s.spawn(move || {
                                for y in r0..r1 {
                                    let cy = y / 2;
                                    let prow = (y - r0) * w * 4;
                                    for x in 0..w {
                                        let yy = 298 * (yp[y * sy + x] as i32 - 16);
                                        let uu = up[cy * su + x / 2] as i32 - 128;
                                        let vv = vp[cy * sv + x / 2] as i32 - 128;
                                        let o = prow + x * 4;
                                        band[o] = ((yy + 409 * vv + 128) >> 8).clamp(0, 255) as u8;
                                        band[o + 1] = ((yy - 100 * uu - 208 * vv + 128) >> 8).clamp(0, 255) as u8;
                                        band[o + 2] = ((yy + 516 * uu + 128) >> 8).clamp(0, 255) as u8;
                                        band[o + 3] = 255;
                                    }
                                }
                            });
                        }
                    });
                    sink = sink.wrapping_add(buf[w * h * 4 / 2] as u64);
                    conv_ms.push(tc.elapsed().as_secs_f64() * 1000.0);
                } else if convert {
                    let (w, h) = img.dimensions();
                    let tc = Instant::now();
                    // Exactly the client path: allocate the BGRA buffer, let
                    // openh264's SIMD writer fill it, then swap R and B in every
                    // pixel. The final read is what stops the optimiser from
                    // deleting the whole thing.
                    let ta = Instant::now();
                    let mut buf = vec![0u8; w * h * 4];
                    alloc_ms.push(ta.elapsed().as_secs_f64() * 1000.0);
                    let tw = Instant::now();
                    img.write_rgba8(&mut buf);
                    write_ms.push(tw.elapsed().as_secs_f64() * 1000.0);
                    let ts = Instant::now();
                    for p in buf.chunks_exact_mut(4) { p.swap(0, 2); }
                    swap_ms.push(ts.elapsed().as_secs_f64() * 1000.0);
                    sink = sink.wrapping_add(buf[w * h * 4 / 2] as u64);
                    conv_ms.push(tc.elapsed().as_secs_f64() * 1000.0);
                } else {
                    sink = sink.wrapping_add(img.y().first().copied().unwrap_or(0) as u64);
                    sink = sink.wrapping_add(img.u().first().copied().unwrap_or(0) as u64);
                    sink = sink.wrapping_add(img.v().first().copied().unwrap_or(0) as u64);
                }
                decoded += 1;
                if trace_au { println!("au{this_au:>4} key={flags} OK"); }
            }
            Ok(None) => {
                n_none += 1;
                if trace_au { println!("au{this_au:>4} key={flags} NONE"); }
            }
            Err(e) => {
                n_err += 1;
                if first_err.is_empty() { first_err = format!("{e}"); }
                if trace_au { println!("au{this_au:>4} key={flags} ERR {e}"); }
            }
        }
        times_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        if pace_us > 0 { std::thread::sleep(std::time::Duration::from_micros(pace_us)); }
    }
    let wall = t0.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - c0;

    let mut sorted = times_ms.clone();
    sorted.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let mean = wall * 1000.0 / decoded.max(1) as f64;
    let median = sorted[sorted.len() / 2];
    let p95 = sorted[(sorted.len() as f64 * 0.95) as usize % sorted.len()];

    println!();
    println!("decoded   : {decoded} frames in {wall:.3} s");
    println!("mean      : {mean:.2} ms/frame");
    println!("median    : {median:.2} ms");
    println!("p95       : {p95:.2} ms");
    println!("min / max : {:.2} / {:.2} ms", sorted[0], sorted[sorted.len() - 1]);
    println!("throughput: {:.2} fps", decoded as f64 / wall);
    println!("cpu       : {cpu:.3} s  ({:.0}% of wall)", cpu / wall * 100.0);
    println!("first frame flags: {first_flags:?} (bit0 = keyframe)");
    println!("outcomes: {decoded} frames, {n_none} none, {n_err} error");
    if !first_err.is_empty() { println!("first error: {first_err}"); }
    if !conv_ms.is_empty() {
        let mut cs = conv_ms.clone();
        cs.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let total: f64 = conv_ms.iter().sum();
        println!();
        println!("convert   : YUV->BGRA only, {} frames", conv_ms.len());
        println!("  mean    : {:.2} ms/frame", total / conv_ms.len() as f64);
        println!("  median  : {:.2} ms", cs[cs.len() / 2]);
        println!("  p95     : {:.2} ms", cs[(cs.len() as f64 * 0.95) as usize % cs.len()]);
        println!("  as share: {:.0}% of the total pipeline", total / (wall * 1000.0) * 100.0);
        let avg = |v: &Vec<f64>| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
        println!("  alloc(zero {n} B): {:.2} ms", avg(&alloc_ms));
        println!("  write_rgba8      : {:.2} ms", avg(&write_ms));
        println!("  byte swap        : {:.2} ms", avg(&swap_ms));
    }
    println!("(sink {sink})");
}
