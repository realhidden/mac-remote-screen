//! Replay a captured MRSR stream through whichever backend is selected.
//!
//! Exists because the edge264 integration could not be debugged on the
//! appliance: a cross-build is minutes, and the only visible symptom of
//! getting the calling convention wrong was "connects, handshakes, then never
//! decodes anything". Feeding the same file that `edge264_test` decodes
//! correctly through the client wrapper turns that into a local, seconds-long
//! loop.
//!
//! The container format is the one capstream and the decoder's MRS_DUMP write:
//!   "MRSR" | u32 len | u8 flags | 7 zero bytes | payload
//!
//! Run: EDGE264_LIB_DIR=... e264check <file.mrsr> [frames]

use mrs_client::decoder::Decoder;
use std::time::Instant;

const CONTAINER_HEADER_LEN: usize = 16;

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
        if i + CONTAINER_HEADER_LEN + len > buf.len() {
            break;
        }
        out.push((flags, &buf[i + CONTAINER_HEADER_LEN..i + CONTAINER_HEADER_LEN + len]));
        i += CONTAINER_HEADER_LEN + len;
    }
    out
}

fn main() {
    // Without this every log::info! in the crate is silently dropped, which
    // makes a diagnostic that appears not to work indistinguishable from one
    // that was never wired up.
    env_logger::builder()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    let a: Vec<String> = std::env::args().collect();
    let path = a.get(1).cloned().unwrap_or_else(|| "/tmp/prod_nodrop.mrsr".into());
    let want: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(400);

    let buf = std::fs::read(&path).expect("read capture");
    let frames = parse(&buf);
    println!("{path}: {} access units", frames.len());

    #[cfg(all(feature = "edge264", has_edge264))]
    let mut dec: Box<dyn Decoder> =
        Box::new(mrs_client::decoder::edge264::Edge264Decoder::new(1366, 768));
    #[cfg(not(all(feature = "edge264", has_edge264)))]
    let mut dec: Box<dyn Decoder> = Box::new(mrs_client::decoder::annexb::AnnexBDecoder::new(1366, 768));

    let mut got = 0usize;
    let mut none = 0usize;
    let mut err = 0usize;
    let mut first_err = String::new();
    let mut checksum = 0u64;
    let mut spent = 0f64;
    let t0 = Instant::now();
    let mut slow: Vec<(f64, usize, usize)> = Vec::new();
    for (i, (flags, payload)) in frames.iter().take(want).enumerate() {
        let t = Instant::now();
        let r = dec.decode(payload, flags & 1 != 0);
        spent += t.elapsed().as_secs_f64();
        slow.push((t.elapsed().as_secs_f64() * 1e3, i, payload.len()));
        match r {
            Ok(Some(f)) => {
                // Read across the buffer so the conversion cannot be optimised
                // away, and so an all-zero or short buffer is obvious. A single
                // byte at len/2 was the first attempt and it summed to exactly 0
                // over 900 good frames, which made it useless as the sanity
                // check it was meant to be.
                // A running count of non-zero bytes plus a positional hash.
                // Both are cheap and neither can accidentally read zero for a
                // good frame, which is the failure the previous single-byte
                // checksum had: it summed to exactly 0 across 900 perfectly
                // good frames, so it was not a check at all.
                let nz = f.data.iter().filter(|&&b| b != 0).count() as u64;
                let mid = f.data[f.data.len() / 3] as u64;
                checksum = checksum
                    .wrapping_mul(1000003)
                    .wrapping_add(nz)
                    .wrapping_add(mid.wrapping_shl(20));
                if got == 0 {
                    println!("first frame: {}x{} bytes={} nonzero={} mid={}",
                             f.width, f.height, f.data.len(), nz, mid);
                }
                got += 1;
                mrs_client::decoder::pool::give(f); // as the render loop does
            }
            Ok(None) => none += 1,
            Err(e) => {
                err += 1;
                if first_err.is_empty() {
                    first_err = format!("{e}");
                }
            }
        }
    }
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (ms, i, len) in slow.iter().take(6) {
        println!("slow: #{i} {ms:.1} ms, {} KB", len / 1000);
    }
    let wall = t0.elapsed().as_secs_f64();
    let per = |s: f64| s * 1e3 / got.max(1) as f64;
    let conv = mrs_client::timing::convert_ns() as f64 / 1e9;
    println!("per frame: {:.2} ms, picture {:.2} + colours {:.2}", per(spent), per(spent - conv), per(conv));
    // Pixel comparison against openh264, which is the reference.
    //
    // "It decodes" is not "it decodes correctly". The two ways this silently
    // produces a plausible but wrong image are the channel order and the
    // macroblock padding, and neither raises an error.
    //
    // Only the FIRST frame is compared. edge264 drains its output queue and
    // openh264 does not, so by the end of the stream the two are several
    // frames out of step and a per-frame comparison measures the offset rather
    // than the decoders. The first frame is at the same point in the bitstream
    // for both, so it is the one comparison that means something.
    #[cfg(all(feature = "edge264", has_edge264))]
    if std::env::var_os("E264_COMPARE").is_some() {
        let mut refdec: Box<dyn Decoder> =
            Box::new(mrs_client::decoder::annexb::AnnexBDecoder::new(1366, 768));
        let mut e: Box<dyn Decoder> =
            Box::new(mrs_client::decoder::edge264::Edge264Decoder::new(1366, 768));
        let mut a = None;
        let mut b = None;
        for (flags, payload) in frames.iter().take(want) {
            if a.is_none() {
                a = e.decode(payload, flags & 1 != 0).ok().flatten();
            }
            if b.is_none() {
                b = refdec.decode(payload, flags & 1 != 0).ok().flatten();
            }
            if a.is_some() && b.is_some() {
                break;
            }
        }
        match (a, b) {
            (Some(a), Some(b)) => {
                println!();
                println!("compare first frame: edge264 {}x{}  openh264 {}x{}",
                         a.width, a.height, b.width, b.height);
                if a.width != b.width || a.height != b.height {
                    println!("  size differs - not comparable");
                } else {
                    // Dump both for visual inspection. Channel means matching
                    // is good evidence but not proof, and a 10px shear or a
                    // transposed chroma plane both average out to the right
                    // number while looking obviously wrong.
                    if let Ok(dir) = std::env::var("E264_DUMP") {
                        for (name, f) in [("edge264", &a), ("openh264", &b)] {
                            let path = format!("{dir}/{name}.ppm");
                            let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
                            for i in (0..f.data.len()).step_by(4) {
                                out.push(f.data[i + 2]);
                                out.push(f.data[i + 1]);
                                out.push(f.data[i]);
                            }
                            let _ = std::fs::write(path, out);
                        }
                        println!("  dumped PPMs to {dir}");
                    }
                    let n = a.data.len().min(b.data.len());
                    let (mut md, mut sd, mut mds) = (0i32, 0u64, 0u64);
                    for i in (0..n).step_by(4) {
                        for ch in 0..4 {
                            let d = (a.data[i + ch] as i32 - b.data[i + ch] as i32).abs();
                            if d > md { md = d; }
                            sd += d as u64;
                            let sw = match ch { 0 => 2, 2 => 0, o => o };
                            mds += (a.data[i + sw] as i32 - b.data[i + ch] as i32).abs() as u64;
                        }
                    }
                    let px = (n / 4) as f64;
                    let avg = |v: &Vec<u8>| -> f64 {
                        v[..n].iter().map(|&x| x as f64).sum::<f64>() / n as f64
                    };
                    // Distribution, not just a mean: a mean in the tens with
                    // matching channel averages is the signature of a small
                    // number of very wrong pixels (a shift, a crop) rather than
                    // uniformly imprecise conversion.
                    let mut hist = [0u64; 5];
                    for i in (0..n).step_by(4) {
                        let d = (a.data[i] as i32 - b.data[i] as i32).abs();
                        let slot = if d <= 4 { 0 } else if d <= 16 { 1 } else if d <= 64 { 2 } else if d <= 128 { 3 } else { 4 };
                        hist[slot] += 1;
                    }
                    let tot = (n / 4) as f64;
                    println!("  blue-channel diff distribution:");
                    println!("    <=4  : {:.2}%", hist[0] as f64 / tot * 100.0);
                    println!("    <=16 : {:.2}%", hist[1] as f64 / tot * 100.0);
                    println!("    <=64 : {:.2}%", hist[2] as f64 / tot * 100.0);
                    println!("    <=128: {:.2}%", hist[3] as f64 / tot * 100.0);
                    println!("    >128 : {:.2}%", hist[4] as f64 / tot * 100.0);
                    println!("  max abs diff : {md}");
                    println!("  mean abs diff: {:.3}", sd as f64 / px);
                    println!("  mean if R/B swapped: {:.3}", mds as f64 / px);
                    println!("  mean level: edge264 {:.1}  openh264 {:.1}", avg(&a.data), avg(&b.data));
                    let chmean = |v: &Vec<u8>, c: usize| -> f64 {
                        let s: f64 = (0..n).step_by(4).map(|i| v[i + c] as f64).sum();
                        s / ((n / 4) as f64)
                    };
                    println!("  per-channel edge264 : B {:.1} G {:.1} R {:.1} A {:.1}",
                        chmean(&a.data,0), chmean(&a.data,1), chmean(&a.data,2), chmean(&a.data,3));
                    println!("  per-channel openh264: B {:.1} G {:.1} R {:.1} A {:.1}",
                        chmean(&b.data,0), chmean(&b.data,1), chmean(&b.data,2), chmean(&b.data,3));
                    // A horizontal shift check: compare row 0 of each, and also
                    // edge264 row 0 against openh64 row 0 offset by a few
                    // columns, to tell "wrong pixels" from "same picture shifted".
                    for shift in [0usize, 4, 8, 10, 12] {
                        let mut d = 0u64; let mut cnt = 0u64;
                        for y in [0usize, 200, 400] {
                            for x in 0..(1366 - shift) {
                                let ia = y * 1366 * 4 + x * 4;
                                let ib = y * 1366 * 4 + (x + shift) * 4;
                                d += (a.data[ia] as i64 - b.data[ib] as i64).abs() as u64;
                                cnt += 1;
                            }
                        }
                        println!("  shift {shift:>2}: mean blue diff {:.1}", d as f64 / cnt as f64);
                    }
                    // The two decoders are not guaranteed to be showing the
                    // same instant: edge264 drains its output queue and
                    // openh264 does not, and this stream is a live desktop
                    // whose clock and cursor change between frames. So a
                    // non-zero difference here is expected and is not by itself
                    // evidence of a fault. The check that settles it is visual:
                    // E264_DUMP writes both frames as PPM and they show the
                    // same scene.
                    println!("  NOTE: frames may be at different instants; dump with");
                    println!("        E264_DUMP to compare visually.");
                    if md <= 12 {
                        println!("  VERDICT: consistent");
                    } else {
                        println!("  VERDICT: differs numerically - check the dump before trusting this");
                    }
                }
            }
            _ => println!("\ncompare: could not get a frame from both"),
        }
    }

    println!("decoded : {got} frames, {none} none, {err} error");
    if !first_err.is_empty() {
        println!("first error: {first_err}");
    }
    println!(
        "time    : {:.3}s  ({:.2} ms/frame over all units)",
        wall,
        wall * 1000.0 / want.max(1) as f64
    );
    println!("checksum: {checksum}");
    if got == 0 {
        println!("FAIL: no frames at all");
        std::process::exit(1);
    }
    println!("PASS");
}
