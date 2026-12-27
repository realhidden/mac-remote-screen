//! CPU frequency by load, so an idle appliance does not run at full clock.
//!
//! NetBSD exposes the P-states (`est(4)`: `machdep.cpu.frequency.available`, `.target`) but has
//! no governor in the kernel; the clock stays wherever it was set, which on the Air is 1701 (the
//! turbo step). This is a small "ondemand": sample `kern.cp_time` every 500 ms, jump to the top
//! step when the CPU is busy, otherwise pick the slowest step that keeps load near TARGET_LOAD, and
//! only step down after two samples agree. `MRS_CPUFREQ=0` turns it off.
//!
//! Load is not enough while a picture moves: decoding is one thread, in bursts, and what counts is
//! how soon each frame is done. On the Air (4 logical CPUs) a film read as 25% busy and got the
//! 800 MHz step: 31 ms a frame instead of 11 (2026-12-22). So a picture that starts to move gets
//! the top step at once, and then the slowest one that still decodes a frame in FRAME_MS.

use std::time::Duration;

const SAMPLE: Duration = Duration::from_millis(500);
/// How often the frame counter is looked at; the clock must be up before a scroll is over.
const TICK: Duration = Duration::from_millis(100);
/// This many frames within a tick is a moving picture (a blinking cursor or a settling one is not).
const MOVING: u64 = 2;
/// The top step stays this long after the picture last moved.
const HOLD_TICKS: u32 = 20;
/// Above this the clock goes straight to the top step.
const BUSY: f64 = 0.80;
/// The load the chosen step should run at.
const TARGET_LOAD: f64 = 0.60;

/// How long decoding a frame may take, on average, of a 60 fps frame's 16.7 ms: the rest is for
/// the slow ones (p95 is about 1.4 times the mean) and for putting it on the screen.
const FRAME_MS: f64 = 10.0;
/// What the turbo step really runs at, against its nominal clock (2.4 GHz for "1701" and "1601").
const TURBO: f64 = 1.45;

/// Is the picture moving, or was it just now? Fed the frame count of each tick.
#[derive(Default)]
pub struct Motion {
    hold: u32,
}

impl Motion {
    pub fn tick(&mut self, frames: u64) -> bool {
        self.hold = if frames >= MOVING { HOLD_TICKS } else { self.hold.saturating_sub(1) };
        self.hold > 0
    }
}

/// The policy, separate from the sysctls so it can be tested.
pub struct Governor {
    steps: Vec<u32>, // ascending MHz
    lower_votes: u32,
}

impl Governor {
    pub fn new(mut steps: Vec<u32>) -> Option<Self> {
        steps.sort_unstable();
        steps.dedup();
        (steps.len() >= 2).then_some(Governor { steps, lower_votes: 0 })
    }

    pub fn max(&self) -> u32 {
        *self.steps.last().unwrap()
    }

    /// The clock a step really gives, in nominal MHz. The turbo step is listed as the next one + 1.
    fn real(&self, step: u32) -> f64 {
        let turbo = step == self.max() && self.steps.contains(&(step - 1));
        step as f64 * if turbo { TURBO } else { 1.0 }
    }

    /// The step for a moving picture whose frames took `ms` each to decode at `current`.
    pub fn pace(&mut self, ms: f64, current: u32) -> u32 {
        let need = ms * self.real(current) / FRAME_MS;
        let want = self.steps.iter().copied().find(|&s| self.real(s) >= need).unwrap_or(self.max());
        self.settle(want, current)
    }

    /// Up at once, down only when two samples in a row agree.
    fn settle(&mut self, want: u32, current: u32) -> u32 {
        if want < current && self.lower_votes == 0 {
            self.lower_votes = 1;
            return current;
        }
        self.lower_votes = 0;
        want
    }

    /// The firmware changes what it offers, e.g. with the charger.
    pub fn offer(&mut self, mut steps: Vec<u32>) {
        steps.sort_unstable();
        steps.dedup();
        if steps.len() >= 2 && steps != self.steps {
            log::info!("[MRS 33] cpu frequency: now {} - {} MHz", steps[0], steps[steps.len() - 1]);
            self.steps = steps;
        }
    }

    /// The step to run at next, given the busy fraction measured at `current` MHz.
    pub fn next(&mut self, busy: f64, current: u32) -> u32 {
        if busy >= BUSY {
            self.lower_votes = 0;
            return self.max();
        }
        // The work done at `current` needs this many MHz to land at TARGET_LOAD.
        let need = current as f64 * busy / TARGET_LOAD;
        let want = self.steps.iter().copied().find(|&s| s as f64 >= need).unwrap_or(self.max());
        self.settle(want, current)
    }
}

/// The busy fraction of all CPUs as the load of one: a single thread running flat out on a
/// 4-CPU machine is 0.25 of the machine and needs the top step.
pub fn of_one_cpu(busy: f64, cpus: usize) -> f64 {
    (busy * cpus as f64).min(1.0)
}

/// Busy fraction between two `kern.cp_time` samples (user, nice, sys, intr, idle).
pub fn busy(prev: &[u64; 5], now: &[u64; 5]) -> f64 {
    let d: Vec<u64> = (0..5).map(|i| now[i].saturating_sub(prev[i])).collect();
    let total: u64 = d.iter().sum();
    if total == 0 {
        return 0.0;
    }
    1.0 - d[4] as f64 / total as f64
}

pub fn parse_steps(s: &str) -> Vec<u32> {
    s.split_whitespace().filter_map(|w| w.parse().ok()).collect()
}

#[cfg(target_os = "netbsd")]
mod sys {
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_void};

    extern "C" {
        fn sysctlbyname(name: *const c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *const c_void, newlen: usize) -> i32;
    }

    pub fn cp_time() -> Option<[u64; 5]> {
        let mut v = [0u64; 5];
        let mut len = std::mem::size_of_val(&v);
        // SAFETY: `v` is a live [u64; 5], the shape kern.cp_time has; `len` is its size.
        let rc = unsafe { sysctlbyname(c"kern.cp_time".as_ptr(), v.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null(), 0) };
        (rc == 0 && len == std::mem::size_of_val(&v)).then_some(v)
    }

    pub fn int(name: &CStr) -> Option<u32> {
        let mut v: i32 = 0;
        let mut len = std::mem::size_of::<i32>();
        // SAFETY: an integer sysctl into a live i32.
        let rc = unsafe { sysctlbyname(name.as_ptr(), &mut v as *mut i32 as *mut c_void, &mut len, std::ptr::null(), 0) };
        (rc == 0).then_some(v as u32)
    }

    pub fn set_int(name: &CStr, value: u32) -> bool {
        let v = value as i32;
        // SAFETY: writing a live i32 of its own size.
        unsafe { sysctlbyname(name.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), &v as *const i32 as *const c_void, std::mem::size_of::<i32>()) == 0 }
    }

    pub fn string(name: &CStr) -> Option<String> {
        let mut buf = vec![0u8; 512];
        let mut len = buf.len();
        // SAFETY: a string sysctl into a 512-byte buffer; `len` is its size.
        let rc = unsafe { sysctlbyname(name.as_ptr(), buf.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null(), 0) };
        if rc != 0 {
            return None;
        }
        buf.truncate(len);
        Some(String::from_utf8_lossy(&buf).trim_end_matches('\0').to_string())
    }
}

static GOVERNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// (current MHz, top step MHz, whether the governor is running), for the HUD.
#[cfg(target_os = "netbsd")]
pub fn status() -> Option<(u32, u32, bool)> {
    let steps = parse_steps(&sys::string(c"machdep.cpu.frequency.available")?);
    let cur = sys::int(c"machdep.cpu.frequency.current")?;
    Some((cur, steps.into_iter().max()?, GOVERNED.load(std::sync::atomic::Ordering::Relaxed)))
}

#[cfg(not(target_os = "netbsd"))]
pub fn status() -> Option<(u32, u32, bool)> {
    None
}

/// Start the governor thread, if this machine has P-states and it is not turned off.
#[cfg(target_os = "netbsd")]
pub fn start() {
    if std::env::var("MRS_CPUFREQ").as_deref() == Ok("0") {
        log::info!("[MRS 33] cpu frequency: left alone (MRS_CPUFREQ=0)");
        return;
    }
    use std::ffi::CStr;
    const AVAIL: &CStr = c"machdep.cpu.frequency.available";
    const TARGET: &CStr = c"machdep.cpu.frequency.target";
    let Some(mut gov) = sys::string(AVAIL).map(|s| parse_steps(&s)).and_then(Governor::new) else {
        log::info!("[MRS 33] cpu frequency: no P-states (machdep.cpu.frequency.available)");
        return;
    };
    log::info!("[MRS 33] cpu frequency by load: {} - {} MHz", gov.steps[0], gov.max());
    GOVERNED.store(true, std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut prev = sys::cp_time();
        let mut motion = Motion::default();
        let mut was_moving = false;
        let mut shown = crate::timing::rendered_fps();
        let mut sampled = std::time::Instant::now();
        let mut refused = 0;
        loop {
            std::thread::sleep(TICK);
            let n = crate::timing::rendered_fps();
            let moving = motion.tick(n.saturating_sub(shown));
            shown = n;
            let started = moving && !was_moving;
            was_moving = moving;
            if !started && sampled.elapsed() < SAMPLE {
                continue;
            }
            sampled = std::time::Instant::now();
            if let Some(s) = sys::string(AVAIL) {
                gov.offer(parse_steps(&s));
            }
            // Asked each time: the firmware changes it as well.
            let cur = sys::int(TARGET).unwrap_or(gov.max());
            let (frames, ns) = crate::timing::take_frame_cost();
            let Some(now) = sys::cp_time() else { return };
            let Some(p) = prev.replace(now) else { continue };
            let want = if started {
                gov.max()
            } else if moving {
                if frames == 0 {
                    continue;
                }
                gov.pace(ns as f64 / frames as f64 / 1e6, cur)
            } else {
                gov.next(of_one_cpu(busy(&p, &now), cpus), cur)
            };
            if want == cur {
                continue;
            }
            if sys::set_int(TARGET, want) {
                refused = 0;
                log::debug!("[MRS 33] cpu {cur} -> {want} MHz");
            } else {
                refused += 1;
                if refused == 5 {
                    GOVERNED.store(false, std::sync::atomic::Ordering::Relaxed);
                    log::warn!("[MRS 33] cpu frequency: cannot set {want} MHz; governor stopped");
                    return;
                }
            }
        }
    });
}

#[cfg(not(target_os = "netbsd"))]
pub fn start() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn air() -> Governor {
        Governor::new(parse_steps("1701 1700 1600 1500 1400 1300 1200 1100 1000 900 800")).unwrap()
    }

    #[test]
    fn busy_goes_straight_to_the_top_step() {
        let mut g = air();
        assert_eq!(g.next(0.95, 800), 1701);
    }

    #[test]
    fn idle_steps_down_only_when_two_samples_agree() {
        let mut g = air();
        assert_eq!(g.next(0.05, 1701), 1701, "one quiet sample is not enough");
        assert_eq!(g.next(0.05, 1701), 800);
    }

    #[test]
    fn moderate_load_picks_the_slowest_step_that_keeps_it_near_target() {
        let mut g = air();
        // 30% busy at 1700 MHz is 510 MHz of work: 850 at 60% load -> the 900 step.
        g.next(0.30, 1700);
        assert_eq!(g.next(0.30, 1700), 900);
        // 50% busy at 900 is 750 MHz of work at target: one vote for 800 is not a move.
        assert_eq!(g.next(0.50, 900), 900);
    }

    #[test]
    fn rising_load_raises_at_once() {
        let mut g = air();
        assert_eq!(g.next(0.70, 800), 1000); // 560 MHz of work / 0.6 = 933 -> 1000
    }

    #[test]
    fn a_film_settles_on_the_slowest_step_that_keeps_up() {
        let mut g = air();
        assert_eq!(g.pace(5.4, 1701), 1701, "one sample is not enough");
        assert_eq!(g.pace(5.4, 1701), 1400); // 5.4 ms at 2.47 GHz needs 1.33 for 10
        assert_eq!(g.pace(9.5, 1400), 1400, "and stays there");
        assert_eq!(g.pace(14.0, 1400), 1701, "a heavier scene raises at once");
        assert_eq!((g.pace(2.0, 1701), g.pace(2.0, 1701)), (1701, 800));
        assert_eq!(g.pace(40.0, 800), 1701, "never beyond the top");
    }

    #[test]
    fn another_charger_changes_the_steps() {
        let mut g = Governor::new(parse_steps("1000 900 800 700 600 500")).unwrap();
        assert_eq!(g.next(0.95, 500), 1000);
        g.offer(parse_steps("1601 1600 1500 1000 500"));
        assert_eq!(g.next(0.95, 500), 1601);
        g.offer(vec![]); // nothing usable: keep what we have
        assert_eq!(g.max(), 1601);
    }

    #[test]
    fn a_moving_picture_is_told_from_a_blinking_cursor() {
        let mut m = Motion::default();
        assert!(!m.tick(1), "a blinking cursor");
        assert!(m.tick(2), "a 24 fps film has two frames in most ticks");
        assert!((0..HOLD_TICKS - 1).all(|_| m.tick(0)));
        assert!(!m.tick(0));
    }

    #[test]
    fn one_busy_thread_is_a_full_load() {
        assert_eq!(air().next(of_one_cpu(0.25, 4), 800), 1701);
        assert_eq!(of_one_cpu(0.9, 4), 1.0);
    }

    #[test]
    fn busy_fraction_from_cp_time() {
        assert!((busy(&[0, 0, 0, 0, 0], &[30, 0, 10, 0, 60]) - 0.40).abs() < 1e-9);
        assert_eq!(busy(&[5; 5], &[5; 5]), 0.0);
    }
}
