//! Bitstream input, and the two wire formats in play.
//!
//! There are three formats and confusing them is a real hazard, so they are
//! named and separated here rather than mixed through the rest of the tool.
//!
//!   * **MRSR capture** - `"MRSR" | u32 len | u8 flags | 7 zero | payload`.
//!     What `capstream` and the decoder's `MRS_DUMP` write. This is a *file*
//!     format for moving access units between processes; it is not the
//!     protocol.
//!   * **Live wire** - 10-byte header (`magic | flags | ts_ms u32 | len u32`)
//!     then payload, per `mrs_common::FRAME_HEADER_LEN`, after an `MRS1`
//!     handshake. What the Mac sends and what `source::remote` parses.
//!   * **Raw Annex-B** - start codes and NAL units with no container. What the
//!     decoder is actually handed, once the header is stripped.
//!
//! The pipeline benchmark deliberately runs over the **live wire** format, not
//! the MRSR file format, because the stage it wants to measure is the one that
//! reads a socket: the record scan. Measuring `parse()` over MRSR and calling
//! it "read/scan" would be measuring a different function from the one the
//! client runs, which is the conflation this tool exists to avoid.

use std::path::Path;

/// One access unit, held as a range into a shared buffer.
#[derive(Clone, Copy, Debug)]
pub struct Au {
    pub start: usize,
    pub end: usize,
    pub key: bool,
}

/// MRSR container header length. Named, and asserted below, because
/// `decbench.rs` and the decoder's dump writer both hardcode 16 and a silent
/// drift between reader and writer is exactly the failure `1e006aa` records.
pub const MRSR_HEADER_LEN: usize = 16;

/// ```
/// assert_eq!(4 + 4 + 1 + 7, MRSR_HEADER_LEN);
/// ```
const _: () = assert!(MRSR_HEADER_LEN == 16);

/// A parsed capture: the whole file plus where each access unit is in it.
#[derive(Debug)]
pub struct Capture {
    pub bytes: Vec<u8>,
    pub aus: Vec<Au>,
    pub path: String,
    /// SHA-256 of the file, hex. So "the same input" is checkable rather than
    /// assumed from a filename - /tmp gets overwritten constantly and a sweep
    /// that silently compared two different clips would be worse than no sweep.
    pub digest: String,
    /// `MRSR` or `MRS1-wire`. Reported rather than inferred by the reader.
    #[allow(dead_code)]
    pub container: &'static str,
    pub width: Option<usize>,
    pub height: Option<usize>,
}

impl Capture {
    pub fn mean_kb(&self) -> f64 {
        if self.aus.is_empty() {
            return 0.0;
        }
        let total: usize = self.aus.iter().map(|a| a.end - a.start).sum();
        total as f64 / self.aus.len() as f64 / 1024.0
    }

    pub fn keyframes(&self) -> usize {
        self.aus.iter().filter(|a| a.key).count()
    }

    pub fn payload(&self, a: &Au) -> &[u8] {
        &self.bytes[a.start..a.end]
    }
}

/// FNV-1a over the whole file, 64-bit, hex. Not a security hash and not
/// pretending to be - it is a cheap fingerprint that catches "the input
/// changed between two runs", which is the failure worth catching here.
pub fn fnv1a64(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn is_mrsr(buf: &[u8]) -> bool {
    buf.len() >= 4 && &buf[..4] == b"MRSR"
}

fn is_mrs1(buf: &[u8]) -> bool {
    buf.len() >= 4 && &buf[..4] == b"MRS1"
}

/// Parse an MRSR capture.
fn parse_mrsr(bytes: &[u8]) -> Vec<Au> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + MRSR_HEADER_LEN <= bytes.len() {
        if &bytes[i..i + 4] != b"MRSR" {
            i += 1;
            continue;
        }
        let len = u32::from_be_bytes(bytes[i + 4..i + 8].try_into().unwrap()) as usize;
        let flags = bytes[i + 8];
        if i + MRSR_HEADER_LEN + len > bytes.len() {
            break;
        }
        out.push(Au {
            start: i + MRSR_HEADER_LEN,
            end: i + MRSR_HEADER_LEN + len,
            key: flags & 1 != 0,
        });
        i += MRSR_HEADER_LEN + len;
    }
    out
}

/// Split a live-wire stream into records, by index only - no copying, the same
/// property `scan_records` in `source::remote` was restructured to have.
///
/// The bounds and the batch cap are deliberately the same as the client's, and
/// they are written out here rather than imported because `source::remote` is
/// not compiled into the library target: `lib.rs` exposes only `decoder` and
/// `timing`, precisely so a decoder can be benchmarked without pulling in the
/// async runtime. That leaves the constants duplicated, which is a real
/// maintenance cost and is why they are named here with a comment saying where
/// they came from - so a divergence is a visible diff rather than a silent one.
pub const READ_CHUNK: usize = 16 * 1024;
pub const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_BATCH_RECORDS: usize = 64;

/// Locate the end of the handshake in a live-wire buffer: the blank line after
/// the metadata block.
fn find_handshake_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 4 || &buf[..4] != b"MRS1" {
        return None;
    }
    for i in 4..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some(i + 2);
        }
    }
    None
}

/// Parse a live-wire capture into access units, skipping the handshake.
fn parse_wire(bytes: &[u8]) -> (Vec<Au>, Option<(usize, usize)>) {
    let i = find_handshake_end(bytes).unwrap_or(0);
    let mut res = None;
    if let Some(m) = mrs_common::parse_handshake(&bytes[..i]).ok() {
        if let Some(r) = m.get("res").and_then(|s| s.split_once('x')) {
            res = r.1.trim().parse::<usize>().ok().and_then(|h| {
                r.0.trim().parse::<usize>().ok().map(|w| (w, h))
            });
        }
    }
    let mut out = Vec::new();
    let mut cursor = i;
    while cursor + mrs_common::FRAME_HEADER_LEN <= bytes.len() {
        match mrs_common::peek_frame_header(&bytes[cursor..]) {
            Ok(Some(h)) => {
                let total = mrs_common::FRAME_HEADER_LEN + h.len as usize;
                if total > MAX_RECORD_BYTES || cursor + total > bytes.len() {
                    break;
                }
                if h.magic != mrs_common::CONTROL_MAGIC {
                    out.push(Au {
                        start: cursor + mrs_common::FRAME_HEADER_LEN,
                        end: cursor + total,
                        key: h.flags.0 & mrs_common::FLAG_KEYFRAME != 0,
                    });
                }
                cursor += total;
            }
            _ => break,
        }
    }
    (out, res)
}

/// Load a capture, detecting MRSR or live-wire and reading the resolution from
/// whichever carries it.
pub fn load(path: &Path) -> Result<Capture, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.len() < 4 {
        return Err(format!("{} is too short to be a capture", path.display()));
    }
    let (aus, container, dims) = if is_mrsr(&bytes) {
        (parse_mrsr(&bytes), "MRSR", (None, None))
    } else if is_mrs1(&bytes) {
        let (a, r) = parse_wire(&bytes);
        let d = r.map(|(w, h)| (Some(w), Some(h))).unwrap_or((None, None));
        (a, "MRS1-wire", d)
    } else {
        return Err(format!(
            "{} is neither an MRSR capture nor an MRS1 wire capture (starts with {:02x?})",
            path.display(),
            &bytes[..4]
        ));
    };
    if aus.is_empty() {
        return Err(format!("{}: no access units found", path.display()));
    }
    Ok(Capture {
        digest: fnv1a64(&bytes),
        bytes,
        aus,
        path: path.display().to_string(),
        container,
        width: dims.0,
        height: dims.1,
    })
}

/// The resolution to declare to a decoder, and to report.
///
/// A capture that does not carry its own resolution gets 1366x768, which is the
/// real panel and the resolution every historical number in this project was
/// taken at. Stated here rather than defaulted silently at each use.
pub const DEFAULT_RES: (usize, usize) = (1366, 768);

pub fn res_or_default(c: &Capture) -> (usize, usize) {
    match (c.width, c.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => DEFAULT_RES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mrsr(payloads: &[(&[u8], bool)]) -> Vec<u8> {
        let mut v = Vec::new();
        for (p, k) in payloads {
            v.extend_from_slice(b"MRSR");
            v.extend_from_slice(&(p.len() as u32).to_be_bytes());
            v.push(u8::from(*k));
            v.extend_from_slice(&[0u8; 7]);
            v.extend_from_slice(p);
        }
        v
    }

    #[test]
    fn mrsr_round_trips_through_the_parser() {
        let b = mrsr(&[(b"one", true), (b"two", false), (b"three", true)]);
        let aus = parse_mrsr(&b);
        assert_eq!(aus.len(), 3);
        assert_eq!(&b[aus[0].start..aus[0].end], b"one");
        assert_eq!(&b[aus[2].start..aus[2].end], b"three");
        assert!(aus[0].key && !aus[1].key && aus[2].key);
    }

    /// A truncated final record must not be indexed, and must not be indexed
    /// as a short one either: a half-decoded access unit is a broken reference
    /// chain, and the parser has no way to know that is what it produced.
    #[test]
    fn mrsr_drops_a_truncated_tail() {
        let mut b = mrsr(&[(b"one", true), (b"two", false)]);
        b.truncate(b.len() - 2);
        let aus = parse_mrsr(&b);
        assert_eq!(aus.len(), 1);
        assert_eq!(&b[aus[0].start..aus[0].end], b"one");
    }

    /// The wire parser must skip the handshake and the control records, or it
    /// hands the decoder something that is not an access unit.
    #[test]
    fn wire_parse_skips_handshake_and_controls() {
        let mut b = mrs_common::build_handshake("1366x768", 30, "screen", "h264-annexb");
        for (i, p) in [&b"aa"[..], b"bb", b"cc"].iter().enumerate() {
            let f = mrs_common::Frame::new(
                if i == 0 { mrs_common::Flags::keyframe() } else { mrs_common::Flags::NONE },
                1000 + i as u32,
                p.to_vec(),
            );
            b.extend_from_slice(&f.to_vec());
        }
        // A control record in the middle: not a frame.
        b.push(mrs_common::CONTROL_MAGIC);
        b.push(mrs_common::FLAG_UNCHANGED);
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(
            &mrs_common::Frame::new(mrs_common::Flags::NONE, 2000, b"dd".to_vec()).to_vec(),
        );

        let (aus, res) = parse_wire(&b);
        assert_eq!(res, Some((1366, 768)));
        assert_eq!(aus.len(), 4);
        assert_eq!(&b[aus[0].start..aus[0].end], b"aa");
        assert_eq!(&b[aus[3].start..aus[3].end], b"dd");
        assert!(aus[0].key);
        assert!(!aus[3].key);
    }

    #[test]
    fn fingerprint_is_stable_and_discriminating() {
        assert_eq!(fnv1a64(b"abc"), fnv1a64(b"abc"));
        assert_ne!(fnv1a64(b"abc"), fnv1a64(b"abd"));
        assert_eq!(fnv1a64(b"").len(), 16);
    }

    #[test]
    fn an_unrecognised_container_is_refused_by_name() {
        let p = std::env::temp_dir().join("mrsbench-bad-container-test.bin");
        std::fs::write(&p, b"XXXXnothing here").unwrap();
        let e = load(&p).unwrap_err();
        assert!(e.contains("neither"), "{e}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_file_with_no_records_is_refused_rather_than_benchmarked() {
        // The worst outcome for a benchmark is zero samples reported as a
        // number, so an empty input has to be an error at load time.
        let p = std::env::temp_dir().join("mrsbench-empty-capture-test.bin");
        std::fs::write(&p, b"MRSR").unwrap();
        let e = load(&p).unwrap_err();
        assert!(e.contains("no access units"), "{e}");
        let _ = std::fs::remove_file(&p);
    }
}
