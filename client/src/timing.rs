//! Where the frame time actually goes, and whether decoding is happening at all.
//!
//! Added because of a measurement that made no sense, and then a worse one: the
//! live path reported ~110ms per frame for "decode", while a diagnostic run of
//! the same binary on the same stream decoded nothing at all - every call
//! returning Ok(None), meaning the packet was accepted but no picture came out.
//!
//! That makes a single blended "decode ms/frame" figure meaningless. A call that
//! returns a decoded picture and a call that returns nothing are different work,
//! and averaging them hides which one is happening. So the three outcomes are
//! counted and timed separately, and the counts are printed next to the presented
//! frame count - because if `Some` is zero while frames are being presented,
//! "presented" does not mean what it appears to mean and every other number
//! derived from it is suspect.
//!
//! Accumulates into atomics rather than logging per frame: at 30fps a log line
//! per frame would cost more than the thing being measured.

use crate::atomic64::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

const SAMPLES: usize = 1024; // 10 s at 60 fps, with room

static DECODE_NS: AtomicU64 = AtomicU64::new(0);
static DECODE_FRAMES: AtomicU64 = AtomicU64::new(0);
static DECODE_BYTES: AtomicU64 = AtomicU64::new(0);
static PRESENT_NS: AtomicU64 = AtomicU64::new(0);
static PRESENT_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Time the reader thread spent blocked in `read()`, and how many times it went
/// there.
///
/// The counterpart to the decode timings, and the one that settles a question
/// the frame path keeps being re-argued: is the reader busy or waiting? A read
/// that takes most of its time blocked is the pipeline idle on the network,
/// and no rearrangement of the client - a second thread, a deeper queue, a
/// pre-decode drop - makes a frame arrive sooner.
static SOCKET_READ_NS: AtomicU64 = AtomicU64::new(0);
static SOCKET_READS: AtomicU64 = AtomicU64::new(0);

/// Time the reader thread spent turning a parsed batch into frames: the decode
/// calls, and the hand-off to the display.
///
/// Together with SOCKET_READ_NS this is the whole reader thread. Divide the sum
/// by the length of the reporting window and the result is its duty cycle; at
/// 100% the thread is saturated and the client is the bottleneck, well below
/// it the Mac is.
static DISPATCH_NS: AtomicU64 = AtomicU64::new(0);

/// One `read()` from the socket, however long it took. Includes the blocking
/// wait, which is the point: the blocking wait is the interesting part.
#[inline]
pub fn record_socket_read(nanos: u64) {
    SOCKET_READ_NS.fetch_add(nanos, Ordering::Relaxed);
    SOCKET_READS.fetch_add(1, Ordering::Relaxed);
}

/// Turning one parsed batch into frames: every decode in it, and the hand-off
/// to the display.
#[inline]
pub fn record_dispatch(nanos: u64) {
    DISPATCH_NS.fetch_add(nanos, Ordering::Relaxed);
}

// Outcome counters. `some` is the only one that means a picture was produced.
static N_SOME: AtomicU64 = AtomicU64::new(0);
static N_NONE: AtomicU64 = AtomicU64::new(0);
static N_ERR: AtomicU64 = AtomicU64::new(0);
static NS_SOME: AtomicU64 = AtomicU64::new(0);
static NS_NONE: AtomicU64 = AtomicU64::new(0);
static NS_ERR: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Recent durations per outcome, so median and p95 mean something. A ring rather
/// than a growing Vec: this is a diagnostic, not a log.
static S_SOME: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static S_NONE: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn push_sample(slot: &Mutex<Vec<u64>>, ns: u64) {
    if let Ok(mut v) = slot.lock() {
        if v.len() == SAMPLES {
            v.remove(0);
        }
        v.push(ns);
    }
}

static CONVERT_NS: AtomicU64 = AtomicU64::new(0);

/// The colour conversion's part of a decode, compare included.
#[inline]
pub fn record_convert(nanos: u64) {
    CONVERT_NS.fetch_add(nanos, Ordering::Relaxed);
}

/// Total since start, ns.
pub fn convert_ns() -> u64 {
    CONVERT_NS.load(Ordering::Relaxed)
}

static COST_N: AtomicU64 = AtomicU64::new(0);
static COST_NS: AtomicU64 = AtomicU64::new(0);

/// (frames, ns) decoded since the last call, for the clock governor.
#[allow(dead_code)] // only NetBSD has the governor
pub fn take_frame_cost() -> (u64, u64) {
    (COST_N.swap(0, Ordering::Relaxed), COST_NS.swap(0, Ordering::Relaxed))
}

#[inline]
pub fn record_decode_some(nanos: u64, bytes: usize) {
    COST_N.fetch_add(1, Ordering::Relaxed);
    COST_NS.fetch_add(nanos, Ordering::Relaxed);
    STARVED.store(0, Ordering::Relaxed);
    DECODE_NS.fetch_add(nanos, Ordering::Relaxed);
    DECODE_FRAMES.fetch_add(1, Ordering::Relaxed);
    DECODE_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    N_SOME.fetch_add(1, Ordering::Relaxed);
    NS_SOME.fetch_add(nanos, Ordering::Relaxed);
    push_sample(&S_SOME, nanos);
}

/// Warns when a long run of calls has produced no picture at all.
///
/// The report in main.rs only prints on presented frames, so a decoder that
/// yields nothing - and therefore presents nothing - would never get to report
/// that fact. This is the only place that can still notice.
static STARVED: AtomicU64 = AtomicU64::new(0);

fn check_starved() {
    let n = STARVED.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 200 {
        log::warn!(
            "200 consecutive decode calls produced no picture (Some=0); \
             the display is not showing newly decoded frames"
        );
    }
}

#[inline]
pub fn record_decode_none(nanos: u64) {
    check_starved();
    DECODE_NS.fetch_add(nanos, Ordering::Relaxed);
    DECODE_FRAMES.fetch_add(1, Ordering::Relaxed);
    N_NONE.fetch_add(1, Ordering::Relaxed);
    NS_NONE.fetch_add(nanos, Ordering::Relaxed);
    push_sample(&S_NONE, nanos);
}

#[inline]
pub fn record_decode_err(nanos: u64) {
    check_starved();
    DECODE_NS.fetch_add(nanos, Ordering::Relaxed);
    DECODE_FRAMES.fetch_add(1, Ordering::Relaxed);
    N_ERR.fetch_add(1, Ordering::Relaxed);
    NS_ERR.fetch_add(nanos, Ordering::Relaxed);
}

/// Frames that were older than the latency threshold when they arrived,
/// since the last call, then reset.
///
/// The counter lives here rather than in the socket reader. It was in
/// `source::remote`, and `timing::take_report` reached back into `source` to
/// read it - so the timing module could not be built without the whole async
/// runtime and the wsdisplay bindings, which is what stopped a decoder being
/// benchmarked on a workstation instead of on the appliance.
static LATE: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

/// Frames discarded because they were late, since the last call, then reset.
pub fn take_late() -> u64 {
    LATE.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Note a frame that arrived already stale. It is counted but not skipped -
/// see the note at the call site in `source::remote`.
pub fn record_late() {
    LATE.fetch_add(1, Ordering::Relaxed);
}

/// Frames that came in three refreshes behind the quickest ones: too few to matter to the picture's
/// age, enough to see. The HUD's verdict on the network.
static LAGGED: AtomicU64 = AtomicU64::new(0);
pub const LAGGED_MS: u64 = 50;

pub fn record_lagged() {
    LAGGED.fetch_add(1, Ordering::Relaxed);
}

pub fn take_lagged() -> u64 {
    LAGGED.swap(0, Ordering::Relaxed)
}

/// Frames openh264 consumed but did not turn into a picture: it returned a
/// buffer reporting a zero-sized image. Counted separately because it looks
/// exactly like success from the outside - the call completed, it took real
/// time, and no error was reported.
static ZERO_SIZED: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

pub fn record_decode_zero_sized() {
    ZERO_SIZED.fetch_add(1, Ordering::Relaxed);
}

/// Frames discarded because the display could not keep up. Without the number
/// there is no way to know the client is asking for a slower frame rate.
#[inline]

pub fn record_drop() {
    DROPPED.fetch_add(1, Ordering::Relaxed);
}

/// Time between two frames reaching the panel: what "smooth" means, and what a mean fps hides.
/// Only gaps up to MOVING_GAP count; a longer one is a still picture, not a stutter.
static S_GAP: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static LAST_SHOWN: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const MOVING_GAP: std::time::Duration = std::time::Duration::from_millis(250);

/// The gaps of the last minute in which the picture was moving, for the HUD.
struct Minute {
    gaps: std::collections::VecDeque<(std::time::Instant, f32)>,
    /// The two latest gaps, ms: a long one counts once the next is known.
    prev: f32,
    last: f32,
}
static MINUTE: Mutex<Minute> =
    Mutex::new(Minute { gaps: std::collections::VecDeque::new(), prev: f32::MAX, last: f32::MAX });
/// Up to here a gap is motion by itself (20 fps); a longer one is a hitch only between two of those.
/// Without that every blink of a cursor would read as 4 fps.
const MOTION_MS: f32 = 50.0;

impl Minute {
    fn note(&mut self, now: std::time::Instant, gap: f32) {
        if self.last > MOTION_MS && self.prev <= MOTION_MS && gap <= MOTION_MS {
            self.gaps.push_back((now, self.last));
        }
        if gap <= MOTION_MS {
            self.gaps.push_back((now, gap));
        }
        (self.prev, self.last) = (self.last, gap);
        self.expire(now);
    }

    fn expire(&mut self, now: std::time::Instant) {
        while self.gaps.front().is_some_and(|(t, _)| now - *t > std::time::Duration::from_secs(60)) {
            self.gaps.pop_front();
        }
    }

    fn lows(&self) -> Option<(f64, f64, f64)> {
        let mut v: Vec<f32> = self.gaps.iter().map(|g| g.1).collect();
        v.sort_unstable_by(f32::total_cmp);
        let at = |q: f64| v.get(((v.len() as f64 * q) as usize).min(v.len().saturating_sub(1))).map(|g| *g as f64);
        let fps = |q| at(q).map(|g| 1000.0 / g.max(0.001));
        Some((fps(0.99)?, fps(0.999)?, at(1.0)?))
    }
}

/// Of the last minute: the fps of the slowest 1% and 0.1% of frames, and the longest gap in ms.
pub fn minute_lows() -> Option<(f64, f64, f64)> {
    let mut m = MINUTE.lock().ok()?;
    m.expire(std::time::Instant::now());
    m.lows()
}

#[cfg(test)]
mod minute_tests {
    use super::*;

    #[test]
    fn a_hitch_in_motion_counts_and_a_blinking_cursor_does_not() {
        let mut m = Minute { gaps: Default::default(), prev: f32::MAX, last: f32::MAX };
        let mut t = std::time::Instant::now();
        let mut run = |m: &mut Minute, gaps: &[f32]| {
            for &g in gaps {
                t += std::time::Duration::from_millis(g as u64);
                m.note(t, g);
            }
        };
        run(&mut m, &[200.0; 20]);
        assert_eq!(m.lows(), None, "slow, separate changes are no motion");
        run(&mut m, &[16.0; 200]);
        run(&mut m, &[90.0, 16.0, 16.0]);
        let (one, tenth, longest) = m.lows().unwrap();
        assert_eq!((one.round(), tenth.round(), longest), (63.0, 11.0, 90.0));
        run(&mut m, &[200.0; 20]);
        assert_eq!(m.lows().unwrap().2, 90.0);
        run(&mut m, &[200.0; 300]);
        assert_eq!(m.lows(), None, "a minute later it is forgotten");
    }
}

fn record_gap() {
    let now = std::time::Instant::now();
    let last = LAST_SHOWN.lock().ok().and_then(|mut l| l.replace(now));
    if let Some(gap) = last.map(|l| now - l).filter(|g| *g <= MOVING_GAP) {
        push_sample(&S_GAP, gap.as_nanos() as u64);
        if let Ok(mut m) = MINUTE.lock() {
            m.note(now, gap.as_secs_f32() * 1000.0);
        }
    }
}

/// (median, p95, worst) gap between shown frames in ms since the last call. The heartbeat's.
pub fn take_gaps() -> (f64, f64, f64) {
    let mut v = S_GAP.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    v.sort_unstable();
    let at = |q: f64| v.get(((v.len() as f64 * q) as usize).min(v.len().saturating_sub(1))).map_or(0.0, |n| *n as f64 / 1e6);
    (at(0.5), at(0.95), at(1.0))
}

#[inline]
pub fn record_present(nanos: u64) {
    PRESENT_NS.fetch_add(nanos, Ordering::Relaxed);
    PRESENT_FRAMES.fetch_add(1, Ordering::Relaxed);
}

fn stats(count: u64, total_ns: u64, samples: &[u64]) -> (u64, f64, f64, f64) {
    let mean = if count == 0 { 0.0 } else { total_ns as f64 / count as f64 / 1e6 };
    if samples.is_empty() {
        return (count, mean, 0.0, 0.0);
    }
    let mut v = samples.to_vec();
    v.sort_unstable();
    let median = v[v.len() / 2] as f64 / 1e6;
    let p95 = v[(v.len() as f64 * 0.95) as usize % v.len()] as f64 / 1e6;
    (count, mean, median, p95)
}

/// Everything since the last call, then reset.
pub struct Report {
    pub calls: u64,
    pub some: (u64, f64, f64, f64),
    pub none: (u64, f64, f64, f64),
    pub err: u64,
    pub present_ms: f64,
    pub dropped: u64,
    /// Frames discarded before decoding because they were already stale.
    pub late: u64,
    /// Frames the decoder consumed without producing a picture.
    pub zero_sized: u64,
    pub kbytes_per_frame: f64,
    /// True when pictures are being produced. If this is false while frames are
    /// being presented, "presented" is not measuring what it looks like.
    pub decoding: bool,
    /// Reads issued on the socket since the last call, and the total time they
    /// took - blocking included. The mean is the time between two reads, which
    /// at a steady frame rate is the frame interval plus whatever the client
    /// added to it.
    pub socket_reads: u64,
    pub socket_read_ms: f64,
    /// Time the reader thread spent decoding and handing over, since the last
    /// call. Add it to `socket_read_ms` and divide by the window for the
    /// reader's duty cycle: 100% means the client is the bottleneck, and that
    /// is the only condition under which a second thread could help.
    pub dispatch_ms: f64,
}

/// Total frames presented, for the heartbeat to compare against. Never reset:
/// the heartbeat diffs it to tell a stalled client from an idle one.
static RENDERED: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

/// Presented-frame count resettable by the once-a-second server report, kept
/// separate from RENDERED so draining one does not rewind the other.
static FPS_WINDOW: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

pub fn record_rendered() {
    RENDERED.fetch_add(1, Ordering::Relaxed);
    FPS_WINDOW.fetch_add(1, Ordering::Relaxed);
    record_gap();
}

pub fn rendered_fps() -> u64 {
    RENDERED.load(Ordering::Relaxed)
}

/// Frames presented since the last call, and resets the count.
///
/// Separate from `take_report` on purpose. Reporting client FPS to the server
/// used to call `take_report` once a second, which drained every decode
/// counter each time - so the 10s heartbeat was reading the leftovers of the
/// final second, not the window. That is how "140 frames into the decoder, 16
/// completed on one thread" got to look possible. The FPS report is a
/// cumulative rate, not a per-window delta, so it gets its own counter and
/// leaves the decode statistics alone.
pub fn take_rendered() -> u64 {
    FPS_WINDOW.swap(0, Ordering::Relaxed)
}

pub fn take_report() -> Report {
    // Taken, not copied: samples of an earlier window made every p95 the past's.
    let some_samples = S_SOME.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    let none_samples = S_NONE.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    let calls = DECODE_FRAMES.swap(0, Ordering::Relaxed);
    let bytes = DECODE_BYTES.swap(0, Ordering::Relaxed);
    let p_frames = PRESENT_FRAMES.swap(0, Ordering::Relaxed);
    let present_ns = PRESENT_NS.swap(0, Ordering::Relaxed);
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    let late = take_late();
    let zero_sized = ZERO_SIZED.swap(0, Ordering::Relaxed);

    let n_some = N_SOME.swap(0, Ordering::Relaxed);
    let n_none = N_NONE.swap(0, Ordering::Relaxed);
    let n_err = N_ERR.swap(0, Ordering::Relaxed);
    let ns_some = NS_SOME.swap(0, Ordering::Relaxed);
    let ns_none = NS_NONE.swap(0, Ordering::Relaxed);
    let _ = NS_ERR.swap(0, Ordering::Relaxed);
    let read_ns = SOCKET_READ_NS.swap(0, Ordering::Relaxed);
    let reads = SOCKET_READS.swap(0, Ordering::Relaxed);
    let dispatch_ns = DISPATCH_NS.swap(0, Ordering::Relaxed);

    Report {
        calls,
        some: stats(n_some, ns_some, &some_samples),
        none: stats(n_none, ns_none, &none_samples),
        err: n_err,
        present_ms: if p_frames == 0 { 0.0 } else { present_ns as f64 / p_frames as f64 / 1e6 },
        dropped,
        late,
        zero_sized,
        kbytes_per_frame: if n_some == 0 { 0.0 } else { bytes as f64 / n_some as f64 / 1024.0 },
        decoding: n_some > 0,
        socket_reads: reads,
        socket_read_ms: read_ns as f64 / 1e6,
        dispatch_ms: dispatch_ns as f64 / 1e6,
    }
}
