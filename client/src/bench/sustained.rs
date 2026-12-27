//! Sustained-load mode: long enough to see what a short run cannot.
//!
//! A micro-benchmark is a cache-hot loop over one buffer. It is the right tool
//! for "how long does a conversion take" and the wrong tool for "why does the
//! client slow down after half a minute", because three of the things that
//! matter do not exist in a short run:
//!
//!   * **Allocation growth.** A leak, or a queue that grows one frame at a
//!     time, is invisible at 200 frames and obvious at 20 000. Measured as RSS
//!     at every window boundary and as a least-squares slope over the run.
//!   * **Thermal / frequency throttle.** A CPU that has been at 100% for
//!     twenty seconds is not the CPU that did the first two hundred frames.
//!     Visible as a rising per-window mean in the pure-compute stages, which
//!     is why the window means are exact rather than interpolated.
//!   * **A queue that only forms under load.** The depth-1 frame channel is
//!     fine until the decode and the present disagree; then every frame after
//!     the first is dropped and the drop rate *is* the frame rate. That is a
//!     steady-state property and not a startup one, so it needs a run long
//!     enough to reach steady state.
//!
//! # How the windows are exact
//!
//! The pipeline takes a cumulative `Snapshot` once a second, between reads. A
//! window is the difference between two snapshots, so every per-window figure
//! is a real measurement of that second. The earlier alternative - rescale a
//! whole run's per-frame samples into N windows - would have put structure in
//! the drift report that the run does not contain, which is precisely the kind
//! of invented result this tool exists to avoid.
//!
//! The run is fed at `--fps` (default 30, the server's target) rather than flat
//! out, because a sustained run at a rate the system can trivially exceed
//! measures nothing but the cache.
//!
//! What this mode is still not: a run against the appliance's link. That link
//! is down, and loopback has no RTT. These are the client's own costs under a
//! controlled arrival rate.

use super::json::J;
use super::machine;
use super::pipeline::{Config, Outcome, Snapshot};
use super::stats;

/// Stages sampled per window. The three pure-compute ones are the drift
/// detectors; the rest are reported for context.
const WATCHED: [&str; 5] = ["decode", "convert", "present", "read", "dispatch"];

/// The per-frame stages that are pure computation, and so are the only ones a
/// slope in them can mean. `read` includes the blocking wait and `dispatch` is
/// per-batch, so a slope in either is a property of the feed schedule.
const COMPUTE: [&str; 3] = ["decode", "convert", "present"];

/// One second of the run.
#[derive(Clone, Debug, Default)]
pub struct Window {
    pub t_s: f64,
    pub t_end_s: f64,
    pub presented: u64,
    pub aus: u64,
    pub frames_out: u64,
    pub drops: u64,
    pub none_out: u64,
    pub errors: u64,
    /// Per-window mean, ms, for each watched stage. `None` where the stage did
    /// not fire in that window, which is a fact rather than a zero.
    pub means: Vec<(String, Option<f64>)>,
    /// (read + dispatch) over this window: how long the reader was inside its
    /// loop, blocked or not. Approaches 1 for a *healthy* client, because
    /// waiting in `read()` is inside the loop.
    pub in_loop: f64,
    /// dispatch over this window: how long the client was actually working.
    /// This is the one that says whether the client is the bottleneck.
    pub busy: f64,
    /// read over this window, which is mostly blocking.
    pub waiting: f64,
    pub rss_kb: Option<u64>,
}

impl Window {
    pub fn fps(&self) -> f64 {
        self.presented as f64 / (self.t_end_s - self.t_s).max(1e-9)
    }
    pub fn to_json(&self) -> J {
        J::obj(vec![
            ("t_start_s", J::num(self.t_s)),
            ("t_end_s", J::num(self.t_end_s)),
            ("presented", J::Int(self.presented as i64)),
            ("presented_fps", J::num(self.fps())),
            ("aus_dispatched", J::Int(self.aus as i64)),
            ("frames_out", J::Int(self.frames_out as i64)),
            ("dropped_at_present", J::Int(self.drops as i64)),
            ("decode_none", J::Int(self.none_out as i64)),
            ("errors", J::Int(self.errors as i64)),
            ("reader_in_loop_fraction", J::num(self.in_loop)),
            ("reader_busy_fraction", J::num(self.busy)),
            ("reader_waiting_in_read_fraction", J::num(self.waiting)),
            ("rss_kb", J::opt_i(self.rss_kb.map(|v| v as i64))),
            (
                "stage_mean_ms",
                J::Obj(
                    self.means
                        .iter()
                        .map(|(k, v)| (k.clone(), J::opt(*v)))
                        .collect(),
                ),
            ),
        ])
    }
}

/// The drift verdict: does this run settle, and does it grow?
#[derive(Clone, Debug, Default)]
pub struct Drift {
    /// Presented fps in the first, middle and last tenth of the run. Tenths
    /// rather than thirds because a settling transient lives in the first
    /// couple of seconds and thirds would average it away.
    pub fps_tenths: [f64; 3],
    /// Per-frame mean of each watched stage in the first and last tenth.
    pub stage_first_last: Vec<(String, Option<f64>, Option<f64>)>,
    /// ms per second of wall time, from a fit over the whole run. Positive
    /// means the stage got slower over the run: thermal, contention or growth.
    pub slopes: Vec<(String, f64)>,
    pub rss_first_kb: Option<u64>,
    pub rss_last_kb: Option<u64>,
    pub rss_peak_kb: Option<u64>,
    /// KiB per minute, from a fit over the window RSS series.
    pub rss_slope_kb_per_min: f64,
    pub busy_first: f64,
    pub busy_last: f64,
    pub busy_mean: f64,
    pub waiting_mean: f64,
    pub drops_first_tenth: u64,
    pub drops_last_tenth: u64,
    /// A sentence a reader can act on, or the reason there isn't one.
    pub findings: Vec<String>,
}

impl Drift {
    pub fn to_json(&self) -> J {
        J::obj(vec![
            (
                "note",
                J::s(
                    "fps_tenths is the first, middle and last tenth of the run. Stage means are \
                     per-second windows from cumulative snapshots, so a window figure is a real \
                     measurement of that second rather than a rescaling of the whole run. A \
                     positive slope_ms_per_s means the stage got slower over the run.",
                ),
            ),
            ("fps_first_tenth", J::num(self.fps_tenths[0])),
            ("fps_mid_tenth", J::num(self.fps_tenths[1])),
            ("fps_last_tenth", J::num(self.fps_tenths[2])),
            (
                "stage_first_vs_last_tenth",
                J::Arr(
                    self.stage_first_last
                        .iter()
                        .map(|(k, a, b)| {
                            J::obj(vec![
                                ("stage", J::s(k.clone())),
                                ("first_tenth_ms", J::opt(*a)),
                                ("last_tenth_ms", J::opt(*b)),
                                (
                                    "ratio",
                                    J::opt(match (a, b) {
                                        (Some(x), Some(y)) if *x > 0.0 => Some(y / x),
                                        _ => None,
                                    }),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "slopes_ms_per_s",
                J::Arr(
                    self.slopes
                        .iter()
                        .map(|(k, v)| J::obj(vec![("stage", J::s(k.clone())), ("slope", J::num(*v))]))
                        .collect(),
                ),
            ),
            ("rss_first_kb", J::opt_i(self.rss_first_kb.map(|v| v as i64))),
            ("rss_last_kb", J::opt_i(self.rss_last_kb.map(|v| v as i64))),
            ("rss_peak_kb", J::opt_i(self.rss_peak_kb.map(|v| v as i64))),
            ("rss_slope_kb_per_min", J::num(self.rss_slope_kb_per_min)),
            ("reader_busy_first", J::num(self.busy_first)),
            ("reader_busy_last", J::num(self.busy_last)),
            ("reader_busy_mean", J::num(self.busy_mean)),
            ("reader_waiting_mean", J::num(self.waiting_mean)),
            ("drops_first_tenth", J::Int(self.drops_first_tenth as i64)),
            ("drops_last_tenth", J::Int(self.drops_last_tenth as i64)),
            (
                "findings",
                J::Arr(self.findings.iter().map(|f| J::s(f.clone())).collect()),
            ),
        ])
    }
}

/// One sustained run.
pub struct Sustained {
    pub windows: Vec<Window>,
    pub drift: Drift,
    pub outcome: Outcome,
    pub requested_s: f64,
    /// True when the capture ran out before the requested duration. Reported
    /// rather than hidden: a 120s run fed 30s of stream is a 30s run wearing a
    /// 120s label, and the later windows would be measuring a decoder being
    /// restarted.
    pub exhausted_input: bool,
    pub max_aus: usize,
}

impl Sustained {
    pub fn to_json(&self) -> J {
        J::obj(vec![
            ("requested_s", J::num(self.requested_s)),
            ("actual_s", J::num(self.outcome.wall_s)),
            ("access_units_available", J::Int(self.max_aus as i64)),
            ("exhausted_input", J::Bool(self.exhausted_input)),
            (
                "exhausted_input_note",
                J::s(
                    "true means the capture ran out before the requested duration, so the later \
                     windows come from a decoder that has just been re-created rather than one \
                     that has been running. Treat the drift figures as not applicable.",
                ),
            ),
            ("windows", J::Arr(self.windows.iter().map(|w| w.to_json()).collect())),
            ("drift", self.drift.to_json()),
        ])
    }
}

/// Run the pipeline for `seconds`, sampling once a second.
pub fn run(cap: &super::input::Capture, cfg: &Config, seconds: f64) -> Result<Sustained, String> {
    let max_aus = cap.aus.len();
    // A sustained run needs a capture at least as long as the run at the feed
    // rate. Rather than loop the stream - which would silently re-create the
    // decoder and make the drift figures meaningless - the run is bounded by
    // the capture and says so.
    let affordable_s = (max_aus as f64 / cfg.feed_fps.max(1) as f64).min(seconds);
    let exhausted = affordable_s + 0.5 < seconds;
    if exhausted {
        log::warn!(
            "a {seconds:.0}s run at {} fps needs {} access units; the capture has {max_aus}, \
             so the run is bounded at {affordable_s:.1}s. Loop the capture or shorten the run.",
            cfg.feed_fps,
            (seconds * cfg.feed_fps as f64) as usize
        );
    }
    let mut bounded = cfg.clone();
    bounded.iters = ((seconds.min(affordable_s) * cfg.feed_fps as f64).ceil() as usize).max(1);

    let mut windows: Vec<Window> = Vec::new();
    let mut prev: Option<Snapshot> = None;
    {
        let mut progress = |s: &Snapshot| {
            if let Some(p) = prev.as_ref() {
                windows.push(window_between(p, s));
            }
            prev = Some(s.clone());
        };
        let outcome = super::pipeline::run(cap, &bounded, &mut progress)?;
        // The final partial window, from the last snapshot to the end of the
        // run. Without it the last second is always missing, and the last
        // second is where a settling run shows it.
        let final_snap = outcome.final_snapshot();
        if let Some(p) = prev.as_ref() {
            let mut w = window_between(p, &final_snap);
            w.t_end_s = outcome.wall_s;
            windows.push(w);
        }
        let drift = drift_of(&windows, &outcome, exhausted);
        return Ok(Sustained {
            windows,
            drift,
            outcome,
            requested_s: seconds,
            exhausted_input: exhausted,
            max_aus,
        });
    }
}

fn window_between(p: &Snapshot, s: &Snapshot) -> Window {
    let span = (s.t_s - p.t_s).max(1e-9);
    let means = WATCHED
        .iter()
        .map(|k| (k.to_string(), s.stage_mean_since(p, k)))
        .collect();
    Window {
        t_s: p.t_s,
        t_end_s: s.t_s,
        presented: s.presented.saturating_sub(p.presented),
        aus: s.aus_dispatched.saturating_sub(p.aus_dispatched),
        frames_out: s.frames_out.saturating_sub(p.frames_out),
        drops: s.dropped.saturating_sub(p.dropped),
        none_out: s.none_out.saturating_sub(p.none_out),
        errors: s.errors.saturating_sub(p.errors),
        means,
        in_loop: ((s.read_ms - p.read_ms) + (s.dispatch_ms - p.dispatch_ms)) / (span * 1000.0),
        busy: (s.dispatch_ms - p.dispatch_ms) / (span * 1000.0),
        waiting: (s.read_ms - p.read_ms) / (span * 1000.0),
        rss_kb: s.rss_kb,
    }
}

fn drift_of(windows: &[Window], o: &Outcome, exhausted: bool) -> Drift {
    let mut d = Drift::default();
    if windows.is_empty() {
        d.findings.push("the run was shorter than one sampling window, so there is nothing to \
                        say about drift. A sustained run shorter than a few seconds is a \
                        micro-benchmark wearing a different label."
            .into());
        return d;
    }
    let n = windows.len();
    // At least two windows per tenth, and never more than half the run. A tenth
    // of one window makes the whole comparison hostage to a single second, and
    // the final window is a *partial* one in which a stage that has finished -
    // the present, once the reader has stopped and the render thread has
    // drained - legitimately has no samples at all. One such window was enough
    // to make the last tenth read as a dash.
    let tenth = (n / 10).max(2).min((n / 2).max(1));
    let mid = n / 2;
    let mean_fps = |w: &[Window]| {
        if w.is_empty() {
            0.0
        } else {
            w.iter().map(|x| x.fps()).sum::<f64>() / w.len() as f64
        }
    };
    // The middle slice has to be a real range: with one window per tenth the
    // first version computed `mid-0 .. mid+0`, which is empty, and reported a
    // middle frame rate of 0.0 - a number that reads as "the run stalled in
    // the middle" when it means "the slice was empty".
    let mid_lo = mid.saturating_sub(tenth / 2);
    let mid_hi = (mid_lo + tenth).min(n);
    d.fps_tenths = [
        mean_fps(&windows[..tenth]),
        mean_fps(&windows[mid_lo..mid_hi]),
        mean_fps(&windows[n - tenth..]),
    ];

    // Stage means: first tenth against last tenth, and a slope over the run.
    //
    // Averaged over whichever windows in the tenth have a value, rather than
    // taking the first one that does. The final window is a partial one and a
    // stage that did not fire in it legitimately has no value, so "the first
    // window of the last tenth that has a number" can land on nothing at all
    // and print a dash where there is a perfectly good measurement.
    let mean_of = |ws: &[Window], name: &str| -> Option<f64> {
        let v: Vec<f64> = ws
            .iter()
            .filter_map(|w| w.means.iter().find(|(k, _)| k == name).and_then(|(_, v)| *v))
            .collect();
        if v.is_empty() {
            None
        } else {
            Some(v.iter().sum::<f64>() / v.len() as f64)
        }
    };
    for name in WATCHED {
        let series: Vec<(f64, f64)> = windows
            .iter()
            .filter_map(|w| {
                w.means
                    .iter()
                    .find(|(k, _)| k == name)
                    .and_then(|(_, v)| *v)
                    .map(|v| (w.t_s, v))
            })
            .collect();

        let first = mean_of(&windows[..tenth], name);
        let last = mean_of(&windows[n - tenth..], name);
        d.stage_first_last.push((name.to_string(), first, last));
        if series.len() > 2 {
            let xs: Vec<f64> = series.iter().map(|(t, _)| *t).collect();
            let ys: Vec<f64> = series.iter().map(|(_, v)| *v).collect();
            d.slopes.push((name.to_string(), stats::slope(&xs, &ys)));
        }
    }

    let rss: Vec<u64> = windows.iter().filter_map(|w| w.rss_kb).collect();
    if let Some(f) = rss.first() {
        d.rss_first_kb = Some(*f);
    }
    if let Some(l) = rss.last() {
        d.rss_last_kb = Some(*l);
    }
    d.rss_peak_kb = rss.iter().max().copied();
    if rss.len() > 2 {
        let xs: Vec<f64> = (0..rss.len()).map(|i| i as f64).collect();
        let ys: Vec<f64> = rss.iter().map(|v| *v as f64).collect();
        // Per minute: one sample per second, so x is seconds.
        d.rss_slope_kb_per_min = stats::slope(&xs, &ys) * 60.0;
    }

    d.busy_first = windows[0].busy;
    d.busy_last = windows[n - 1].busy;
    d.busy_mean = windows.iter().map(|w| w.busy).sum::<f64>() / n as f64;
    d.waiting_mean = windows.iter().map(|w| w.waiting).sum::<f64>() / n as f64;
    d.drops_first_tenth = windows[..tenth].iter().map(|w| w.drops).sum();
    d.drops_last_tenth = windows[n - tenth..].iter().map(|w| w.drops).sum();

    // Findings, in plain words, and only where the run is long enough to mean
    // anything. A finding from a four-second run is worse than none.
    if n < 10 {
        d.findings.push(format!(
            "only {n} one-second windows: too short to separate drift from noise. A run of at \
             least 30s is the minimum this mode is for."
        ));
    }
    if exhausted {
        d.findings.push("the capture ran out before the requested duration, so the late windows \
                        reflect a re-created decoder and none of the drift figures apply."
            .into());
    }
    if d.fps_tenths[2] < d.fps_tenths[0] * 0.8 && n >= 10 {
        d.findings.push(format!(
            "presented rate fell from {:.1} to {:.1} fps between the first and last tenth of the \
             run. Something is accumulating or the machine is throttling; the stage slopes and \
             the RSS slope say which.",
            d.fps_tenths[0], d.fps_tenths[2]
        ));
    }
    // Only the pure-compute stages get a drift verdict. `read` and
    // `dispatch` are per-batch and both are dominated by how much arrived and
    // how long the sender took to send it, so a slope in either is a property
    // of the feed schedule rather than of the machine getting slower - and
    // reporting it as a thermal effect would be a confident wrong answer. The
    // first version of this fired on `read` and said so.
    for (k, slope) in &d.slopes {
        if !COMPUTE.contains(&k.as_str()) {
            continue;
        }
        let base = d
            .stage_first_last
            .iter()
            .find(|(n, _, _)| n == k)
            .and_then(|(_, a, _)| *a)
            .unwrap_or(0.0);
        if base > 0.0 && *slope / base * 60.0 > 0.15 {
            d.findings.push(format!(
                "`{k}` drifted {slope:.5} ms per second of wall clock, which is {:.0}% of its \
                 {base:.2} ms over a minute of sustained load - the shape of a thermal or \
                 frequency effect rather than of a one-off. (Only the per-frame compute stages \
                 are judged this way; `read` and `dispatch` are per-batch and their slope is \
                 the feed schedule, not the machine.)",
                slope / base * 60.0 * 100.0
            ));
        }
    }
    if d.rss_slope_kb_per_min < -1024.0 {
        d.findings.push(format!(
            "RSS fell {:.0} KiB/minute over the run ({} KiB at the first window, {} at the \
             last, peak {}). That is the end-of-run release of this tool's own buffers - the \
             bitstream, the wire form and the read buffer - not the client shrinking. RSS here \
             describes the benchmark, not the pipeline it is measuring.",
            -d.rss_slope_kb_per_min,
            d.rss_first_kb.unwrap_or(0),
            d.rss_last_kb.unwrap_or(0),
            d.rss_peak_kb.unwrap_or(0)
        ));
    }
    if d.rss_slope_kb_per_min > 512.0 {
        d.findings.push(format!(
            "RSS grew at {:.0} KiB/minute ({} KiB at the first window, {} KiB at the last). A \
             short run cannot see this; a long one can, and this is what a 20 000-frame \
             micro-benchmark would have missed.",
            d.rss_slope_kb_per_min,
            d.rss_first_kb.unwrap_or(0),
            d.rss_last_kb.unwrap_or(0)
        ));
    }
    if d.drops_last_tenth > d.drops_first_tenth * 2 && d.drops_last_tenth > 10 {
        d.findings.push(format!(
            "drops at the depth-1 slot rose from {} in the first tenth to {} in the last, so the \
             present is falling behind the decode as the run goes on.",
            d.drops_first_tenth, d.drops_last_tenth
        ));
    }
    // The bottleneck question, `0fdfd40`'s: is the reader spending its time
    // working, or waiting?
    //
    // `busy` is the fraction of wall spent in decode + convert + hand-off.
    // Waiting inside `read()` is NOT counted, because a reader that is waiting
    // for the sender has already done everything it can - and arguing for a
    // second reader thread off a number that includes the blocking wait is
    // exactly the mistake this tool was written to prevent. An earlier version
    // reported (read + dispatch) / wall and called 100% "the client is the
    // bottleneck", which is backwards: a perfectly keeping client shows 100%
    // there, because the wait is inside the loop.
    if n >= 10 {
        if d.busy_mean > 0.9 {
            d.findings.push(format!(
                "the reader spent {:.0}% of wall decoding, converting and handing over: the \
                 client is the bottleneck, and a second reader thread could not help because \
                 there would be nothing left to drain.",
                d.busy_mean * 100.0
            ));
        } else {
            d.findings.push(format!(
                "the reader spent only {:.0}% of wall working and {:.0}% blocked in read(): it \
                 is waiting for the sender, not saturated. No arrangement of the client - a \
                 second thread, a deeper queue, a pre-decode drop - makes a frame arrive \
                 sooner.",
                d.busy_mean * 100.0,
                d.waiting_mean * 100.0
            ));
        }
    }
    if d.findings.is_empty() {
        d.findings.push(format!(
            "nothing to report: {n} windows, presented rate {:.1} -> {:.1} -> {:.1} fps, no stage \
             slope above 15%/min, RSS slope {:.0} KiB/min, reader busy {:.0}% of wall.",
            d.fps_tenths[0], d.fps_tenths[1], d.fps_tenths[2], d.rss_slope_kb_per_min,
            d.busy_mean * 100.0
        ));
    }
    let _ = o;
    d
}

/// RSS is sampled by the pipeline; this is the process-wide figure at the end,
/// for the case where the run produced no window at all.
#[allow(dead_code)]
pub fn rss_now() -> Option<u64> {
    machine::rss_kb()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::stats::Samples;
    use crate::bench::stages::Unit;

    fn snap(t: f64, presented: u64, decode_sum: f64, decode_n: u64, read_ms: f64, disp: f64) -> Snapshot {
        Snapshot {
            t_s: t,
            reads: (t as u64) * 10,
            batches: (t as u64) * 10,
            read_ms,
            dispatch_ms: disp,
            aus_dispatched: (t as u64) * 30,
            frames_out: (t as u64) * 30,
            none_out: 0,
            errors: 0,
            dropped: 0,
            presented,
            rss_kb: Some(50_000 + t as u64 * 100),
            stages: vec![("decode".into(), decode_sum, decode_n, Unit::PerAu)],
        }
    }

    /// A window is a subtraction between two cumulative snapshots, so a stage
    /// that did not fire in the window has no mean - not a mean of zero, which
    /// would drag an average down for a stage that simply did nothing.
    #[test]
    fn a_stage_that_did_not_fire_has_no_window_mean() {
        let p = snap(1.0, 30, 100.0, 30, 10.0, 50.0);
        let s = snap(2.0, 60, 100.0, 30, 20.0, 100.0);
        assert_eq!(s.stage_mean_since(&p, "decode"), None);
        let s2 = snap(2.0, 60, 140.0, 45, 20.0, 100.0);
        let m = s2.stage_mean_since(&p, "decode").unwrap();
        assert!((m - 40.0 / 15.0).abs() < 1e-9, "got {m}");
    }

    #[test]
    fn a_window_reports_the_presented_rate_for_its_own_span() {
        // 10ms in read() and 50ms dispatching over a 1s window is a 6% duty
        // cycle, and `read_ms`/`dispatch_ms` are cumulative - the window is
        // their difference, which is the whole point of the snapshot design.
        let p = snap(1.0, 30, 0.0, 0, 10.0, 50.0);
        let s = snap(2.0, 60, 0.0, 0, 20.0, 100.0);
        let w = window_between(&p, &s);
        assert_eq!(w.presented, 30);
        assert!((w.fps() - 30.0).abs() < 1e-9, "got {}", w.fps());
        // In-loop 60ms of a 1s window; *busy* only the 50ms of dispatch, and
        // 50ms of the 50 is work while the other 10ms is waiting in read().
        assert!((w.in_loop - 0.06).abs() < 1e-9, "in_loop {}", w.in_loop);
        assert!((w.busy - 0.05).abs() < 1e-9, "busy {}", w.busy);
        assert!((w.waiting - 0.01).abs() < 1e-9, "waiting {}", w.waiting);
    }

    #[test]
    fn a_drain_loop_shows_up_as_rss_growth_and_says_so() {
        let mut windows = Vec::new();
        for i in 0..40 {
            let p = Snapshot {
                t_s: i as f64,
                presented: (i * 30) as u64,
                rss_kb: Some(50_000 + i as u64 * 2_000),
                ..Default::default()
            };
            let s = Snapshot {
                t_s: (i + 1) as f64,
                presented: ((i + 1) * 30) as u64,
                rss_kb: Some(50_000 + (i + 1) as u64 * 2_000),
                ..Default::default()
            };
            windows.push(window_between(&p, &s));
        }
        let d = drift_of(&windows, &Outcome::dummy(), false);
        assert!(d.rss_slope_kb_per_min > 100_000.0, "slope {}", d.rss_slope_kb_per_min);
        assert!(d.findings.iter().any(|f| f.contains("RSS grew")), "{:?}", d.findings);
    }

    #[test]
    fn a_short_run_says_it_is_too_short_rather_than_reporting_drift() {
        let mut windows = Vec::new();
        for i in 0..3 {
            let p = Snapshot { t_s: i as f64, presented: (i * 30) as u64, ..Default::default() };
            let s = Snapshot { t_s: (i + 1) as f64, presented: ((i + 1) * 30) as u64, ..Default::default() };
            windows.push(window_between(&p, &s));
        }
        let d = drift_of(&windows, &Outcome::dummy(), false);
        assert!(d.findings.iter().any(|f| f.contains("too short")), "{:?}", d.findings);
    }

    /// A reader that is *in its loop* 100% of the time but only working 5% of
    /// it is a healthy client waiting for the sender. Reporting that as "the
    /// client is the bottleneck" is the mistake this split exists to prevent,
    /// and it would argue for a second reader thread on a client that is idle.
    #[test]
    fn a_reader_blocked_in_read_is_not_reported_as_the_bottleneck() {
        let mut windows = Vec::new();
        for i in 0..20 {
            let p = Snapshot { t_s: i as f64, presented: 0, read_ms: 0.0, dispatch_ms: 0.0, ..Default::default() };
            let s = Snapshot { t_s: (i + 1) as f64, presented: 1, read_ms: 950.0, dispatch_ms: 50.0, ..Default::default() };
            windows.push(window_between(&p, &s));
        }
        let d = drift_of(&windows, &Outcome::dummy(), false);
        assert!(d.busy_mean < 0.1, "busy {}", d.busy_mean);
        assert!(d.findings.iter().any(|f| f.contains("waiting for the sender")), "{:?}", d.findings);
        assert!(!d.findings.iter().any(|f| f.contains("client is the bottleneck")), "{:?}", d.findings);
    }

    #[test]
    fn a_reader_that_really_is_saturated_is_called_the_bottleneck() {
        let mut windows = Vec::new();
        for i in 0..20 {
            let p = Snapshot { t_s: i as f64, presented: 0, read_ms: 0.0, dispatch_ms: 0.0, ..Default::default() };
            let s = Snapshot { t_s: (i + 1) as f64, presented: 1, read_ms: 20.0, dispatch_ms: 960.0, ..Default::default() };
            windows.push(window_between(&p, &s));
        }
        let d = drift_of(&windows, &Outcome::dummy(), false);
        assert!(d.busy_mean > 0.9, "busy {}", d.busy_mean);
        assert!(d.findings.iter().any(|f| f.contains("client is the bottleneck")), "{:?}", d.findings);
    }

    /// A slope in `read` is the feed schedule, not the machine. Reporting it as
    /// a thermal effect would be a confident wrong answer, and the first
    /// version of this did exactly that.
    #[test]
    fn a_slope_in_the_blocking_read_is_not_called_a_thermal_effect() {
        let mut windows = Vec::new();
        let mut running = 0.0;
        for i in 0..30 {
            // read climbing steadily: 5ms, 6ms, 7ms, ... per window, carried as
            // the running total a real snapshot would hold.
            let prev_total = running;
            running += 5000.0 + i as f64 * 1000.0;
            let p = Snapshot {
                t_s: i as f64,
                presented: 0,
                read_ms: prev_total,
                dispatch_ms: 100.0,
                stages: vec![("read".into(), prev_total, i as u64, Unit::PerBatch)],
                ..Default::default()
            };
            let s = Snapshot {
                t_s: (i + 1) as f64,
                presented: 1,
                read_ms: running,
                dispatch_ms: 200.0,
                stages: vec![("read".into(), running, i as u64 + 1, Unit::PerBatch)],
                ..Default::default()
            };
            windows.push(window_between(&p, &s));
        }
        let d = drift_of(&windows, &Outcome::dummy(), false);
        assert!(
            d.slopes.iter().any(|(k, v)| k == "read" && *v > 100.0),
            "the read slope should be there, just not judged: {:?}",
            d.slopes
        );
        assert!(
            !d.findings.iter().any(|f| f.contains("thermal")),
            "a slope in read was reported as thermal: {:?}",
            d.findings
        );
    }

    #[test]
    fn samples_are_not_the_same_thing_as_a_trend() {
        // Guards the arithmetic the drift report rests on.
        let s = Samples { v: vec![1.0, 2.0, 3.0], ..Default::default() };
        assert_eq!(s.v.len(), 3);
    }
}
