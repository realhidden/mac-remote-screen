//! Where the frame time goes, kept apart.
//!
//! The single most useful thing in `1e006aa` was splitting one blended
//! "decode ms" number into decode, convert, allocation, SIMD write and channel
//! swap, and the reason is worth keeping in the shape of this file: a blended
//! number cannot tell you which half to fix. It reported 104.6 ms/frame as
//! "decode" for a day, and 71-74% of it was colour conversion.
//!
//! Every stage here is recorded in milliseconds per iteration, with its own
//! sample vector, and the recorder knows which *unit* a stage is in - per
//! access unit, per batch, per frame - because a per-batch stage divided by the
//! frame count is a category error and this tool refuses to make it silently.
//!
//! Stages are not a fixed set. `Stage` is a string key so a backend can add its
//! own (`convert.alloc`, `e264.decode_nal`, `present.dirty`) and the JSON
//! carries them, rather than the set being whatever the first backend happened
//! to measure.

use super::json::J;
use super::stats::{self, Samples, Spread};

/// What one iteration of a stage corresponds to. Stated in the output, because
/// `scan` happens once per batch and everything else once per frame, and adding
/// a per-batch mean to a per-frame mean produces a number about nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    PerAu,
    PerBatch,
    PerFrame,
    PerSecond,
}

impl Unit {
    pub fn as_str(self) -> &'static str {
        match self {
            Unit::PerAu => "per-au",
            Unit::PerBatch => "per-batch",
            Unit::PerFrame => "per-frame",
            Unit::PerSecond => "per-second",
        }
    }
}

#[derive(Clone)]
pub struct Stage {
    pub unit: Unit,
    pub samples: Samples,
    /// Iterations observed. For a stage that does not fire every frame - a
    /// batch is only as big as what one read produced - this is the count of
    /// *opportunities*, and it is recorded separately from the sample count so
    /// "this fired 300 times out of 900 frames" is visible.
    pub iterations: u64,
    /// Running total and count, so a window's mean is a subtraction rather
    /// than a rescan. This is what makes the sustained mode's per-second
    /// windows exact instead of interpolated: the pipeline snapshots these
    /// once a second and the difference is the window.
    pub sum: f64,
    pub count: u64,
    /// Human note about what is inside this number, and what is excluded.
    #[allow(dead_code)]
    pub note: Option<String>,
}

impl Stage {
    pub fn new(unit: Unit, note: &str) -> Self {
        Stage {
            unit,
            samples: Samples::with_capacity(4096),
            iterations: 0,
            sum: 0.0,
            count: 0,
            note: if note.is_empty() { None } else { Some(note.to_string()) },
        }
    }

    #[allow(dead_code)]
    /// Mean over the samples recorded since `from` (a previous snapshot of
    /// `(sum, count)`), or 0.0 if the stage did not fire in between.
    #[allow(dead_code)]
    pub fn mean_since(&self, from: (f64, u64)) -> f64 {
        let n = self.count.saturating_sub(from.1);
        if n == 0 {
            return 0.0;
        }
        (self.sum - from.0) / n as f64
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> (f64, u64) {
        (self.sum, self.count)
    }
}

/// Every stage of one run, plus the derived facts.
#[derive(Clone)]
pub struct Recorder {
    pub stages: Vec<(String, Stage)>,
    /// Counter of frames the decoder was handed, and frames it returned.
    pub aus_dispatched: u64,
    pub frames_out: u64,
    /// Frames the decoder consumed without producing a picture.
    pub none_out: u64,
    pub errors: u64,
    pub first_error: Option<String>,
    /// Decoded frames the display could not take (the depth-1 slot was full).
    pub dropped_at_present: u64,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Recorder {
            stages: Vec::new(),
            aus_dispatched: 0,
            frames_out: 0,
            none_out: 0,
            errors: 0,
            first_error: None,
            dropped_at_present: 0,
        }
    }

    pub fn stage(&mut self, name: &str, unit: Unit, note: &str) -> &mut Stage {
        if let Some(i) = self.stages.iter().position(|(k, _)| k == name) {
            return &mut self.stages[i].1;
        }
        self.stages.push((name.to_string(), Stage::new(unit, note)));
        let last = self.stages.len() - 1;
        &mut self.stages[last].1
    }

    #[inline]
    pub fn record(&mut self, name: &str, ms: f64) {
        if let Some(i) = self.stages.iter().position(|(k, _)| k == name) {
            let s = &mut self.stages[i].1;
            s.sum += ms;
            s.count += 1;
            s.samples.push(ms);
            s.iterations += 1;
        }
    }

    /// Merge another recorder's stage into this one, keeping the running totals
    /// consistent. Used to fold the render thread's `present` samples back into
    /// the reader's recorder, since they are one stage split across two
    /// threads.
    pub fn merge(&mut self, other: &Recorder) {
        for (k, s) in &other.stages {
            if let Some(i) = self.stages.iter().position(|(n, _)| n == k) {
                let d = &mut self.stages[i].1;
                d.sum += s.sum;
                d.count += s.count;
                d.samples.v.extend(s.samples.v.iter().copied());
                d.samples.truncated |= s.samples.truncated;
                d.samples.dropped_samples += s.samples.dropped_samples;
                d.iterations += s.iterations;
            } else {
                self.stages.push((k.clone(), s.clone()));
            }
        }
    }

    /// The per-frame cost, as a distribution rather than a single number.
    ///
    /// `decode`, `convert` and `present` are recorded once per access unit in
    /// the same order, so sample *i* of each is the same frame and the three
    /// can be added elementwise. That gives a real per-frame total with a real
    /// p50, p90 and p95 - which is what the verdict needs, and what a
    /// single-element vector cannot supply.
    ///
    /// Summing percentiles instead would be the classic error:
    /// p95(decode) + p95(convert) is the p95 of nothing, because the two do
    /// not peak on the same frame. When the stage sample counts do not line
    /// up - a pipeline run, where `present` is on another thread and the
    /// counts differ - the fall-back is the sum of the means, and the returned
    /// flag says so, so a caller cannot quote a percentile that is not there.
    pub fn frame_total(&self) -> (Samples, bool) {
        let parts: Vec<&Stage> = self
            .stages
            .iter()
            .filter(|(_, s)| (s.unit == Unit::PerFrame || s.unit == Unit::PerAu) && !s.samples.is_empty())
            .map(|(_, s)| s)
            .collect();
        if parts.len() >= 2 {
            let n = parts.iter().map(|s| s.samples.len()).min().unwrap_or(0);
            if n > 0 && parts.iter().all(|s| s.samples.len() == n) {
                let mut out = Samples::with_capacity(n);
                for i in 0..n {
                    out.v.push(parts.iter().map(|s| s.samples.v[i]).sum());
                }
                return (out, true);
            }
        }
        let frames = self.frames_out.max(1) as f64;
        let per_frame: f64 = parts.iter().map(|s| s.samples.v.iter().sum::<f64>() / frames).sum();
        (Samples { v: vec![per_frame], limit: usize::MAX, truncated: false, dropped_samples: 0 }, false)
    }

    pub fn total(&self) -> Samples {
        self.frame_total().0
    }

    /// Fraction of the measured per-frame work each stage accounts for.
    pub fn shares(&self) -> Vec<(String, f64)> {
        let frames = self.frames_out.max(1) as f64;
        let total: f64 = self
            .stages
            .iter()
            .filter(|(_, s)| s.unit != Unit::PerBatch && s.unit != Unit::PerSecond)
            .map(|(_, s)| s.samples.v.iter().sum::<f64>() / frames)
            .sum();
        if total <= 0.0 {
            return Vec::new();
        }
        self.stages
            .iter()
            .filter(|(_, s)| s.unit != Unit::PerBatch && s.unit != Unit::PerSecond && !s.samples.is_empty())
            .map(|(k, s)| (k.clone(), s.samples.v.iter().sum::<f64>() / frames / total))
            .collect()
    }

    pub fn spread(&self, name: &str, trim: f64) -> Option<Spread> {
        let s = self
            .stages
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, s)| stats::summarise(&s.samples.trimmed(trim)))?;
        Some(s)
    }

    #[allow(dead_code)]
    pub fn note(&self, name: &str) -> Option<String> {
        self.stages
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, s)| s.note.clone())
    }

    /// What the run produced, and whether that is a sane thing to be quoting.
    ///
    /// A decoder that returns no pictures, or returns far fewer than it was
    /// given, is not fast - it is broken, and the number it produces is
    /// meaningless. `5c9b9ce` is the worked example: edge264 with its internal
    /// threading on appeared to decode at 0.14 ms/frame while 87 of 900 frames
    /// ever came out. That must not be reportable as a result, so it is not.
    pub fn validity(&self) -> (bool, Vec<String>) {
        let mut reasons = Vec::new();
        if self.frames_out == 0 {
            reasons.push("no frames came out of the decoder".into());
        } else if self.aus_dispatched > 0 && self.frames_out * 10 < self.aus_dispatched {
            let pct = self.frames_out as f64 * 100.0 / self.aus_dispatched as f64;
            reasons.push(format!(
                "only {}/{} access units produced a picture ({:.1}%) - the per-frame \
                 cost is of the work that did happen, not of the stream",
                self.frames_out, self.aus_dispatched, pct
            ));
        }
        if self.errors > 0 {
            reasons.push(format!(
                "{} decode error(s){}",
                self.errors,
                self.first_error
                    .as_ref()
                    .map(|e| format!(", first: {e}"))
                    .unwrap_or_default()
            ));
        }
        if self.none_out > 0 && self.aus_dispatched > 0 && self.none_out * 2 > self.aus_dispatched {
            reasons.push(format!(
                "{}/{} decode calls produced no picture",
                self.none_out, self.aus_dispatched
            ));
        }
        (reasons.is_empty(), reasons)
    }

    /// The stage that dominates, and by how much. Reported rather than
    /// asserted, because "which stage dominates" is the question and the
    /// answer has changed with the machine.
    #[allow(dead_code)]
    pub fn dominant(&self) -> Option<(String, f64)> {
        let shares = self.shares();
        shares
            .into_iter()
            .filter(|(k, _)| k != "total")
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
    }

    #[allow(dead_code)]
    pub fn to_json(&self, trim: f64) -> J {
        let mut fields: Vec<(&str, J)> = Vec::new();
        for (k, s) in &self.stages {
            let cut = stats::summarise(&s.samples.trimmed(trim));
            let raw = stats::summarise(&s.samples);
            fields.push((
                k,
                J::obj(vec![
                    ("unit", J::s(s.unit.as_str())),
                    ("iterations", J::Int(s.iterations as i64)),
                    ("samples", J::Int(s.samples.len() as i64)),
                    ("note", J::opt_s(s.note.as_deref())),
                    ("p50_ms", J::num(cut.p50)),
                    ("p90_ms", J::num(cut.p90)),
                    ("p95_ms", J::num(cut.p95)),
                    ("p99_ms", J::num(cut.p99)),
                    ("p999_ms", J::num(cut.p999)),
                    ("min_ms", J::num(cut.min)),
                    ("max_ms", J::num(cut.max)),
                    ("mean_ms", J::num(cut.mean)),
                    ("iqr_ms", J::num(cut.iqr)),
                    ("p90_over_p50", J::num(cut.p90_over_p50)),
                    ("cv", J::num(cut.cv)),
                    ("trimmed_samples", J::Int(s.samples.len() as i64 - cut.n as i64)),
                    ("untrimmed_p50_ms", J::num(raw.p50)),
                    ("untrimmed_p95_ms", J::num(raw.p95)),
                    ("samples_truncated", J::Bool(s.samples.truncated)),
                ]),
            ));
        }
        let (t, per_frame_distribution) = self.frame_total();
        let c = stats::summarise(&t);
        let _ = per_frame_distribution;
        fields.push((
            "total",
            J::obj(vec![
                (
                    "note",
                    J::s(
                        "sum of per-frame and per-AU stage means. NOT wall clock: it \
                         excludes the depth-1 channel handoff, the reader thread's \
                         scheduling, and the blocking wait inside read()",
                    ),
                ),
                ("mean_ms", J::num(c.mean)),
                ("p50_ms", J::num(c.p50)),
                ("p90_ms", J::num(c.p90)),
                ("p95_ms", J::num(c.p95)),
                ("p99_ms", J::num(c.p99)),
                ("samples", J::Int(c.n as i64)),
                (
                    "per_frame_distribution",
                    J::Bool(per_frame_distribution),
                ),
                (
                    "per_frame_distribution_note",
                    J::s(
                        "true when decode/convert/present had the same sample count and could \
                         be added elementwise, so the percentiles above are percentiles of a \
                         real per-frame total. false means the fall-back - the sum of the stage \
                         means as a single figure - and the percentiles then carry no \
                         information.",
                    ),
                ),
            ]),
        ));
        J::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec_with(conv: &[f64], dec: &[f64]) -> Recorder {
        let mut r = Recorder::new();
        r.stage("decode", Unit::PerAu, "the decoder call");
        r.stage("convert", Unit::PerFrame, "YUV to BGRA");
        r.frames_out = dec.len() as u64;
        r.aus_dispatched = dec.len() as u64;
        for d in dec {
            r.record("decode", *d);
        }
        for c in conv {
            r.record("convert", *c);
        }
        r
    }

    #[test]
    fn shares_sum_to_one_and_name_the_dominant_stage() {
        let r = rec_with(&[4.0, 4.0, 4.0], &[1.0, 1.0, 1.0]);
        let shares = r.shares();
        let sum: f64 = shares.iter().map(|(_, v)| v).sum();
        assert!((sum - 1.0).abs() < 1e-9, "shares summed to {sum}");
        assert_eq!(r.dominant().unwrap().0, "convert");
        // 4 of 5 ms: 80%. This is the 71-74% claim as an arithmetic identity.
        let c = shares.iter().find(|(k, _)| k == "convert").unwrap().1;
        assert!((c - 0.8).abs() < 1e-9, "convert share {c}");
    }

    /// A per-batch stage must not be folded into the per-frame total as though
    /// it fired once per frame.
    #[test]
    fn a_per_batch_stage_is_excluded_from_shares() {
        let mut r = rec_with(&[4.0], &[1.0]);
        r.stage("scan", Unit::PerBatch, "per batch");
        r.record("scan", 2.0);
        let shares = r.shares();
        assert!(!shares.iter().any(|(k, _)| k == "scan"), "{shares:?}");
        let sum: f64 = shares.iter().map(|(_, v)| v).sum();
        assert!((sum - 1.0).abs() < 1e-9);
    }

    /// The `5c9b9ce` trap, made structural: a decoder that returns 87 frames of
    /// 900 cannot be reported as a valid result, however fast it looked.
    #[test]
    fn a_decoder_that_returns_almost_nothing_is_invalid() {
        let mut r = rec_with(&[0.1; 87], &[0.1; 87]);
        r.aus_dispatched = 900;
        let (ok, reasons) = r.validity();
        assert!(!ok);
        assert!(reasons.iter().any(|x| x.contains("87/900")), "{reasons:?}");
    }

    #[test]
    fn a_clean_run_is_valid() {
        let r = rec_with(&[4.0; 100], &[1.0; 100]);
        let (ok, reasons) = r.validity();
        assert!(ok, "{reasons:?}");
    }

    #[test]
    fn zero_frames_is_never_valid() {
        let mut r = Recorder::new();
        r.aus_dispatched = 900;
        let (ok, reasons) = r.validity();
        assert!(!ok);
        assert!(reasons[0].contains("no frames"));
    }

    #[test]
    fn errors_are_named_not_counted_silently() {
        let mut r = rec_with(&[1.0; 10], &[1.0; 10]);
        r.errors = 3;
        r.first_error = Some("boom".into());
        let (ok, reasons) = r.validity();
        assert!(!ok);
        assert!(reasons.iter().any(|x| x.contains("first: boom")), "{reasons:?}");
    }

    #[test]
    fn stage_creation_is_idempotent_by_name() {
        let mut r = Recorder::new();
        r.stage("decode", Unit::PerAu, "a");
        r.stage("decode", Unit::PerAu, "b");
        assert_eq!(r.stages.len(), 1);
        assert_eq!(r.stages[0].1.note.as_deref(), Some("a"));
    }
}
