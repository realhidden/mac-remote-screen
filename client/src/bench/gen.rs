//! Deriving a capture at a different resolution, reproducibly.
//!
//! # Why this exists
//!
//! The resolution sweep needs a capture per resolution, and H.264 cost moves
//! with more than pixel count: profile, CABAC vs CAVLC, reference structure,
//! slice count and the encoder's rate-control decisions all change it. So a
//! resolution curve built from captures produced by different settings is a
//! curve over *captures* as much as over resolutions, and has to be labelled
//! that way.
//!
//! Which is why the derived file records, in its own header, the exact
//! `ffmpeg` invocation that made it, together with ffmpeg's version. A sweep
//! that cannot be reproduced is a sweep that cannot be re-checked, and a
//! benchmark nobody can re-check is how the numbers in this project went wrong
//! in the first place.
//!
//! The real capture is never overwritten and never re-encoded in place: a
//! derived stream is a new file with `synthetic: true` in its sidecar, and the
//! arm notes say so.
//!
//! `ffmpeg` is an external program and this is data preparation, not
//! measurement - nothing in the tool's timing path depends on it, and a host
//! without it can still run every other mode.

use std::path::{Path, PathBuf};

use super::json::J;

pub const SIDECAR: &str = "mrsbench.json";

#[derive(Clone, Debug, Default)]
pub struct Derived {
    pub out: PathBuf,
    pub width: usize,
    pub height: usize,
    pub ffmpeg_version: String,
    pub argv: Vec<String>,
    pub access_units: usize,
    pub mean_kb: f64,
    pub source: String,
}

impl Derived {
    pub fn to_json(&self) -> J {
        J::obj(vec![
            ("path", J::s(self.out.display().to_string())),
            ("width", J::Int(self.width as i64)),
            ("height", J::Int(self.height as i64)),
            ("access_units", J::Int(self.access_units as i64)),
            ("mean_kb_per_au", J::num(self.mean_kb)),
            (
                "synthetic",
                J::Bool(true),
            ),
            (
                "synthetic_note",
                J::s(
                    "derived from a real capture by re-encoding at another resolution, not \
                     captured at that resolution. Comparable across the resolution axis; NOT \
                     comparable to a run on the original capture, because H.264 cost also moves \
                     with profile, reference structure and rate control.",
                ),
            ),
            ("ffmpeg_version", J::s(&self.ffmpeg_version)),
            ("ffmpeg_argv", J::arr_s(&self.argv)),
            ("source_capture", J::s(&self.source)),
        ])
    }
}

#[allow(dead_code)]
fn ffmpeg_version() -> Result<String, String> {
    let out = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map_err(|e| format!("ffmpeg is not on PATH: {e}"))?;
    if !out.status.success() {
        return Err("ffmpeg -version failed".into());
    }
    let s = String::from_utf8_lossy(&out.stdout);
    Ok(s.lines().next().unwrap_or("unknown").to_string())
}

/// Re-encode a capture at `WxH` into a new MRSR file, plus a sidecar
/// recording exactly how.
///
/// `frames` bounds the output, so a long capture can be trimmed to something a
/// 120-second run can loop. `fps` sets the timing in the encoder's model only;
/// it does not resample, so it is a rate-control hint rather than a frame count.
#[allow(dead_code)]
pub fn rescale(
    src: &Path,
    out: &Path,
    w: usize,
    h: usize,
    bitrate_kbps: u32,
    fps: u32,
    frames: Option<usize>,
) -> Result<Derived, String> {
    if w == 0 || h == 0 || (w % 2) != 0 || (h % 2) != 0 {
        return Err(format!(
            "{w}x{h} is not usable: H.264 4:2:0 needs even dimensions and this is 4:2:0 \
             because that is what the capture pipeline carries"
        ));
    }
    let version = ffmpeg_version()?;

    // Raw Annex-B in, raw Annex-B out, and no container: the MRSR wrapper is
    // added afterwards so the framing is this tool's and not ffmpeg's.
    let raw = out.with_extension("annexb");
    let mut argv: Vec<String> = vec![
        "ffmpeg".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-f".into(),
        "h264".into(),
        "-i".into(),
        src.display().to_string(),
    ];
    if let Some(f) = frames {
        argv.extend(["-frames:v".into(), f.to_string()]);
    }
    argv.extend([
        "-vf".into(),
        format!("scale={w}:{h}:flags=bicubic"),
        // Constrained baseline, which is what the appliance's decoder has to
        // cope with, and CAVLC rather than CABAC for the same reason. A
        // high-profile stream would make the numbers better for reasons that
        // have nothing to do with resolution.
        "-c:v".into(),
        "libx264".into(),
        "-profile:v".into(),
        "baseline".into(),
        "-level".into(),
        "3.1".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-b:v".into(),
        format!("{bitrate_kbps}k"),
        "-maxrate".into(),
        format!("{}k", bitrate_kbps * 3 / 2),
        "-bufsize".into(),
        format!("{}k", bitrate_kbps * 2),
        "-g".into(),
        "30".into(),
        "-r".into(),
        fps.to_string(),
        "-f".into(),
        "h264".into(),
        raw.display().to_string(),
    ]);

    let status = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .map_err(|e| format!("running ffmpeg: {e}"))?;
    if !status.status.success() {
        let e = String::from_utf8_lossy(&status.stderr);
        let _ = std::fs::remove_file(&raw);
        return Err(format!("ffmpeg failed ({}):\n{}", status.status, e.trim()));
    }

    let bytes = std::fs::read(&raw).map_err(|e| format!("read ffmpeg output: {e}"))?;
    let units = split_annexb(&bytes);
    if units.is_empty() {
        let _ = std::fs::remove_file(&raw);
        return Err("ffmpeg produced no NAL units".into());
    }

    // Wrap the raw stream in MRSR.
    //
    // Two things have to be right and both were wrong in the first version.
    //
    // **The start codes have to go back.** `split_annexb` returns NAL *bodies*
    // with their start codes stripped, which is what edge264's calling
    // convention wants and the opposite of what an Annex-B *file* wants. The
    // first version concatenated the bodies, so every access unit came out as
    // an unparseable run of bytes with no delimiter: the file loaded fine, the
    // access-unit count looked right, and the decoder produced nothing at all.
    // A benchmark that reported "0 frames, 200 access units" on a capture it
    // had just written is exactly the failure this project has a name for.
    //
    // **An access unit is a parameter set followed by one slice.** Not a byte
    // split, not "everything up to the next IDR": SPS, PPS, SEI and the access
    // unit delimiter belong to the slice that follows them. Grouping by
    // "start a new AU at each parameter set" - the obvious reading - produces an
    // access unit that is nothing but an SPS, and leaves the IDR without the
    // configuration it needs. `1e006aa` records that exact failure: 175 units
    // rejected with no hint as to why.
    let mut wrapped: Vec<u8> = Vec::with_capacity(bytes.len() + units.len() * 20);
    let mut aus = 0usize;
    let mut total = 0usize;
    // 4-byte start codes, always. 3-byte ones are legal Annex-B and the
    // reference decoder skips them, but normalising costs four bytes a NAL and
    // removes a class of "it parsed here and not there".
    const SC: [u8; 4] = [0, 0, 0, 1];
    let mut pending: Vec<&[u8]> = Vec::new();
    let flush = |wrapped: &mut Vec<u8>, pending: &mut Vec<&[u8]>, key: bool| -> usize {
        if pending.is_empty() {
            return 0;
        }
        let len: usize = pending.iter().map(|n| n.len() + 4).sum();
        wrapped.extend_from_slice(b"MRSR");
        wrapped.extend_from_slice(&(len as u32).to_be_bytes());
        wrapped.push(u8::from(key));
        wrapped.extend_from_slice(&[0u8; 7]);
        for n in pending.drain(..) {
            wrapped.extend_from_slice(&SC);
            wrapped.extend_from_slice(n);
        }
        len
    };
    for u in &units {
        match nal_type(u) {
            // A slice closes the access unit, and an IDR makes it a keyframe.
            1 | 5 => {
                pending.push(u);
                let key = nal_type(u) == 5;
                total += flush(&mut wrapped, &mut pending, key);
                aus += 1;
            }
            // Parameter sets and SEI attach to the slice that follows.
            6 | 7 | 8 | 9 => pending.push(u),
            // Anything else is data the client has no use for; carrying it
            // would mean guessing whether it belongs to this AU or the next.
            _ => {}
        }
    }
    // Trailing parameter sets with no slice after them: an access unit of its
    // own, so they are not silently dropped.
    if !pending.is_empty() {
        total += flush(&mut wrapped, &mut pending, false);
        aus += 1;
    }
    if aus == 0 {
        let _ = std::fs::remove_file(&raw);
        return Err("ffmpeg produced no slices, so there is nothing to wrap".into());
    }
    std::fs::write(out, &wrapped).map_err(|e| format!("write {}: {e}", out.display()))?;
    let _ = std::fs::remove_file(&raw);

    let derived = Derived {
        out: out.to_path_buf(),
        width: w,
        height: h,
        ffmpeg_version: version,
        argv,
        access_units: aus,
        mean_kb: total as f64 / aus.max(1) as f64 / 1024.0,
        source: src.display().to_string(),
    };
    // The sidecar goes next to the file, not into it: MRSR has no room for
    // metadata and inventing a field for it would break every other reader.
    let side = out.with_extension(SIDECAR);
    std::fs::write(&side, derived.to_json().to_pretty())
        .map_err(|e| format!("write sidecar {}: {e}", side.display()))?;
    Ok(derived)
}

#[allow(dead_code)]
fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map(|b| b & 0x1f).unwrap_or(0)
}

/// NAL bodies with their start codes removed, 3- and 4-byte forms both.
///
/// The 3-byte form is normalised rather than special-cased downstream: a
/// decoder that sees `[0,0,1]` where it expects `[0,0,0,1]` at the head of an
/// access unit is a decoder that will be handed a stream it cannot parse, and
/// the failure is a rejection with no message.
#[allow(dead_code)]
pub fn split_annexb(buf: &[u8]) -> Vec<&[u8]> {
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
        // Trailing zeros are `trailing_zero_8bits` in the spec and every
        // decoder skips them, but leaving them in puts a stray zero at the end
        // of an access unit when the units are re-wrapped - and a stream where
        // the last byte of an AU is a zero is one more thing that can differ
        // from what the Mac sends. Trimmed here so the re-wrap is exact.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_start_code_forms_are_handled() {
        // 4-byte, 3-byte, and a trailing zero run between NALs.
        let au = [0u8, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 0, 1, 0x65, 3];
        let n = split_annexb(&au);
        assert_eq!(n.len(), 3);
        assert_eq!(n[0], &[0x67, 1]);
        assert_eq!(n[1], &[0x68, 2]);
        assert_eq!(n[2], &[0x65, 3]);
    }

    #[test]
    fn nal_types_are_read_from_the_low_five_bits() {
        assert_eq!(nal_type(&[0x67]), 7);
        assert_eq!(nal_type(&[0x68]), 8);
        assert_eq!(nal_type(&[0x65]), 5);
        assert_eq!(nal_type(&[0x41]), 1);
        assert_eq!(nal_type(&[]), 0);
    }

    /// An odd dimension cannot be encoded in 4:2:0, and finding that out from
    /// ffmpeg's stderr is worse than being told up front.
    #[test]
    fn odd_dimensions_are_refused_before_ffmpeg_runs() {
        let e = rescale(Path::new("/nonexistent"), Path::new("/tmp/x.mrsr"), 1367, 768, 2000, 30, None)
            .unwrap_err();
        assert!(e.contains("even dimensions"), "{e}");
    }

    /// The sidecar is what makes a derived capture re-checkable, and it has to
    /// say the stream is synthetic - otherwise it is silently presented as a
    /// capture of that resolution, which it is not.
    #[test]
    fn a_derived_capture_declares_itself_synthetic_with_its_argv() {
        let d = Derived {
            out: PathBuf::from("/tmp/x.mrsr"),
            width: 1024,
            height: 576,
            ffmpeg_version: "ffmpeg version 7.1".into(),
            argv: vec!["ffmpeg".into(), "-i".into()],
            access_units: 300,
            mean_kb: 12.0,
            source: "/tmp/motion.mrsr".into(),
        };
        let s = d.to_json().to_pretty();
        assert!(s.contains("\"synthetic\": true"), "{s}");
        assert!(s.contains("ffmpeg_argv"), "{s}");
        assert!(s.contains("NOT \\\n                     comparable") || s.contains("comparable to a run on the original"), "{s}");
    }
}
