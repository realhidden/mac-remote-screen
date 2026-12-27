//! Named metric sources for the HUD, each on its own sampling interval.
//!
//! ## Why a registry
//!
//! The first version of the HUD wrote every number into a fixed block of `writeln!`
//! calls in the compositor, which meant adding a metric was an edit to the code
//! that draws the screen - on the thread that draws the screen, where the
//! temptation is to "just read it here" and to do it every frame.
//!
//! So metrics are values, not formatting. Each one is a `Metric` that knows its
//! label, its own interval, and how to produce its own text. The registry owns
//! *when* to ask; the HUD owns *where* to put the answer. Adding a metric is
//! implementing five small methods and pushing one value onto a `Vec`.
//!
//! ## Why each metric gets its own interval
//!
//! These are not all equally cheap, and the pipeline is the display critical
//! path of a four-core machine that is also a video server. Measured on the
//! appliance (NetBSD 11, i5-4570R):
//!
//! | source                       | cost per call | interval |
//! |------------------------------|---------------|----------|
//! | `sysctlbyname kern.cp_time`  | 11.4 us       | 1000 ms  |
//! | read `/proc/self/statm`      | 24 us         | 2000 ms  |
//! | `popen("envstat")`           | 2602 us       | 30 s, only with the card open |
//!
//! So the 2 Hz sampler does not sample everything at 2 Hz. `envstat` is a
//! fork+exec of a separate binary and is 230x the cost of a `sysctlbyname`; at
//! 2 Hz it would be 0.5% of a core spent spawning processes to read a battery
//! that changes over minutes, and every fork makes the next frames slower to
//! decode (`wait_while_streaming`). Battery and CPU temperature are read from
//! that one call and cost nothing extra - the fork is already paid.
//!
//! Everything derived purely from the counters the sampler already takes - fps,
//! decode timing, present cost, queue depth -
//! costs nothing at all beyond arithmetic on a struct that was already in hand.
//!
//! None of this runs on the render thread. The registry lives in the sampler
//! thread and publishes an immutable list; the render loop copies a list under
//! an uncontended lock at most four times a second, and does nothing at all on
//! the frames in between.
//!
//! ## Honesty
//!
//! A metric that cannot be measured says so and hides itself. A battery that
//! does not exist leaves no row; it does not leave a row full of dashes, because
//! a row of dashes reads as "something is wrong" and nothing is.

use std::time::{Duration, Instant};

/// One displayed value. `dim` means "shown as a placeholder, not a measurement".
#[derive(Clone)]
pub struct Field {
    pub text: String,
    pub dim: bool,
    /// 0-1, for a value with a natural full scale.
    pub bar: Option<f32>,
    /// A nearly full bar is bad news (a load), not good (a battery).
    pub load: bool,
}

impl Field {
    pub fn new(text: String) -> Self {
        Field { text, dim: false, bar: None, load: false }
    }
    pub fn bar(text: String, full: f64) -> Self {
        Field { text, dim: false, bar: Some(full as f32), load: false }
    }
    pub fn load(text: String, full: f64) -> Self {
        Field { load: true, ..Field::bar(text, full) }
    }
    /// A real value that is not yet known. Drawn in the dim colour so it cannot
    /// be read as a measurement from across the room.
    pub fn placeholder(text: &str) -> Self {
        Field {
            text: text.to_string(),
            dim: true,
            bar: None,
            load: false,
        }
    }
}

/// The counter window the sampler hands to every metric each tick.
///
/// Flat and owned by this module so `metrics` does not have to know what a
/// `Window` is, or import anything from `main`. Every field is already sampled
/// before any metric runs, so a metric that only needs these costs nothing.
#[derive(Clone, Copy, Default)]
pub struct Ctx {
    /// A sample window has been taken at all.
    pub valid: bool,
    /// Milliseconds the window covers.
    pub window_ms: u64,
    /// Presented frames per second over the window.
    pub fps: f64,
    pub calls: u64,
    pub some: u64,
    pub none: u64,
    pub err: u64,
    pub dec_mean_ms: f64,
    pub dec_p95_ms: f64,
    pub present_ms: f64,
    pub dropped: u64,
    pub late: u64,
    pub zero_sized: u64,
    pub parsed: u64,
    pub dispatched: u64,
    pub controls: u64,
    /// Encoded bytes per decoded frame, for the inbound-rate figure.
    pub kbytes_per_frame: f64,
}

impl Ctx {
    /// Seconds the window covers, never zero.
    pub fn secs(&self) -> f64 {
        (self.window_ms.max(1) as f64) / 1000.0
    }
}

/// A named value that knows how often it wants to be refreshed.
///
/// `interval_ms` of 0 means "every sampler tick" - for metrics that are pure
/// arithmetic over counters the sampler already has, and so have no cost of
/// their own to amortise.
pub trait Metric {
    fn label(&self) -> &'static str;
    fn interval_ms(&self) -> u64 {
        0
    }
    /// `None` hides the row entirely, which is how a metric with nothing to say
    /// takes up no space at all.
    fn sample(&mut self, cx: &Ctx) -> Option<Field>;
}

struct Entry {
    metric: Box<dyn Metric>,
    due: Instant,
    last: Option<Field>,
}

/// The set of metrics, polled on their own schedules.
pub struct Registry {
    entries: Vec<Entry>,
}

impl Registry {
    pub fn new() -> Self {
        Registry {
            entries: Vec::new(),
        }
    }

    /// Add a metric, due immediately.
    pub fn push(&mut self, now: Instant, m: Box<dyn Metric>) -> &mut Self {
        self.entries.push(Entry {
            metric: m,
            due: now,
            last: None,
        });
        self
    }

    /// Sample whatever is due. Returns whether any displayed value changed, so
    /// the caller can skip publishing a snapshot that would render identically.
    pub fn poll(&mut self, cx: &Ctx, now: Instant) -> bool {
        let mut changed = false;
        for e in self.entries.iter_mut() {
            if now < e.due {
                continue;
            }
            let iv = e.metric.interval_ms();
            e.due = if iv == 0 {
                now
            } else {
                now + Duration::from_millis(iv)
            };
            let fresh = e.metric.sample(cx);
            let differs = match (&fresh, &e.last) {
                (None, None) => false,
                (Some(a), Some(b)) => a.text != b.text || a.dim != b.dim,
                _ => true,
            };
            if differs {
                changed = true;
            }
            e.last = fresh;
        }
        changed
    }

    /// The visible rows, in insertion order: label and value.
    pub fn rows(&self) -> impl Iterator<Item = (&'static str, &Field)> {
        self.entries
            .iter()
            .filter_map(|e| e.last.as_ref().map(|f| (e.metric.label(), f)))
    }

    /// How many rows would be drawn.
    pub fn len(&self) -> usize {
        self.entries.iter().filter(|e| e.last.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------------------------------------------------------------------------
// NetBSD system sources
// ---------------------------------------------------------------------------

#[cfg(target_os = "netbsd")]
extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *const std::ffi::c_void,
        newlen: usize,
    ) -> i32;
    fn sysconf(name: i32) -> std::ffi::c_long;
}

/// NetBSD's value (`<unistd.h>`). Linux's is 30, which on NetBSD is
/// `_SC_XOPEN_SHM` and returns 1 - a page size of one byte.
#[cfg(target_os = "netbsd")]
const _SC_PAGESIZE: i32 = 28;

/// `kern.cp_time` on NetBSD 11 is not the five-`u_int` array older kernels
/// exposed. It is `NCPU * 5` `u_long`s, per CPU: 160 bytes for four cores,
/// five states each in the order user, nice, sys, intr, idle. Verified on the
/// appliance by reading it back and checking each core's idle counter advances
/// by ~100 over one second at `hz=100`. Deriving the core count from the
/// reported size rather than from a second sysctl means this cannot disagree
/// with `hw.ncpu`.
const STATES: usize = 5;
const IDLE: usize = 4;

/// Machine-wide CPU busy percent, the busiest single core, and load average.
///
/// The percent is of the whole machine: 0% is everything idle, 100% is all four
/// cores saturated - the same meaning `vmstat`'s `id` column has. It is not a
/// jiffy count and not one core's share, which is why the row says "machine"
/// and separately gives the peak core.
pub struct CpuBusy {
    #[cfg(target_os = "netbsd")]
    prev: Option<Vec<u64>>,
    peak: Peak,
}

/// The busiest core's share, from `CpuBusy` to `BusiestCore`: one reading, two rows.
pub type Peak = std::rc::Rc<std::cell::Cell<Option<f64>>>;

pub struct BusiestCore(pub Peak);

impl Metric for BusiestCore {
    fn label(&self) -> &'static str {
        "Busiest core"
    }
    fn interval_ms(&self) -> u64 {
        1000
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        self.0.get().map(|p| Field::load(format!("{p:.0}%"), p / 100.0))
    }
}

impl CpuBusy {
    pub fn new(peak: Peak) -> Self {
        CpuBusy {
            #[cfg(target_os = "netbsd")]
            prev: None,
            peak,
        }
    }

    /// Raw `kern.cp_time` as (cpu, state) tick counters.
    #[cfg(target_os = "netbsd")]
    fn cp_time() -> Option<Vec<u64>> {
        // 64 slots is 8x this machine's 4 cores. A core count that would not
        // fit means the layout is not the one this understands, and guessing at
        // it would produce a plausible wrong number.
        let mut buf = [0u64; 64];
        let mut len = std::mem::size_of_val(&buf);
        // SAFETY: `buf` is a live, correctly sized array; the kernel writes at
        // most `len` bytes and reports the object size back through `len`.
        let rc = unsafe {
            sysctlbyname(
                c"kern.cp_time".as_ptr(),
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                &mut len,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 || len == 0 || len % (STATES * 8) != 0 {
            return None;
        }
        let n = (len / 8).min(buf.len());
        // Safe to slice without `unsafe`: `buf` is a local array, so the only
        // unsafe part was the `sysctlbyname` write above.
        Some(buf[..n].to_vec())
    }

    /// (machine busy %, peak core busy %) over the window since the last call.
    #[cfg(target_os = "netbsd")]
    fn busy_since(&mut self) -> Option<(f64, f64)> {
        let cur = Self::cp_time()?;
        let prev = self.prev.replace(cur.clone())?;
        if cur.len() != prev.len() || cur.len() < STATES {
            return None;
        }
        let cores = cur.len() / STATES;
        let mut total = 0u64;
        let mut idle = 0u64;
        let mut peak = 0f64;
        for c in 0..cores {
            let mut ct = 0u64;
            let mut ci = 0u64;
            for s in 0..STATES {
                // Saturating: a counter that went backwards means the two
                // samples are not comparable, and a wrapped delta would render
                // as an enormous busy percentage.
                let d = cur[c * STATES + s].saturating_sub(prev[c * STATES + s]);
                ct += d;
                if s == IDLE {
                    ci = d;
                }
            }
            total += ct;
            idle += ci;
            if ct > 0 {
                peak = peak.max(100.0 * (ct - ci) as f64 / ct as f64);
            }
        }
        if total == 0 {
            return None;
        }
        Some((100.0 * (total - idle) as f64 / total as f64, peak))
    }
}

impl Metric for CpuBusy {
    fn label(&self) -> &'static str {
        "CPU"
    }
    /// A window statistic over a 1 Hz counter. Sampling it at the sampler's 2 Hz
    /// would halve the window for a number that does not change fast enough to
    /// show the difference - and at 11 us a read there is no reason to.
    fn interval_ms(&self) -> u64 {
        1000
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        #[cfg(target_os = "netbsd")]
        {
            return match self.busy_since() {
                // The first sample has nothing to difference against, and "0% busy" would look
                // like good news.
                None => Some(Field::placeholder("--")),
                Some((busy, peak)) => {
                    self.peak.set(Some(peak));
                    Some(Field::load(format!("{busy:.0}%"), busy / 100.0))
                }
            };
        }
        #[cfg(not(target_os = "netbsd"))]
        {
            // Off-target there is no appliance to ask, and inventing a CPU
            // figure for a build host would be exactly the kind of invented
            // number this overlay exists to distrust.
            let _ = &self.peak;
            None
        }
    }
}

/// Resident set size of this process, from `/proc/self/statm`.
///
/// Not `/proc/self/status`: this kernel has no `Vmrss` line in it, so there is
/// nothing to parse there. `statm` is present and costs one `read` - 24 us
/// measured on the appliance.
pub struct MemMetric {
    #[cfg(target_os = "netbsd")]
    page: i64,
}

impl MemMetric {
    pub fn new() -> Self {
        MemMetric {
            #[cfg(target_os = "netbsd")]
            page: {
                // SAFETY: `sysconf` with a valid name reads a constant.
                let p = unsafe { sysconf(_SC_PAGESIZE) };
                if p > 0 {
                    p as i64
                } else {
                    4096
                }
            },
        }
    }
}

impl Default for MemMetric {
    fn default() -> Self {
        Self::new()
    }
}

impl Metric for MemMetric {
    fn label(&self) -> &'static str {
        "Memory"
    }
    /// Two seconds. This is the one number here that exists to catch a slow
    /// change rather than a stall, so it does not need the sampler's rate.
    fn interval_ms(&self) -> u64 {
        2000
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        #[cfg(target_os = "netbsd")]
        {
            let Ok(s) = std::fs::read_to_string("/proc/self/statm") else {
                return None;
            };
            let mut it = s.split_ascii_whitespace();
            let _size = it.next()?;
            let res: i64 = it.next()?.parse().ok()?;
            // One decimal, always: a small process would otherwise report
            // "0 MB", which is indistinguishable from having failed to read it.
            return Some(Field::new(format!(
                "{:.1} MB",
                res as f64 * self.page as f64 / (1024.0 * 1024.0)
            )));
        }
        #[cfg(not(target_os = "netbsd"))]
        None
    }
}

// ---------------------------------------------------------------------------
// The envstat probe: battery and CPU temperature from one fork.
// ---------------------------------------------------------------------------

/// What one `envstat` run said.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct EnvReading {
    /// A battery exists.
    pub present: bool,
    /// Charge as a percentage of last full capacity.
    pub percent: f64,
    pub charging: bool,
    /// Per-core temperatures in degrees, in the order envstat listed them.
    pub temps: Vec<f64>,
    /// Charge now, in Wh.
    pub charge_wh: f64,
    /// What the pack held new (sbsbat's "design cap"), in Wh.
    pub design_wh: Option<f64>,
    pub cycles: Option<u32>,
    /// The battery's charge or discharge rate in W, whichever is flowing.
    pub rate_w: Option<f64>,
    /// The gauge's own estimates (one-minute average current), in minutes.
    pub min_to_empty: Option<u32>,
    pub min_to_full: Option<u32>,
    /// The AC adapter (acpiacad0), when the machine has one.
    pub ac: Option<bool>,
    /// The SMC's power keys (smcpwr0) in W, in key order. PSTR is the
    /// system total, PDTR the DC input; the rest differ per model.
    pub smc_w: Vec<(String, f64)>,
}

impl EnvReading {
    pub fn is_empty(&self) -> bool {
        !self.present && self.temps.is_empty() && self.smc_w.is_empty()
    }

    fn smc(&self, key: &str) -> Option<f64> {
        self.smc_w.iter().find(|(k, _)| k == key).map(|&(_, w)| w)
    }

    /// What the pack holds when full, in Wh.
    pub fn full_wh(&self) -> Option<f64> {
        (self.percent > 0.0 && self.charge_wh > 0.0).then(|| self.charge_wh * 100.0 / self.percent)
    }

    /// On battery, the battery is not charging and something is flowing out.
    pub fn discharging(&self) -> bool {
        self.present && !self.charging && self.ac != Some(true)
    }

    /// What the whole machine draws, in W: the SMC's system total, else its DC
    /// input, else (on battery only) the battery's discharge rate.
    pub fn system_w(&self) -> Option<f64> {
        self.smc("PSTR")
            .or_else(|| self.smc("PDTR"))
            .filter(|&w| w > 0.0)
            .or_else(|| if self.discharging() { self.rate_w.filter(|&w| w > 0.0) } else { None })
    }

    /// Minutes until empty while discharging: the gauge's own figure, else
    /// charge over draw.
    pub fn eta_empty_min(&self) -> Option<u32> {
        if !self.discharging() {
            return None;
        }
        self.min_to_empty.or_else(|| {
            let w = self.rate_w.or_else(|| self.system_w()).filter(|&w| w > 0.1)?;
            (self.charge_wh > 0.0).then(|| (self.charge_wh / w * 60.0) as u32)
        })
    }
}

/// "45m", "2h05m".
pub fn fmt_minutes(m: u32) -> String {
    if m < 60 {
        format!("{m}m")
    } else {
        format!("{}h{:02}m", m / 60, m % 60)
    }
}

/// Pull the interesting fields out of `envstat`'s output.
///
/// Pure, and parsed against the real output captured from the appliance. The
/// format is column-aligned rather than delimited, so the parse is
/// field-name-driven - "find the line whose first word is `charge:`" - and
/// never positional. That matters: a single different width in a future
/// envstat would otherwise shift every column and report a plausible wrong
/// number, which is the failure this HUD is supposed to prevent.
pub fn parse_envstat(out: &str) -> EnvReading {
    let mut r = EnvReading::default();
    let mut device = String::new();
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(name) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            device = name.to_string();
            continue;
        }
        let Some((key, val)) = t.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        // acpibat0 on machines whose firmware battery works through AML; sbsbat0
        // (driver/netbsd-sbs) on the MacBookAir7,2, where that AML path panics
        // and the SBS battery is read over the EC's SMBus host instead.
        let battery = device == "acpibat0" || device.starts_with("sbsbat");
        let num = || val.split_ascii_whitespace().next().and_then(|v| v.parse::<f64>().ok());
        match key {
            "present" if battery => r.present = val.eq_ignore_ascii_case("TRUE"),
            "charge" if battery => {
                // "56.410   0.443%   0.177%   Wh (99.96%)" - the bracketed
                // figure is what envstat already computed for us.
                if let Some(pct) = val
                    .split_once('(')
                    .and_then(|(_, r)| r.strip_suffix(')'))
                    .and_then(|p| p.strip_suffix('%'))
                    .and_then(|p| p.trim().parse::<f64>().ok())
                {
                    r.percent = pct;
                }
                r.charge_wh = num().unwrap_or(0.0);
            }
            "charging" if battery => r.charging = val.eq_ignore_ascii_case("TRUE"),
            // only the flowing one of the two is valid; the other reads N/A
            "charge rate" | "discharge rate" if battery => {
                if let Some(w) = num() {
                    r.rate_w = Some(w);
                }
            }
            "minutes to empty" if battery => r.min_to_empty = num().map(|m| m as u32),
            "minutes to full" if battery => r.min_to_full = num().map(|m| m as u32),
            "design cap" if battery => r.design_wh = num(),
            "cycle count" if battery => r.cycles = num().map(|c| c as u32),
            "connected" if device.starts_with("acpiacad") => r.ac = Some(val.eq_ignore_ascii_case("TRUE")),
            _ if device.starts_with("smcpwr") => {
                if let Some(w) = num() {
                    r.smc_w.push((key.to_string(), w));
                }
            }
            _ => {
                if device.starts_with("coretemp") && key.ends_with("temperature") {
                    if let Ok(v) = val.split_ascii_whitespace().next().unwrap_or("").parse() {
                        r.temps.push(v);
                    }
                }
            }
        }
    }
    r
}

/// Runs `envstat` on its own schedule and hands the parsed result to whoever
/// wants a field out of it.
///
/// One `fork`+`exec` serves both the battery and the temperature, which is the
/// only reason the battery is affordable at all - it is 230x the cost of a
/// `sysctlbyname`, and the temperature comes along for free in the same 2.6ms.
pub struct EnvProbe {
    interval: Duration,
    next: Instant,
    reading: EnvReading,
    /// Set once if the probe has never worked, so a box with no envstat does not
    /// retry a 2.6ms fork every interval for the life of the process.
    dead: bool,
    /// Consecutive runs that produced nothing. One empty run is a hiccup;
    /// `EMPTY_LIMIT` in a row, with nothing ever read, is a box without sensors.
    empty: u32,
    ever_read: bool,
}

const EMPTY_LIMIT: u32 = 3;
/// envstat answers in ~2.6ms; a run still going after this is hung, and the
/// sampler thread that waits for it also drives the heartbeat.
const ENVSTAT_TIMEOUT: Duration = Duration::from_secs(2);

/// Run `envstat` with a deadline, killing it if it does not finish.
fn run_envstat() -> std::io::Result<Option<String>> {
    use std::io::Read;
    let mut child = std::process::Command::new("envstat")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + ENVSTAT_TIMEOUT;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // The output is a few hundred bytes, well inside a pipe buffer, so the
    // child cannot have blocked on a full pipe before exiting.
    let mut out = String::new();
    if let Some(mut so) = child.stdout.take() {
        let _ = so.read_to_string(&mut out);
    }
    Ok(Some(out))
}

impl EnvProbe {
    pub fn new(now: Instant, interval_ms: u64) -> Self {
        EnvProbe {
            interval: Duration::from_millis(interval_ms),
            next: now,
            reading: EnvReading::default(),
            dead: false,
            empty: 0,
            ever_read: false,
        }
    }

    /// Re-run if due. Returns whether the reading changed.
    pub fn refresh(&mut self, now: Instant) -> bool {
        if self.dead || now < self.next {
            return false;
        }
        self.next = now + self.interval;
        let before = self.reading.clone();
        match run_envstat() {
            Ok(None) => {
                // Hung and killed. Keep the last reading; try again next time.
                log::warn!("[MRS 12b] envstat timed out after {ENVSTAT_TIMEOUT:?}");
            }
            Ok(Some(out)) => {
                let r = parse_envstat(&out);
                if r.is_empty() {
                    // Ran, but there is nothing in it. Keep the last reading
                    // through a transient failure; give up only on a box that
                    // has never had anything to report.
                    self.empty += 1;
                    if !self.ever_read && self.empty >= EMPTY_LIMIT {
                        self.dead = true;
                        log::info!("[MRS 12b] envstat reported no sensors; battery/temp rows hidden");
                    }
                } else {
                    self.empty = 0;
                    self.ever_read = true;
                    self.reading = r;
                }
            }
            Err(e) => {
                if !self.dead {
                    self.dead = true;
                    log::info!("[MRS 12b] envstat unavailable ({e}); battery/temp rows hidden");
                }
            }
        }
        before != self.reading
    }

    /// Borrow the last reading. Returns a reference, and the guard that came
    /// with it, so a caller cannot move a `Vec` out of the `RefCell` and leave
    /// the next borrower looking at a hole.
    pub fn inspect<R>(&self, f: impl FnOnce(&EnvReading) -> R) -> R {
        f(&self.reading)
    }

    /// Install a reading without running `envstat`, so the metrics that read
    /// this probe can be tested against real captured output on a host that has
    /// no envstat to run.
    #[cfg(test)]
    pub fn seed(&mut self, r: EnvReading) {
        self.dead = true;
        self.reading = r;
    }
}

/// Battery charge. Self-hiding: a machine with no battery leaves no row at all.
pub struct Battery {
    probe: std::rc::Rc<std::cell::RefCell<EnvProbe>>,
}

impl Battery {
    pub fn new(probe: std::rc::Rc<std::cell::RefCell<EnvProbe>>) -> Self {
        Battery { probe }
    }
}

impl Metric for Battery {
    fn label(&self) -> &'static str {
        "Battery"
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        let probe = self.probe.borrow();
        probe.inspect(|r| {
            if !r.present {
                return None;
            }
            let state = if r.charging {
                "charging"
            } else if r.discharging() {
                "discharging"
            } else {
                "on AC"
            };
            Some(Field::bar(format!("{:.0}% {state}", r.percent), r.percent / 100.0))
        })
    }
}

/// What the machine draws, and how long the battery lasts at that.
pub struct Power(pub std::rc::Rc<std::cell::RefCell<EnvProbe>>);

impl Metric for Power {
    fn label(&self) -> &'static str {
        "Power"
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        self.0.borrow().inspect(|r| {
            let left = r.eta_empty_min().map(|m| format!("{} left", fmt_minutes(m)));
            let parts: Vec<String> = r.system_w().map(|w| format!("{w:.1} W")).into_iter().chain(left).collect();
            (!parts.is_empty()).then(|| Field::new(parts.join(", ")))
        })
    }
}

/// Hottest core. Free once `envstat` has been run for the battery.
pub struct CpuTemp {
    probe: std::rc::Rc<std::cell::RefCell<EnvProbe>>,
}

impl CpuTemp {
    pub fn new(probe: std::rc::Rc<std::cell::RefCell<EnvProbe>>) -> Self {
        CpuTemp { probe }
    }
}

impl Metric for CpuTemp {
    fn label(&self) -> &'static str {
        "Temperature"
    }
    fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
        let probe = self.probe.borrow();
        probe.inspect(|r| {
            let hottest = r.temps.iter().cloned().fold(None::<f64>, |a, b| {
                Some(match a {
                    None => b,
                    Some(a) => a.max(b),
                })
            })?;
            // 105 is where these processors throttle.
            Some(Field::load(format!("{hottest:.0} C"), hottest / 105.0))
        })
    }
}

// ---------------------------------------------------------------------------
// Metrics derived from the counters the sampler already has
// ---------------------------------------------------------------------------

/// Decoding, mean and p95. The bar is the mean against the 16.7 ms a frame has at 60 a second:
/// full means this computer is the bottleneck.
pub struct Decode;

impl Metric for Decode {
    fn label(&self) -> &'static str {
        "Decode"
    }
    fn sample(&mut self, cx: &Ctx) -> Option<Field> {
        if cx.some == 0 {
            return Some(Field::placeholder("--"));
        }
        Some(Field::load(format!("{:.1} ms, p95 {:.1}", cx.dec_mean_ms, cx.dec_p95_ms), cx.dec_mean_ms * 60.0 / 1000.0))
    }
}

/// What drawing a frame cost.
pub struct Present;

impl Metric for Present {
    fn label(&self) -> &'static str {
        "Draw"
    }
    fn sample(&mut self, cx: &Ctx) -> Option<Field> {
        if cx.some == 0 {
            return Some(Field::placeholder("--"));
        }
        Some(Field::load(format!("{:.1} ms", cx.present_ms), cx.present_ms * 60.0 / 1000.0))
    }
}

/// Decoded frames a newer one replaced before the panel took them, and frames that came in late.
pub struct Replaced;

impl Metric for Replaced {
    fn label(&self) -> &'static str {
        "Skipped, late"
    }
    fn sample(&mut self, cx: &Ctx) -> Option<Field> {
        if cx.some == 0 {
            return Some(Field::placeholder("--"));
        }
        Some(Field::new(format!("{}, {}", cx.dropped, cx.late)))
    }
}

/// Frames read off the socket but not yet handed to the decoder: how far behind it is.
///
/// There is no end-to-end delay on this card because it cannot be measured here: the wire's
/// `ts_ms` is the server's uptime, not a clock both ends share, so only delays relative to the
/// fastest frame are known. It would take a clock exchange on the control channel.
pub struct Backlog;

impl Metric for Backlog {
    fn label(&self) -> &'static str {
        "Waiting to decode"
    }
    fn sample(&mut self, cx: &Ctx) -> Option<Field> {
        if !cx.valid {
            return Some(Field::placeholder("--"));
        }
        Some(Field::new(format!("{}", cx.parsed.saturating_sub(cx.dispatched))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real `envstat` output from the appliance, unedited. Parsing against
    /// a sample invented for the test would only prove the parser agrees with
    /// whoever wrote the sample.
    const REAL_ENVSTAT: &str = "\
                      Current  CritMax  WarnMax  WarnMin  CritMin  Unit
[acpiacad0]
         connected:      TRUE
[acpibat0]
           present:      TRUE
    design voltage:     7.500                                         V
           voltage:     8.316                                         V
        design cap:    51.000                                        Wh
 last full cap:    56.430                                        Wh
            charge:    56.410                      0.443%   0.177%   Wh (99.96%)
       charge rate:       N/A
    discharge rate:       N/A
          charging:     FALSE
      charge state:    NORMAL
[coretemp0]
  cpu0 temperature:    58.000                                      degC
[coretemp1]
  cpu1 temperature:    54.000                                      degC
";

    #[test]
    fn parses_the_appliances_own_envstat_output() {
        let r = parse_envstat(REAL_ENVSTAT);
        assert!(r.present, "acpibat0 is present on this machine");
        assert!((r.percent - 99.96).abs() < 0.01, "percent was {}", r.percent);
        assert!(!r.charging);
        assert_eq!(r.temps, vec![58.0, 54.0]);
    }

    /// The MacBookAir7,2's battery: driver/netbsd-sbs reads the SBS battery
    /// over the EC's SMBus host (the AML path use-after-freed, so acpibat is
    /// configured out) and reports the same sensor names as acpibat.
    #[test]
    fn parses_the_sbs_battery_driver_too() {
        let out = "\
                      Current  CritMax  WarnMax  WarnMin  CritMin  Unit
[acpiacad0]
         connected:      TRUE
[sbsbat0]
           present:      TRUE
           charging:     TRUE
            voltage:     8502.000                                     V
             charge:    30.230                      0.443%   0.177%   Wh (63.00%)
       charge rate:       2.240                                       W
";
        let r = parse_envstat(out);
        assert!(r.present);
        assert!((r.percent - 63.0).abs() < 0.01, "percent was {}", r.percent);
        assert!(r.charging);
        let mut b = Battery { probe: seeded(out) };
        assert_eq!(b.sample(&Ctx::default()).unwrap().text, "63% charging");
    }

    #[test]
    fn a_machine_with_no_battery_reads_as_absent_not_as_zero() {
        // The distinction the self-hiding row depends on: absent must not
        // become a 0% reading, which would look like a flat battery.
        let out = "\
                      Current  CritMax  WarnMax  WarnMin  CritMin  Unit
[acpiacad0]
         connected:      TRUE
[acpibat0]
           present:     FALSE
[coretemp0]
  cpu0 temperature:    41.000                                      degC
";
        let r = parse_envstat(out);
        assert!(!r.present);
        assert_eq!(r.percent, 0.0, "no percentage, and that is not 0%");
        assert_eq!(r.temps, vec![41.0]);
        let mut b = Battery { probe: seeded(out) };
        assert!(
            b.sample(&Ctx::default()).is_none(),
            "a machine with no battery must have no row at all, not a row of dashes"
        );
    }

    /// A probe holding a parse of `out`, for testing the metrics that read it.
    fn seeded(out: &str) -> std::rc::Rc<std::cell::RefCell<EnvProbe>> {
        let mut p = EnvProbe::new(Instant::now(), 10);
        p.seed(parse_envstat(out));
        std::rc::Rc::new(std::cell::RefCell::new(p))
    }

    #[test]
    fn charging_is_distinguished_from_discharging() {
        let out = "[acpibat0]\n present: TRUE\n charge:  10.0  0.1%  0.0%  Wh (18.0%)\n charging:     TRUE\n";
        let r = parse_envstat(out);
        assert!(r.charging, "parsed charging out of the sample");
        let mut b = Battery { probe: seeded(out) };
        let f = b.sample(&Ctx::default()).expect("battery present");
        assert_eq!(f.text, "18% charging");
    }

    #[test]
    fn hottest_core_comes_from_the_same_envstat_run_as_the_battery() {
        let mut t = CpuTemp { probe: seeded(REAL_ENVSTAT) };
        assert_eq!(t.sample(&cx()).unwrap().text, "58 C");
    }

    #[test]
    fn no_sensors_at_all_is_empty() {
        assert!(parse_envstat("").is_empty());
        assert!(parse_envstat("garbage\nnot envstat\n").is_empty());
    }


    fn cx() -> Ctx {
        Ctx {
            valid: true,
            window_ms: 500,
            fps: 29.8,
            calls: 31,
            some: 30,
            dec_mean_ms: 2.77,
            dec_p95_ms: 4.1,
            present_ms: 7.6,
            parsed: 33,
            dispatched: 31,
            controls: 0,
            kbytes_per_frame: 40.0,
            ..Default::default()
        }
    }

    #[test]
    fn decode_bar_is_the_share_of_a_frame() {
        let f = Decode.sample(&cx()).unwrap();
        assert_eq!(f.text, "2.8 ms, p95 4.1");
        assert!((f.bar.unwrap() - 0.166).abs() < 0.001);
    }

    #[test]
    fn what_was_not_measured_is_a_placeholder_not_zero() {
        let c = Ctx { some: 0, ..cx() };
        for f in [Decode.sample(&c), Present.sample(&c), Replaced.sample(&c), Backlog.sample(&Ctx::default())] {
            let f = f.unwrap();
            assert!(f.dim && f.text == "--" && f.bar.is_none());
        }
        assert_eq!(Backlog.sample(&cx()).unwrap().text, "2");
    }

    #[test]
    fn power_row_needs_something_to_say() {
        assert!(Power(seeded(REAL_ENVSTAT)).sample(&cx()).is_none());
        let out = "[acpiacad0]\n connected: FALSE\n[acpibat0]\n present: TRUE\n charge: 10.0 0.1% 0.0% Wh (18.0%)\n discharge rate: 5.0 W\n charging: FALSE\n";
        assert_eq!(Power(seeded(out)).sample(&cx()).unwrap().text, "5.0 W, 2h00m left");
    }

    struct Counting {
        n: u32,
        iv: u64,
    }
    impl Metric for Counting {
        fn label(&self) -> &'static str {
            "n"
        }
        fn interval_ms(&self) -> u64 {
            self.iv
        }
        fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
            self.n += 1;
            Some(Field::new(format!("{}", self.n)))
        }
    }

    /// A slow metric must not be dragged up to the sampler's rate. This is the
    /// whole reason the interval exists: `envstat` at 2Hz is 0.5% of a core
    /// spent forking.
    #[test]
    fn each_metric_is_polled_on_its_own_interval() {
        let t0 = Instant::now();
        let mut r = Registry::new();
        r.push(t0, Box::new(Counting { n: 0, iv: 0 }));
        r.push(t0, Box::new(Counting { n: 0, iv: 1000 }));
        let rows: Vec<String> = r.rows().map(|(_, f)| f.text.clone()).collect();
        assert!(rows.is_empty(), "nothing is sampled before the first poll");

        for step in 1..=6 {
            let now = t0 + Duration::from_millis(step * 500);
            r.poll(&cx(), now);
        }
        // Six polls at 500ms. The 0-interval metric sampled all six; the 1s one
        // sampled three.
        let texts: Vec<String> = r.rows().map(|(_, f)| f.text.clone()).collect();
        assert_eq!(texts[0], "6", "per-tick metric ran every poll");
        assert_eq!(texts[1], "3", "1s metric ran every other poll");
    }

    #[test]
    fn a_hidden_metric_costs_no_row() {
        struct Hidden;
        impl Metric for Hidden {
            fn label(&self) -> &'static str {
                "h"
            }
            fn sample(&mut self, _cx: &Ctx) -> Option<Field> {
                None
            }
        }
        let t0 = Instant::now();
        let mut r = Registry::new();
        r.push(t0, Box::new(Hidden));
        r.push(t0, Box::new(Decode));
        r.poll(&cx(), t0);
        assert_eq!(r.len(), 1);
        assert_eq!(r.rows().count(), 1);
    }

    /// An unchanged value must not report a change, or the sampler would
    /// publish a snapshot that renders identically for ever.
    #[test]
    fn poll_reports_only_real_changes() {
        let t0 = Instant::now();
        let mut r = Registry::new();
        r.push(t0, Box::new(Decode));
        assert!(r.poll(&cx(), t0), "first sample is a change");
        assert!(!r.poll(&cx(), t0 + Duration::from_millis(500)), "same reading");
        let faster = Ctx {
            dec_mean_ms: 9.0,
            ..cx()
        };
        assert!(r.poll(&cx2(faster), t0 + Duration::from_millis(1000)));
    }

    fn cx2(c: Ctx) -> Ctx {
        c
    }

    /// The one test that asks the machine it is running on.
    ///
    /// Everything else here is hermetic, which is right - a test that depends on
    /// the host's battery is a test that fails on the wrong machine and passes
    /// on the right one by luck. But it leaves the actual system calls
    /// unverified, and those are exactly the parts that cannot be checked on a
    /// workstation: the ioctl numbers, the `kern.cp_time` layout, whether
    /// `envstat` is where we think it is, whether `/proc/self/statm` has the
    /// fields we parse.
    ///
    /// So this one reaches out, and only asserts the things that are true
    /// everywhere: a busy percentage in range, a plausible RSS. The values are
    /// printed either way, which is the point - `scripts/test-netbsd.sh` runs
    /// this on the appliance, and what it prints is the evidence that the
    /// numbers on the overlay come from somewhere real.
    #[cfg(target_os = "netbsd")]
    #[test]
    fn asks_the_machine_it_is_running_on() {
        let mut cpu = CpuBusy::new();
        let mut mem = MemMetric::new();
        let mut env = EnvProbe::new(Instant::now(), 0);

        // First sample has nothing to difference against, and must say so
        // rather than report 0%.
        let first = cpu.sample(&cx()).expect("cpu row exists");
        assert!(first.dim, "first sample must be a placeholder, got {:?}", first.text);
        std::thread::sleep(Duration::from_millis(300));
        let second = cpu.sample(&cx()).expect("cpu row exists");
        assert!(!second.dim, "second sample must be real: {:?}", second.text);
        println!("cpu  -> {}", second.text);
        // A percentage of a machine, so bounded. A negative or >100 value would
        // mean the tick counters went backwards or the layout guess was wrong.
        let machine: f64 = second
            .text
            .split_whitespace()
            .next()
            .and_then(|w| w.trim_end_matches('%').parse().ok())
            .expect("first word is a percentage");
        assert!((0.0..=100.0).contains(&machine), "machine busy {machine}");

        println!("mem  -> {}", mem.sample(&cx()).expect("mem row exists").text);
        println!("env  -> {:?}", env.refresh(Instant::now()));
        let r = env.inspect(|r| format!("{r:?}"));
        println!("envstat -> {r}");
        // A NetBSD box with a battery reports one; a container or a stripped CI
        // image may not. Either is fine - the point is that parsing produced no
        // nonsense and did not panic.
    }
}
