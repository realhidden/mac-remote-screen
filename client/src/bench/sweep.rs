//! Sweeps: vary one thing at a time and show the curve.
//!
//! # Why a sweep and not a table of single points
//!
//! The three questions this file is built around are all questions about a
//! *direction*, and none of them is answerable from one number:
//!
//!   * Does the frame cost really scale with resolution? One resolution tells
//!     you a cost. Two tell you whether conversion is linear in pixels - which
//!     is the claim behind "conversion dominates", and which a different
//!     machine could refute.
//!   * Is edge264 actually faster, and does the scalar row-split conversion
//!     scale? `1e006aa` explicitly declined to choose a conversion on the
//!     strength of a 4x difference drawn from two runs that disagreed by more
//!     than the difference. A thread-count curve is the way to settle it: a
//!     real speedup is monotone, and an artefact is not.
//!   * Is edge264's internal threading still broken? `5c9b9ce` recorded 87
//!     frames out of 900 while appearing to take 0.14 ms each. Re-checked
//!     here every run, not trusted from the note.
//!
//! Every arm is run `repeats` times and the spread between repeats is part of
//! the result. A sweep without that is a sweep that will produce another
//! retracted number.
//!
//! # What one arm at a time means
//!
//! Each arm is a fresh process-independent configuration, and within an arm
//! everything else is held fixed: the same capture, the same warmup, the same
//! iteration count, the same present model. The axes are crossed, not varied
//! singly, because the interesting question is often the interaction - thread
//! count against backend, for instance, since edge264's own threads and the
//! conversion's threads compete for the same cores.

use std::time::Instant;

use super::decode;
use super::decode::ConvertMode;
use super::input::{self, Capture};
use super::json::J;
use super::machine::Machine;
use super::pipeline::{self, Config, Transport};
use super::present::PresentKind;
use super::stats::{self, Spread, Verdict};
use super::stages::{Recorder, Unit};

/// One point on a curve.
pub struct Arm {
    pub id: String,
    pub axis: String,
    pub mode: String,
    pub backend: String,
    pub width: usize,
    pub height: usize,
    pub decode_threads: i32,
    pub conv_threads: usize,
    pub wall_s: f64,
    /// Frames per second the pipeline achieved. In `micro` this is the
    /// decode+convert rate; in `pipeline` it is frames actually presented.
    pub fps: f64,
    /// Per-frame cost: every stage that fires once per frame or per access
    /// unit, summed as means.
    pub total_mean_ms: f64,
    /// The per-frame total's own spread, when the stages lined up.
    pub total_spread: Spread,
    /// True when `total_spread` describes a real per-frame distribution.
    pub per_frame_distribution: bool,
    /// Frames the decoder actually returned, and access units it was handed.
    /// The pair is the validity check `5c9b9ce` is about: 87 of 900.
    pub frames_out: u64,
    pub aus_dispatched: u64,
    pub stages: Vec<(String, Unit, Spread)>,
    pub shares: Vec<(String, f64)>,
    pub valid: bool,
    pub invalid_reasons: Vec<String>,
    pub verdict: Verdict,
    pub between: Option<stats::BetweenRuns>,
    /// Present and reader facts that only a pipeline run has.
    pub pipeline: Option<pipeline::Outcome>,
    /// The blended production decoder's per-call cost, when the arm measured
    /// it. This is the reference the decomposition is checked against.
    pub blended_mean_ms: Option<f64>,
    pub notes: Vec<String>,
}

impl Arm {
    #[allow(dead_code)]
    pub fn stage(&self, name: &str) -> Option<&Spread> {
        self.stages.iter().find(|(k, _, _)| k == name).map(|(_, _, s)| s)
    }

    #[allow(dead_code)]
    pub fn stage_mean(&self, name: &str) -> Option<f64> {
        self.stage(name).map(|s| s.mean)
    }

    pub fn to_json(&self) -> J {
        let mut f: Vec<(&str, J)> = vec![
            ("id", J::s(&self.id)),
            ("axis", J::s(&self.axis)),
            ("mode", J::s(&self.mode)),
            ("backend", J::s(&self.backend)),
            ("resolution", J::Arr(vec![J::Int(self.width as i64), J::Int(self.height as i64)])),
            ("decode_threads", J::Int(self.decode_threads as i64)),
            ("convert_threads", J::Int(self.conv_threads as i64)),
            ("wall_s", J::num(self.wall_s)),
            ("fps", J::num(self.fps)),
            ("total_mean_ms", J::num(self.total_mean_ms)),
            (
                "total_spread",
                J::obj(vec![
                    ("per_frame_distribution", J::Bool(self.per_frame_distribution)),
                    ("samples", J::Int(self.total_spread.n as i64)),
                    ("p50_ms", J::num(self.total_spread.p50)),
                    ("p90_ms", J::num(self.total_spread.p90)),
                    ("p95_ms", J::num(self.total_spread.p95)),
                    ("p99_ms", J::num(self.total_spread.p99)),
                    ("mean_ms", J::num(self.total_spread.mean)),
                    ("p90_over_p50", J::num(self.total_spread.p90_over_p50)),
                    ("cv", J::num(self.total_spread.cv)),
                ]),
            ),
            ("valid", J::Bool(self.valid)),
            // The pair `5c9b9ce` is about, always in the output: a decoder that
            // returns 87 pictures for 900 access units is not fast, it is
            // broken, and the two numbers have to sit next to each other for
            // that to be obvious without reading the prose.
            ("frames_out", J::Int(self.frames_out as i64)),
            ("aus_dispatched", J::Int(self.aus_dispatched as i64)),
            (
                "frames_out_fraction",
                J::opt(if self.aus_dispatched > 0 {
                    Some(self.frames_out as f64 / self.aus_dispatched as f64)
                } else {
                    None
                }),
            ),
            ("invalid_reasons", J::arr_s(&self.invalid_reasons)),
            ("verdict", J::s(&self.verdict.level)),
            (
                "verdict_reasons",
                J::Arr(self.verdict.reasons.iter().map(|r| J::s(r.clone())).collect()),
            ),
            (
                "between_runs",
                match &self.between {
                    Some(b) => J::obj(vec![
                        ("repeats", J::Int(b.repeats as i64)),
                        ("medians_ms", J::arr_f64(&b.medians)),
                        ("rel_spread", J::num(b.rel_spread)),
                    ]),
                    None => J::Null,
                },
            ),
            (
                "stages",
                J::Obj(
                    self.stages
                        .iter()
                        .map(|(k, u, s)| {
                            (
                                k.clone(),
                                J::obj(vec![
                                    ("unit", J::s(u.as_str())),
                                    ("samples", J::Int(s.n as i64)),
                                    ("p50_ms", J::num(s.p50)),
                                    ("p90_ms", J::num(s.p90)),
                                    ("p95_ms", J::num(s.p95)),
                                    ("p99_ms", J::num(s.p99)),
                                    ("mean_ms", J::num(s.mean)),
                                    ("min_ms", J::num(s.min)),
                                    ("max_ms", J::num(s.max)),
                                    ("iqr_ms", J::num(s.iqr)),
                                    ("p90_over_p50", J::num(s.p90_over_p50)),
                                    ("cv", J::num(s.cv)),
                                ]),
                            )
                        })
                        .collect(),
                ),
            ),
            (
                "shares_of_frame",
                J::Obj(self.shares.iter().map(|(k, v)| (k.clone(), J::num(*v))).collect()),
            ),
            (
                "blended_reference_ms",
                match self.blended_mean_ms {
                    Some(v) => J::num(v),
                    None => J::Null,
                },
            ),
            (
                "blended_reference_note",
                J::s(
                    "the production AnnexBDecoder::decode called unchanged, over the same \
                     bitstream, in the same process. It blends decode, allocation, write_rgba8 \
                     and the R/B swap, so it is what the sum of the decomposed stages should \
                     add up to. A large gap means the decomposition is not the client's path.",
                ),
            ),
            (
                "pipeline",
                match &self.pipeline {
                    Some(o) => o.to_json(),
                    None => J::Null,
                },
            ),
            ("notes", J::arr_s(&self.notes)),
        ];
        f.sort_by(|a, b| a.0.cmp(b.0));
        J::Obj(f.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }
}

/// Everything one repeat of an arm produced.
pub struct Pass {
    /// Which backend this pass measured. Carried on the pass because the
    /// summary line a child prints is read back by a parent that has no other
    /// way to know it - the blended *reference* pass runs openh264 even when
    /// the measured backend is edge264, so "is there a blend stage?" is the
    /// wrong question and gives the wrong answer.
    pub backend: String,
    pub rec: Recorder,
    pub wall_s: f64,
    pub fps: f64,
    pub blended_mean_ms: Option<f64>,
    pub pipeline: Option<pipeline::Outcome>,
    pub notes: Vec<String>,
    pub invalid: Vec<String>,
}

/// Options for a whole sweep.
pub struct Sweep {
    /// One capture per point of the resolution axis. A capture's frames carry
    /// their own resolution, so a resolution sweep needs a file per size.
    pub inputs: Vec<Input>,
    pub mode: Mode,
    pub backend: String,
    pub backend_note: String,
    pub conv_threads: Vec<usize>,
    pub e264_decode_threads: Vec<i32>,
    pub iters: usize,
    pub warmup: usize,
    pub repeats: usize,
    /// How long one child arm may take before it is killed and reported as a
    /// hang. See `run_child`: edge264's internal threading does not only abort,
    /// it also stops making progress, and a benchmark that waits for that
    /// forever is a benchmark that produces nothing at all.
    pub child_timeout: std::time::Duration,
    pub trim: f64,
    pub dirty_pct: usize,
    #[allow(dead_code)]
    pub present: PresentKind,
    /// Which conversion the openh264 arms perform. Only meaningful for
    /// openh264; edge264 always uses its own row-split one.
    pub convert: ConvertMode,
    pub feed_fps: u32,
    pub transport: Transport,
    pub sockbuf: usize,
    pub machine: Machine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Cache-hot, one access unit in a buffer at a time, RAM-resident stream.
    Micro,
    /// The client's read/scan/dispatch/present structure over a socket.
    Pipeline,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Micro => "micro",
            Mode::Pipeline => "pipeline",
        }
    }
    pub fn caveat(self) -> &'static str {
        match self {
            Mode::Micro => "MICRO-BENCHMARK. The bitstream is resident in RAM, the reference \
                 chain is intact, nothing is dropped and the loop runs as fast as the CPU allows. \
                 This is the mode the historical '1.37 ms decode / 5.42 ms with conversion' \
                 numbers were taken in. It is NOT what the client achieves: a client receives \
                 frames at a rate, drops what it cannot show, and pays for the read. Do not \
                 compare a micro number to a pipeline number.",
            Mode::Pipeline => "PIPELINE. The client's own read/scan/dispatch/depth-1-channel/present \
                 structure, with frames arriving through a socket. The cost of frames arriving \
                 and of the ones that get dropped are both in here.",
        }
    }
}

/// One pass of the micro benchmark: the capture, in RAM, one access unit at a
/// time, plus a reference pass through the production decoder.
pub fn pass_micro(
    cap: &Capture,
    backend: &str,
    iters: usize,
    warmup: usize,
    trim: f64,
    dirty_pct: usize,
    conv: ConvertMode,
    conv_threads: usize,
) -> Pass {
    let (w, h) = input::res_or_default(cap);
    let n = iters.min(cap.aus.len());

    let mut rec = Recorder::new();
    rec.stage("decode", Unit::PerAu, "the decoder call alone, per access unit");
    rec.stage("convert", Unit::PerFrame, "YUV to BGRA, the whole conversion as the client does it");
    rec.stage("present", Unit::PerFrame, "the blit; see the caveat for what it measures on this machine");
    let mut notes = vec![format!(
        "resolution {w}x{h}, {}",
        if cap.width.is_some() {
            "read from the capture's own handshake"
        } else {
            "probed by decoding an access unit - the MRSR container has nowhere to record a \
             resolution, so a label here would be a guess"
        }
    )];
    let mut invalid = Vec::new();

    // Warm up on the real bitstream before anything is recorded, on both
    // paths. A decoder's first frames are not the same work as its
    // two-hundredth, and a benchmark that measured the first fifty would be
    // measuring setup.
    decode::warmup_openh264(cap, warmup.min(cap.aus.len()));

    let t0 = Instant::now();
    let mut sink = 0u64;
    let mut present = super::present::Present::open(PresentKind::Mem).expect("RAM present");
    present.fit(w, h);

    if backend == decode::BACKEND_EDGE264 {
        if !decode::e264::linked() {
            invalid.push(
                "the edge264 backend was selected but this binary cannot link edge264, so nothing \
                 below measured edge264."
                    .to_string(),
            );
        }
        match decode::e264::selfcheck(cap, w, h, conv_threads, warmup.min(8).max(1)) {
            Ok(n) => notes.push(format!(
                "edge264 FFI re-declaration self-checked against mrs_client's Edge264Decoder on \
                 {n} frames: sizes and pixel checksums matched, so the stage split below is the \
                 client's path and not a parallel invention."
            )),
            Err(e) => {
                invalid.push(format!("edge264 self-check FAILED: {e}"));
                notes.push(
                    "the edge264 numbers below are NOT to be trusted: the FFI re-declaration \
                     used to split the stage did not agree with the library decoder."
                        .to_string(),
                );
            }
        }
        #[cfg(all(feature = "edge264", has_edge264))]
        match decode::Edge264Decomposed::new(decode::e264_decoder_threads(), conv_threads) {
            Some(mut d) => {
                for a in cap.aus.iter().take(n) {
                    if let Some(frame) = d.run(&mut rec, cap.payload(a), a.key, &mut sink) {
                        present.present(&mut rec, &frame.data, frame.width, frame.height, dirty_pct);
                    }
                }
            }
            None => invalid.push("edge264_alloc returned NULL".into()),
        }
    } else {
        let mut d = decode::Openh264Decomposed::new().with_convert(conv, conv_threads);
        if conv == ConvertMode::Scalar {
            notes.push(format!(
                "conversion mode `scalar`: the row-split BT.601 on openh264's own planes, \
                 writing BGRA in channel order across {conv_threads} thread(s), with no swap \
                 pass at all. This is the path `1e006aa` declined to choose between; it is NOT \
                 the client's path, which is `simd`, and no production number may be taken from \
                 this arm."
            ));
        }
        for a in cap.aus.iter().take(n) {
            if let Some(frame) = d.run(&mut rec, cap.payload(a), a.key, &mut sink) {
                present.present(&mut rec, &frame.data, frame.width, frame.height, dirty_pct);
            }
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    let _ = sink;

    // The reference pass: the production decoder, unchanged, over the same
    // bitstream in the same process. If the decomposition is the client's path
    // then the two should agree to within the clock reads the decomposition
    // adds. This is the check that makes the breakdown trustworthy rather than
    // merely plausible.
    //
    // **Only for openh264.** The reference *is* `AnnexBDecoder` - openh264 plus
    // a conversion - so against an edge264 arm it would compare two different
    // decoders and the delta would read like a broken decomposition when it is
    // simply a different backend. edge264's equivalent check is the FFI
    // self-check above, which compares against the real library decoder.
    let mut blended_mean = None;
    if backend == decode::BACKEND_OPENH264 {
        let mut blended_rec = decode::Blended::fresh_recorder();
        let mut b = decode::Blended::new(w, h);
        let tb = Instant::now();
        for a in cap.aus.iter().take(n) {
            b.run(&mut blended_rec, cap.payload(a), a.key, &mut sink);
        }
        let blended_wall = tb.elapsed().as_secs_f64();
        blended_mean = blended_rec.spread("blend.decode_call", trim).map(|s| s.mean);
        notes.push(format!(
            "reference pass: {n} access units through AnnexBDecoder::decode unchanged, \
             {:.3} ms/call mean over {blended_wall:.2}s. The decomposed total should add up to \
             this; it is the check that the breakdown is the client's path and not a parallel \
             invention.",
            blended_mean.unwrap_or(0.0)
        ));
        if blended_rec.errors > 0 {
            invalid.push(format!(
                "the reference pass saw {} decode error(s): the bitstream does not decode \
                 cleanly, so the arm is not measuring a working path",
                blended_rec.errors
            ));
        }
    } else {
        notes.push(
            "no blended reference pass for this arm, and `blended_reference_ms` is null for it: \
             the reference is AnnexBDecoder, which is openh264, so against another backend the \
             delta would measure the difference between two decoders rather than the \
             correctness of the split. edge264's equivalent check is the FFI self-check above."
                .to_string(),
        );
    }

    let fps = rec.frames_out as f64 / wall.max(1e-9);
    Pass {
        backend: backend.to_string(),
        rec,
        wall_s: wall,
        fps,
        blended_mean_ms: blended_mean,
        pipeline: None,
        notes,
        invalid,
    }
}

/// One pass of the pipeline benchmark.
pub fn pass_pipeline(cap: &Capture, cfg: &Config) -> Result<Pass, String> {
    let mut progress = |_: &pipeline::Snapshot| {};
    let o = pipeline::run(cap, cfg, &mut progress)?;
    let notes = vec![o.transport.caveat().to_string()];
    let (valid, reasons) = o.rec.validity();
    let invalid = if valid { Vec::new() } else { reasons };
    let _ = invalid;
    Ok(Pass {
        backend: String::new(),
        rec: o.rec.clone(),
        wall_s: o.wall_s,
        fps: o.achieved_fps,
        blended_mean_ms: None,
        pipeline: Some(o),
        notes,
        invalid,
    })
}

/// Turn a pass into an arm, applying the honest-statistics rules.
pub fn to_arm(
    id: &str,
    axis: &str,
    mode: Mode,
    backend: &str,
    w: usize,
    h: usize,
    decode_threads: i32,
    conv_threads: usize,
    p: Pass,
    trim: f64,
    between: Option<stats::BetweenRuns>,
    load1m: Option<f64>,
    cores: usize,
) -> Arm {
    let (_valid, reasons) = p.rec.validity();
    let mut invalid = reasons;
    invalid.extend(p.invalid.iter().cloned());
    let shares = p.rec.shares();
    let rec = p.rec;

    let stages: Vec<(String, Unit, Spread)> = rec
        .stages
        .iter()
        .filter(|(_, s)| !s.samples.is_empty())
        .map(|(k, s)| (k.clone(), s.unit, stats::summarise(&s.samples.trimmed(trim))))
        .collect();
    let (total_samples, per_frame_distribution) = rec.frame_total();
    let total = stats::summarise(&total_samples);
    // The verdict is judged on the per-frame total, not on one stage: a run can
    // have a tight decode and a wild convert, and only the sum says whether the
    // headline number is quotable.
    let verdict = stats::verdict(&total, between.as_ref(), load1m, cores);
    let frames_out = rec.frames_out;
    let p_rec_aus = rec.aus_dispatched;
    let mut notes = p.notes;
    if !per_frame_distribution {
        notes.push(
            "the stages did not have matching sample counts, so the total is the sum of the \
             stage means rather than a per-frame distribution: its percentiles are not \
             meaningful and only the mean is."
                .to_string(),
        );
    }
    Arm {
        id: id.to_string(),
        axis: axis.to_string(),
        mode: mode.as_str().to_string(),
        backend: backend.to_string(),
        width: w,
        height: h,
        decode_threads,
        conv_threads,
        wall_s: p.wall_s,
        fps: p.fps,
        total_mean_ms: total.mean,
        shares,
        stages,
        valid: invalid.is_empty(),
        invalid_reasons: invalid,
        verdict,
        between,
        pipeline: p.pipeline,
        blended_mean_ms: p.blended_mean_ms,
        total_spread: total,
        per_frame_distribution,
        frames_out: frames_out,
        aus_dispatched: p_rec_aus,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The run that produced the wrong "edge264 is 15x faster" number looked
    /// valid on its face: it was fast, and it reported frames. A sweep must be
    /// able to mark that arm invalid, or it will redraw the same false
    /// conclusion on a different machine.
    #[test]
    fn an_arm_that_lost_nine_tenths_of_its_frames_is_invalid() {
        let mut rec = Recorder::new();
        rec.stage("decode", Unit::PerAu, "");
        rec.stage("convert", Unit::PerFrame, "");
        for _ in 0..900 {
            rec.aus_dispatched += 1;
        }
        for _ in 0..87 {
            rec.frames_out += 1;
            rec.record("decode", 0.14);
            rec.record("convert", 0.10);
        }
        let (ok, reasons) = rec.validity();
        assert!(!ok);
        assert!(reasons[0].contains("87/900"), "{reasons:?}");
    }

    #[test]
    fn the_mode_caveats_keep_micro_and_pipeline_apart() {
        // The two numbers in this project that must never be compared are
        // separated by a sentence, and a test so the sentence stays.
        assert!(Mode::Micro.caveat().contains("Do not\n                 compare a micro number to a pipeline number")
            || Mode::Micro.caveat().contains("compare a micro number to a pipeline number"));
        assert!(Mode::Pipeline.caveat().contains("dropped"));
    }
}

// ─── the driver ───────────────────────────────────────────────────────────────

/// One input file, with the resolution it is known to contain.
///
/// A capture's frames carry their own resolution, so a resolution sweep needs
/// a capture per resolution. Building them is the caller's job (see
/// `mrsbench gen`) and they are listed here with the resolution they were
/// measured at, so a mismatch between a file and a label is a visible mistake
/// rather than a silently mislabelled arm.
pub struct Input {
    pub path: String,
    pub capture: Capture,
    /// The real geometry, from `probe_resolution` where possible.
    pub res: (usize, usize),
    /// False when the geometry had to be assumed rather than measured.
    #[allow(dead_code)]
    pub probed: bool,
    /// What the container claimed, if it claimed anything. MRSR cannot; an
    /// MRS1 wire capture can, from its handshake.
    #[allow(dead_code)]
    pub declared: Option<(usize, usize)>,
}

impl Input {
    /// Resolve a capture's real geometry.
    ///
    /// **Probed from the bitstream, not taken from a label.** The MRSR
    /// container has nowhere to record a resolution - it is `magic | len |
    /// flags | 7 zero bytes` - so the first version of this read it from
    /// `--res` and then defaulted to 1366x768, which made every arm in a
    /// resolution sweep come out labelled 1366x768. The numbers were real; the
    /// labels were a lie, and a resolution curve with three points all called
    /// the same size is worse than no curve.
    ///
    /// The probe decodes one access unit and asks the decoder what came out.
    /// That is the only source that cannot disagree with the pixels, and it also
    /// catches a `mrsbench gen` output whose sidecar lies about its size.
    pub fn from_capture(cap: Capture) -> Input {
        let declared = cap.width.zip(cap.height);
        let probed = probe_resolution(&cap);
        let res = probed
            .or(declared)
            .unwrap_or(input::DEFAULT_RES);
        Input { path: cap.path.clone(), capture: cap, res, probed: probed.is_some(), declared }
    }
}

/// Decode one access unit and report the picture's real dimensions.
///
/// `None` when it cannot: a capture that does not decode has no geometry to
/// claim, and the arm that uses it is marked invalid anyway.
pub fn probe_resolution(cap: &Capture) -> Option<(usize, usize)> {
    use openh264::decoder::{DecodeOptions};
    use openh264::formats::YUVSource;
    let mut d = openh264::decoder::Decoder::new().ok()?;
    let opts = DecodeOptions::new().flush_after_decode(decode::flush_mode());
    for a in cap.aus.iter().take(4) {
        if let Ok(Some(img)) = d.decode_with_options(cap.payload(a), opts.clone()) {
            let (w, h) = img.dimensions();
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
    }
    None
}

impl Sweep {
    /// Run every arm, `repeats` times each, and assemble the result.
    ///
    /// Repeats are not politeness. `1e006aa` recorded two runs of the same
    /// code at 5.06 ms and 23.86 ms on a loaded host and drew a 4x conclusion
    /// from the pair. The between-run spread of the mean is the only figure
    /// that would have caught it, so it is computed on every arm and it
    /// downgrades the verdict when it is wide.
    pub fn execute(&mut self) -> Vec<Arm> {
        let mut arms: Vec<Arm> = Vec::new();

        // --- axis: resolution, holding everything else fixed ---
        // Each resolution needs its own capture; the axis is only meaningful
        // if the same *content* was encoded at each size, which is the caller's
        // job to arrange and is stated in the arm notes.
        for inp in &self.inputs {
            let id = format!("{}-{}-{}x{}", self.mode.as_str(), self.backend, inp.res.0, inp.res.1);
            let axis = if self.inputs.len() > 1 { "resolution" } else { "single" };
            let mut arm = self.run_arm(&id, axis, inp, decode::conversion_threads(None));
            if self.inputs.len() > 1 {
                arm.notes.push(format!(
                    "resolution axis point: {} ({} access units, {} kB/au). The other points in \
                     this axis are separately encoded captures of comparable content - H.264 cost \
                     moves with profile, reference structure and rate control as well as with \
                     pixel count, so the curve is a curve over captures as much as over \
                     resolution.",
                    inp.path, inp.capture.aus.len(), inp.capture.mean_kb()
                ));
            }
            arms.push(arm);
        }

        // --- axis: conversion thread count ---
        // The `1e006aa` question, and the only way to settle it: a real
        // speedup from splitting work across cores is monotone in thread count
        // and then flattens. A 4x "win" that appeared between two runs on a
        // loaded host is not monotone in anything.
        let base = &self.inputs[0];
        let default_conv = decode::conversion_threads(None);
        // The thread axis only means something for a conversion that can be
        // split. openh264's SIMD writer cannot be - it is a whole-image call
        // behind a `pub(crate)` function - so sweeping thread counts against it
        // would print the same number under several labels and let a reader
        // conclude that threads do or do not help. Saying so is the honest
        // version, and it is why the scalar mode exists.
        let splittable = self.backend == decode::BACKEND_EDGE264 || self.convert.splittable();
        if !splittable {
            let mut arm = self.run_arm(
                &format!("{}-{}-{}x{}-nosplit", self.mode.as_str(), self.backend, base.res.0, base.res.1),
                "convert_threads",
                base,
                default_conv,
            );
            arm.notes.push(
                "the conversion here is openh264's `write_rgba8`, which is a whole-image call \
                 behind a pub(crate) function and cannot be split across cores - so this arm's \
                 thread count cannot affect it and the thread axis was not swept for it. Use \
                 --convert scalar to sweep the row-split conversion, which can."
                    .to_string(),
            );
            arms.push(arm);
        }
        for t in &self.conv_threads {
            if self.conv_threads.len() > 1 && *t == default_conv {
                // The default is already the resolution arm; crossing it again
                // would print the same number twice under two labels.
                continue;
            }
            let id = format!("{}-{}-{}x{}-conv{}", self.mode.as_str(), self.backend, base.res.0, base.res.1, t);
            arms.push(self.run_arm(&id, "convert_threads", base, *t));
        }

        // --- axis: edge264's own decode threading ---
        // Re-checking `5c9b9ce` rather than trusting it. Every edge264 arm
        // carries how many pictures came back, and an arm that lost most of
        // them is invalid, so the fast-looking number cannot be quoted.
        for t in &self.e264_decode_threads {
            if self.backend != decode::BACKEND_EDGE264 {
                continue;
            }
            let id = format!("micro-edge264-{}x{}-dec{}", base.res.0, base.res.1, t);
            let mut arm = self.run_edge(&id, "e264_decode_threads", base, *t);
            arm.notes.push(format!(
                "edge264 asked for {t} internal decoder thread(s) (MRS_E264_THREADS). This is the \
                 `5c9b9ce` finding being re-measured: read frames_out and `valid` BEFORE the \
                 time. A fast arm that lost most of its frames is not a fast arm."
            ));
            arms.push(arm);
        }

        arms
    }

    /// An arm, run `repeats` times, with the between-run spread recorded.
    fn run_arm(&self, id: &str, axis: &str, inp: &Input, conv: usize) -> Arm {
        let repeats = self.repeats.max(1);
        let mut medians = Vec::new();
        let mut last: Option<Pass> = None;
        for r in 0..repeats {
            last = Some(self.one_pass(&inp.capture, conv));
            // The between-run figure is the mean total, not the median: with an
            // even sample count the two medians of a repeat pair can differ by
            // an entire sample step, which is a granularity artefact rather
            // than a measurement.
            medians.push(last.as_ref().map(|p| p.rec.total().mean()).unwrap_or(0.0));
            if r + 1 < repeats {
                log::info!("  repeat {}/{} of {}", r + 1, repeats, id);
            }
        }
        let between = stats::between(medians);
        let p = last.expect("at least one pass");
        let mut arm = to_arm(
            id,
            axis,
            self.mode,
            &self.backend,
            inp.res.0,
            inp.res.1,
            decode::e264_decoder_threads(),
            conv,
            p,
            self.trim,
            between,
            self.machine.load1m_end,
            self.machine.cores_logical,
        );
        if !self.backend_note.is_empty() {
            arm.notes.push(self.backend_note.clone());
        }
        arm
    }

    /// An edge264 arm with a forced internal thread count.
    ///
    /// Run in a **child process**, always, and that is not defensive
    /// programming - it is the only way the result is obtainable. edge264's
    /// internal threading does not merely return the wrong frames on this
    /// platform: `edge264_alloc(n_threads > 0)` aborts inside the library with
    /// `Assertion failed: (m_nMemoryUsageInBytes == 0)` in `~CMemoryAlign`, or
    /// hangs outright. An abort takes the whole benchmark with it, so without
    /// isolation the sweep that was supposed to re-check `5c9b9ce` dies on the
    /// second arm and reports nothing at all.
    ///
    /// The child prints one `MRSBENCH-ARM` line of key=value pairs, which is
    /// parsed here. Not the JSON: the JSON is the diffable artefact and is
    /// written by the child to its own file, referenced from the parent's
    /// output. A hand-parsed one-line summary is enough to put the number in
    /// the table and to say plainly that the process died.
    fn run_edge(&self, id: &str, axis: &str, inp: &Input, dec_threads: i32) -> Arm {
        let conv = decode::conversion_threads(None);
        let previous = std::env::var("MRS_E264_THREADS").ok();
        let out = self.edge_child(inp, dec_threads, conv);
        match previous {
            Some(v) => std::env::set_var("MRS_E264_THREADS", v),
            None => std::env::remove_var("MRS_E264_THREADS"),
        }
        match out {
            Ok((summary, json_path)) => {
                let mut arm = summary.to_arm(id, axis, self.mode, inp, dec_threads, conv);
                arm.notes.push(format!(
                    "run in a child process with MRS_E264_THREADS={dec_threads}, because \
                     edge264's internal threading is not safe to exercise in the process that \
                     has to report the result. The child's own report is at {json_path}."
                ));
                arm
            }
            Err(e) => {
                // A dead child is a result, not a missing one.
                let mut arm = dead_arm(id, axis, self.mode, inp, dec_threads, conv, &e);
                arm.notes.push(
                    "this arm produced no timing because the process did not survive to report \
                     one. That is the finding, and it is stronger than a fast-looking number                      with missing frames would have been."
                        .to_string(),
                );
                arm
            }
        }
    }

    /// Run one edge264 arm in a child process and collect its summary line.
    fn edge_child(
        &self,
        inp: &Input,
        dec_threads: i32,
        conv: usize,
    ) -> Result<(ChildSummary, String), String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let json_path = std::env::temp_dir().join(format!(
            "mrsbench-arm-{}-{dec_threads}.json",
            std::process::id()
        ));
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("arm")
            .arg(&inp.path)
            .arg("--backend")
            .arg(decode::BACKEND_EDGE264)
            .arg("--n")
            .arg(self.iters.to_string())
            .arg("--warmup")
            .arg(self.warmup.to_string())
            .arg("--conv-threads")
            .arg(conv.to_string())
            .arg("--e264-threads")
            .arg(dec_threads.to_string())
            .arg("--convert")
            .arg(self.convert.as_str())
            .arg("--trim")
            .arg(self.trim.to_string())
            .arg("--dirty-pct")
            .arg(self.dirty_pct.to_string())
            .arg("--json")
            .arg(&json_path)
            .arg("--quiet")
            .env("MRS_E264_THREADS", dec_threads.to_string());
        let out = run_child(&mut cmd, self.child_timeout)?;
        if out.timed_out {
            return Err(format!(
                "the child arm did not finish within {:.0}s and was killed. A configuration \
                 that never terminates is a result too: this is what edge264's internal \
                 threading does on this platform.",
                self.child_timeout.as_secs_f64()
            ));
        }
        if !out.status.success() {
            // The last few lines of the child's stderr, minus this tool's own
            // log lines: what is wanted is the assertion message or the signal,
            // not "900 access units, 30 keyframes" on top of it.
            let err = out.stderr.clone();
            let tail: Vec<&str> = err
                .lines()
                .filter(|l| !l.starts_with('['))
                .rev()
                .take(3)
                .collect();
            let tail: Vec<&str> = tail.into_iter().rev().collect();
            return Err(format!(
                "the child process {:?} did not exit cleanly: {}",
                out.status.code().map(|c| format!("exit {c}")).unwrap_or_else(|| {
                    // A status with no code is a signal. On Unix the signal
                    // number is what the shell would print, and naming it is
                    // more use than "killed".
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        match out.status.signal() {
                            Some(sig) => format!("killed by signal {sig} (SIGABRT=6, SIGSEGV=11)"),
                            None => "terminated abnormally".to_string(),
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        "terminated abnormally".to_string()
                    }
                }),
                {
                    let t = tail.join(" | ");
                    if t.is_empty() { String::new() } else { format!("\n      last output: {t}") }
                }
            ));
        }
        let stdout = out.stdout.clone();
        let line = stdout
            .lines()
            .find(|l| l.starts_with(SUMMARY_PREFIX))
            .ok_or_else(|| format!("the child produced no {SUMMARY_PREFIX} line:\n{stdout}"))?;
        let mut summary = parse_summary(line)?;
        for l in stdout.lines().filter(|l| l.starts_with(REASON_PREFIX)) {
            summary.verdict_reasons.push(l[REASON_PREFIX.len()..].to_string());
        }
        Ok((summary, json_path.display().to_string()))
    }

    /// One pass, with the conversion thread count forced for this call.
    fn one_pass(&self, cap: &Capture, conv: usize) -> Pass {
        match self.mode {
            Mode::Micro => pass_micro(
                cap,
                &self.backend,
                self.iters,
                self.warmup,
                self.trim,
                self.dirty_pct,
                self.convert,
                conv,
            ),
            Mode::Pipeline => {
                let cfg = Config {
                    transport: self.transport,
                    feed_fps: self.feed_fps,
                    iters: self.iters,
                    warmup: self.warmup,
                    dirty_pct: self.dirty_pct,
                    conv_threads: Some(conv),
                    e264_decode_threads: decode::e264_decoder_threads(),
                    backend: self.backend.clone(),
                    backend_note: self.backend_note.clone(),
                    sockbuf: self.sockbuf,
                };
                pass_pipeline(cap, &cfg).expect("pipeline pass")
            }
        }
    }
}

// ─── one arm, in a child process, as a parseable line ─────────────────────────

/// The prefix of the one-line summary a child arm prints.
///
/// Not JSON, on purpose: the JSON is the diffable artefact and belongs in a
/// file, while this line exists to be read back by a parent process in a
/// benchmark that is running a *library which aborts*. One `key=value` line per
/// key=value pair needs no parser and no dependency, and a malformed one is a
/// clear error rather than a silently missing field.
pub const SUMMARY_PREFIX: &str = "MRSBENCH-ARM ";

/// Prefix for a reason, on its own line, taken **verbatim**.
///
/// The one-line summary is space-separated, so prose in it has to be stripped of
/// spaces. That is fine for a machine to read back and miserable for a person,
/// and the reasons are the part a person most needs to read - a child that died
/// with `assertion failed` is the whole finding. So reasons go on their own
/// lines, unmodified, and the parent keeps them as written.
pub const REASON_PREFIX: &str = "MRSBENCH-REASON ";

/// A child arm's headline figures.
#[derive(Debug, Default, Clone)]
pub struct ChildSummary {
    pub backend: String,
    pub width: usize,
    pub height: usize,
    pub frames_out: u64,
    pub aus_dispatched: u64,
    pub errors: u64,
    pub none_out: u64,
    pub dropped: u64,
    pub decode_p50: f64,
    pub convert_p50: f64,
    pub present_p50: f64,
    pub total_p50: f64,
    pub total_mean: f64,
    pub decode_samples: usize,
    pub convert_samples: usize,
    pub verdict: String,
    pub verdict_reasons: Vec<String>,
    pub invalid_reasons: Vec<String>,
    pub notes: Vec<String>,
}

fn parse_summary(line: &str) -> Result<ChildSummary, String> {
    let mut s = ChildSummary::default();
    for kv in line[SUMMARY_PREFIX.len()..].split(' ') {
        if kv.is_empty() {
            continue;
        }
        let (k, v) = kv
            .split_once('=')
            .ok_or_else(|| format!("summary field {kv:?} is not key=value"))?;
        let num = |v: &str| v.parse::<f64>().unwrap_or(0.0);
        let inum = |v: &str| v.parse::<i64>().unwrap_or(0) as usize;
        match k {
            "backend" => s.backend = v.to_string(),
            "w" => s.width = inum(v),
            "h" => s.height = inum(v),
            "frames_out" => s.frames_out = inum(v) as u64,
            "aus" => s.aus_dispatched = inum(v) as u64,
            "errors" => s.errors = inum(v) as u64,
            "none" => s.none_out = inum(v) as u64,
            "dropped" => s.dropped = inum(v) as u64,
            "dec_p50" => s.decode_p50 = num(v),
            "conv_p50" => s.convert_p50 = num(v),
            "pres_p50" => s.present_p50 = num(v),
            "tot_p50" => s.total_p50 = num(v),
            "tot_mean" => s.total_mean = num(v),
            "dec_n" => s.decode_samples = inum(v),
            "conv_n" => s.convert_samples = inum(v),
            "verdict" => s.verdict = v.to_string(),
            // Kept for compatibility with a summary written before the reason
            // lines existed; an empty field means none, since splitting "" on
            // ';' would otherwise yield one empty member and mark a good arm
            // invalid with a blank explanation.
            // One token per reason, so no splitting: prose went through `clean()`
            // on the way out, which turned its spaces and semicolons into underscores.
            "vreason" => {
                if !v.is_empty() {
                    s.verdict_reasons.push(v.to_string());
                }
            }
            "bad" => {
                if !v.is_empty() {
                    s.invalid_reasons.push(v.to_string());
                }
            }
            "note" => s.notes.push(v.to_string()),
            other => return Err(format!("unknown summary field {other:?}")),
        }
    }
    if s.backend.is_empty() {
        return Err("summary line has no backend".into());
    }
    Ok(s)
}

/// Print the summary line. Everything is one token: no spaces, no newlines, and
/// any `;` or `=` in prose stripped, so the parent can split on single
/// characters without a quoting scheme.
pub fn print_summary(p: &Pass, rec: &Recorder, res: (usize, usize), verdict: &Verdict) {
    let backend = if p.backend.is_empty() { "unknown" } else { p.backend.as_str() };
    let (_valid, bad) = rec.validity();
    let f = |k: &str, v: String| format!("{k}={v} ");
    let clean = |s: &str| s.replace([';', '=', ' '], "_").replace(['\n', '\r'], " ");
    let g = |n: &str| -> String {
        rec.spread(n, 0.0)
            .map(|x| format!("{:.4}", x.p50))
            .unwrap_or_else(|| "0".into())
    };
    let gn = |n: &str| -> String {
        rec.spread(n, 0.0)
            .map(|x| x.n.to_string())
            .unwrap_or_else(|| "0".into())
    };
    let t = rec.total();
    let ts = stats::summarise(&t);
    let mut out = String::from(SUMMARY_PREFIX);
    out += &f("backend", backend.to_string());
    out += &f("w", res.0.to_string());
    out += &f("h", res.1.to_string());
    out += &f("frames_out", rec.frames_out.to_string());
    out += &f("aus", rec.aus_dispatched.to_string());
    out += &f("errors", rec.errors.to_string());
    out += &f("none", rec.none_out.to_string());
    out += &f("dropped", rec.dropped_at_present.to_string());
    out += &f("dec_p50", g("decode"));
    out += &f("conv_p50", g("convert"));
    out += &f("pres_p50", g("present"));
    out += &f("tot_p50", format!("{:.4}", ts.p50));
    out += &f("tot_mean", format!("{:.4}", ts.mean));
    out += &f("dec_n", gn("decode"));
    out += &f("conv_n", gn("convert"));
    out += &f("verdict", verdict.level.clone());
    for r in verdict.reasons.iter().chain(bad.iter()) {
        out += &f("vreason", clean(r));
    }
    out += &f("vreason", String::new());
    out += &f("bad", String::new());
    for n in &p.notes {
        out += &f("note", clean(n));
    }
    println!("{} ", out.trim_end());
    // The verbatim lines, after the token line, so a person reading the child's
    // output sees the reasons as prose and a parent reading it sees the tokens.
    for r in verdict.reasons.iter().chain(bad.iter()) {
        println!("{REASON_PREFIX}{r}");
    }
}

impl ChildSummary {
    /// Rebuild an `Arm` from the child's line, so the parent's table and JSON
    /// have the same shape whether the arm ran in-process or in a child.
    pub fn to_arm(
        &self,
        id: &str,
        axis: &str,
        mode: Mode,
        inp: &Input,
        dec_threads: i32,
        conv: usize,
    ) -> Arm {
        let stages = vec![
            ("decode".to_string(), Unit::PerAu, spread_from(self.decode_p50, self.decode_samples)),
            ("convert".to_string(), Unit::PerFrame, spread_from(self.convert_p50, self.convert_samples)),
            ("present".to_string(), Unit::PerFrame, spread_from(self.present_p50, 0)),
        ];
        let per_frame: f64 = stages
            .iter()
            .filter(|(k, _, _)| k != "present")
            .map(|(_, _, s)| s.mean)
            .sum();
        let mut invalid = self.invalid_reasons.clone();
        if self.frames_out == 0 {
            invalid.push("no frames came out of the decoder".into());
        } else if self.aus_dispatched > 0 && self.frames_out * 10 < self.aus_dispatched {
            invalid.push(format!(
                "only {}/{} access units produced a picture ({:.1}%)",
                self.frames_out,
                self.aus_dispatched,
                self.frames_out as f64 * 100.0 / self.aus_dispatched as f64
            ));
        }
        let total_share = per_frame.max(1e-9);
        let shares = vec![
            (
                "decode".to_string(),
                self.decode_p50 / total_share,
            ),
            (
                "convert".to_string(),
                self.convert_p50 / total_share,
            ),
            (
                "present".to_string(),
                self.present_p50 / total_share,
            ),
        ];
        Arm {
            id: id.to_string(),
            axis: axis.to_string(),
            mode: mode.as_str().to_string(),
            backend: self.backend.clone(),
            width: inp.res.0,
            height: inp.res.1,
            decode_threads: dec_threads,
            conv_threads: conv,
            wall_s: 0.0,
            fps: 0.0,
            total_mean_ms: self.total_mean,
            total_spread: spread_from(self.total_p50, self.decode_samples.max(self.convert_samples)),
            per_frame_distribution: false,
            frames_out: self.frames_out,
            aus_dispatched: self.aus_dispatched,
            stages,
            shares,
            valid: invalid.is_empty(),
            invalid_reasons: invalid,
            verdict: Verdict {
                level: if self.verdict.is_empty() { "unknown".into() } else { self.verdict.clone() },
                reasons: self.verdict_reasons.clone(),
            },
            between: None,
            pipeline: None,
            blended_mean_ms: None,
            notes: self.notes.clone(),
        }
    }
}

/// A `Spread` reconstructed from a p50 and a count.
///
/// Deliberately minimal: the child reports percentiles as a line, and inventing
/// an IQR or a p90/p50 from a p50 would be worse than leaving them at zero. The
/// JSON for the arm is the child's own file, which has all of them.
fn spread_from(p50: f64, n: usize) -> Spread {
    Spread { n, p50, p90: p50, p95: p50, p99: p50, p999: p50, min: 0.0, max: 0.0, mean: p50, ..Default::default() }
}

/// An arm that produced nothing because the process died.
fn dead_arm(
    id: &str,
    axis: &str,
    mode: Mode,
    inp: &Input,
    dec_threads: i32,
    conv: usize,
    why: &str,
) -> Arm {
    let zero = Spread::default();
    let mut arm = Arm {
        id: id.to_string(),
        axis: axis.to_string(),
        mode: mode.as_str().to_string(),
        backend: decode::BACKEND_EDGE264.to_string(),
        width: inp.res.0,
        height: inp.res.1,
        decode_threads: dec_threads,
        conv_threads: conv,
        wall_s: 0.0,
        fps: 0.0,
        total_mean_ms: 0.0,
        total_spread: zero,
        per_frame_distribution: false,
        frames_out: 0,
        aus_dispatched: 0,
        stages: Vec::new(),
        shares: Vec::new(),
        valid: false,
        invalid_reasons: vec![format!(
            "the process did not survive this configuration: {why}. No timing exists, and none \\
             is reported: an arm that does not survive to be measured cannot also be a fast \
             one."
        )],
        verdict: Verdict { level: "unusable".into(), reasons: vec!["the process crashed".into()] },
        between: None,
        pipeline: None,
        blended_mean_ms: None,
        notes: Vec::new(),
    };
    arm.total_spread = Spread::default();
    arm.notes.push("nothing was measured".into());
    let _ = zero;
    arm
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn a_summary_line_round_trips() {
        let line = format!(
            "{SUMMARY_PREFIX}backend=edge264 w=1366 h=768 frames_out=200 aus=200 errors=0 none=0 \
             dropped=0 dec_p50=1.3170 conv_p50=0.7450 pres_p50=0.1430 tot_p50=2.1540 \
             tot_mean=2.1620 dec_n=200 conv_n=200 verdict=moderate vreason=host_load_6.40 \
             vreason= note=probed_from_the_bitstream"
        );
        let s = parse_summary(&line).expect("parses");
        assert_eq!(s.backend, "edge264");
        assert_eq!((s.width, s.height), (1366, 768));
        assert_eq!(s.frames_out, 200);
        assert!((s.decode_p50 - 1.317).abs() < 1e-9);
        // Reasons are one token each, prose-stripped by `clean()` on the way out.
        assert_eq!(s.verdict_reasons, vec!["host_load_6.40"]);
        assert_eq!(s.notes, vec!["probed_from_the_bitstream"]);
    }

    /// A clean run writes `bad=` with nothing after it. Read back as one empty
    /// reason it would mark a good arm invalid with a blank explanation, which is
    /// the worst of both worlds.
    #[test]
    fn an_empty_reason_list_reads_back_as_no_reasons() {
        let s = parse_summary(&format!("{SUMMARY_PREFIX}backend=edge264 w=1 h=1 vreason= note=x"))
            .expect("parses");
        assert!(s.invalid_reasons.is_empty(), "{:?}", s.invalid_reasons);
        assert!(s.verdict_reasons.is_empty(), "{:?}", s.verdict_reasons);
        assert_eq!(s.notes, vec!["x"]);
    }

    #[test]
    fn a_line_with_an_unknown_field_is_refused_rather_than_ignored() {
        // Silently dropping a field is how a child's report loses a number the
        // parent believes it has.
        let e = parse_summary(&format!("{SUMMARY_PREFIX}backend=x w=1 nonsense=2")).unwrap_err();
        assert!(e.contains("nonsense"), "{e}");
    }

    #[test]
    fn a_dead_child_becomes_an_invalid_arm_not_a_missing_one() {
        let a = dead_arm(
            "micro-edge264-1366x768-dec2",
            "e264_decode_threads",
            Mode::Micro,
            &Input {
                path: "/tmp/x.mrsr".into(),
                capture: Capture {
                    bytes: Vec::new(),
                    aus: Vec::new(),
                    path: "/tmp/x.mrsr".into(),
                    digest: "x".into(),
                    container: "MRSR",
                    width: None,
                    height: None,
                },
                res: (1366, 768),
                probed: false,
                declared: None,
            },
            2,
            8,
            "killed by signal 6 (SIGABRT=6, SIGSEGV=11)",
        );
        assert!(!a.valid);
        assert!(a.invalid_reasons[0].contains("signal 6"), "{:?}", a.invalid_reasons);
        assert_eq!(a.verdict.level, "unusable");
        // And crucially: not zero, not fast, just absent.
        assert_eq!(a.total_mean_ms, 0.0);
        assert!(a.stages.is_empty());
    }
}

/// What a child process produced.
struct ChildOut {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Run a child with a deadline, and kill it if it overruns.
///
/// `std::process::Command::output()` waits for the child indefinitely, and
/// edge264's internal threading does not only abort on this platform - it also
/// stops making progress, indefinitely. Measured: with `MRS_E264_THREADS` at 1,
/// 4 or 8, forty access units did not finish in 30 seconds; at 2 the process
/// aborted inside the library. Without a deadline the sweep that was supposed
/// to record that hangs on the second arm and reports nothing, which is the
/// worst outcome available: not a wrong number, but no number.
///
/// The child's output is drained on two threads while the parent polls, so a
/// child that fills its pipe buffer cannot deadlock against a parent that is
/// only polling for exit.
fn run_child(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Result<ChildOut, String> {
    use std::io::Read;
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning the child arm: {e}"))?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let so_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.read_to_end(&mut v);
        v
    });
    let se_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = se.read_to_end(&mut v);
        v
    });

    let deadline = std::time::Instant::now() + timeout;
    // `None` until the child is seen to have exited. Assigned inside the loop
    // and read after it, so the initial value is never read - but the borrow
    // checker needs the binding to exist before the loop that fills it.
    #[allow(unused_assignments)]
    let mut status: Option<std::process::ExitStatus> = None;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                status = Some(st);
                break;
            }
            Ok(None) => {}
            Err(e) => return Err(format!("waiting for the child arm: {e}")),
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            // `kill` is a signal, not a wait: reap so the output threads below
            // see EOF rather than blocking on a pipe the dead child still holds.
            status = child.wait().ok();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // A child that was killed could not always be reaped into a status. The
    // caller only reaches that case on a timeout, where the status is not
    // consulted, so a synthetic success is not a number anyone reads.
    #[cfg(unix)]
    let status = status.unwrap_or(std::os::unix::process::ExitStatusExt::from_raw(0));
    #[cfg(not(unix))]
    let status = status.unwrap_or_else(|| {
        std::process::Command::new("true").status().expect("a status from /bin/true")
    });
    let stdout = String::from_utf8_lossy(&so_out.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&se_out.join().unwrap_or_default()).to_string();
    Ok(ChildOut { status, stdout, stderr, timed_out })
}
