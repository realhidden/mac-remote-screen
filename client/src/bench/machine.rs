//! What machine the numbers came from, and what the host was doing while they
//! were taken.
//!
//! Every number this tool prints is a property of a machine **and** a host load
//! **and** a build. The two failures in this project's history were both about
//! the load and the machine, never the code: a 4x "result" drawn from a host
//! running `bztransmit` at 97% CPU, and an appliance figure (4 fps at
//! 1366x768) quoted beside a Mac figure (3.5 ms conversion) as if they were
//! the same measurement.
//!
//! So the identity of the host is captured next to the measurement, once, and
//! copied into every record in the output. Comparing two JSON files then
//! refuses to silently mix a Mac and a NetBSD appliance.

use std::time::{SystemTime, UNIX_EPOCH};

/// Everything that has to be true for two runs to be comparable.
pub struct Machine {
    pub hostname: String,
    pub os_desc: String,
    pub arch: String,
    pub cpu_brand: String,
    /// Logical cores. The scale for "is the host loaded".
    pub cores_logical: usize,
    pub mem_bytes: Option<u64>,
    pub build_profile: String,
    #[allow(dead_code)]
    pub opt_level: String,
    pub lto: bool,
    pub debug_assertions: bool,
    pub features: Vec<String>,
    pub git_commit: Option<String>,
    pub git_dirty: Option<bool>,
    /// Mean load over the run, and the 1-minute load sampled at the end.
    pub load1m_end: Option<f64>,
    pub load5m_end: Option<f64>,
    /// Wall seconds the process spent, and its user+sys CPU seconds if the
    /// platform will tell us. `None` rather than `0.0` when unavailable, so an
    /// unmeasured CPU figure is not printed as "used no CPU".
    pub wall_s: Option<f64>,
    pub cpu_s: Option<f64>,
}

impl Machine {
    /// A short label for the table header. The point is that a column of these
    /// makes "host vs appliance" impossible to overlook.
    #[allow(dead_code)]
    pub fn label(&self) -> String {
        format!("{} {} / {} cores", self.cpu_brand, self.arch, self.cores_logical)
    }

    /// True when the host was busier than it has cores. A run like this is
    /// still a real measurement of a real machine, but it is a *loaded*
    /// machine, and the diff has to show that.
    pub fn was_loaded(&self) -> bool {
        match self.load1m_end {
            Some(l) => self.cores_logical > 0 && l > self.cores_logical as f64,
            None => false,
        }
    }
}

/// Run a command and take its trimmed stdout, or `None`.
///
/// Used only at start-up, for host identification. Every call site is
/// best-effort and the result is `Option` throughout, because "this platform
/// would not tell us" is a real answer and reporting it as an empty string
/// would be a lie about a machine.
fn capture(cmd: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn sysctl(name: &str) -> Option<String> {
    capture("sysctl", &["-n", name])
}

/// One-minute and five-minute load average.
///
/// `/proc/loadavg` does not exist on the BSDs, which is both the appliance and
/// this host, so the macOS route is `sysctl vm.loadavg` and the parse strips
/// the braces it comes wrapped in. Linux falls back to procfs.
fn loadavg() -> (Option<f64>, Option<f64>) {
    // `sysctl -n vm.loadavg` formats numbers in the *current locale*, so on a
    // machine with a comma decimal separator it prints `{ 7,49 10,27 11,12 }`
    // and `parse::<f64>` returns Err on all three. Measured here rather than
    // assumed: the first version of this silently reported no load at all on
    // a host that had plenty, and "no load data" reads as "quiet".
    if let Some(s) = sysctl("vm.loadavg") {
        let norm = s.replace(',', ".");
        let f: Vec<&str> = norm
            .trim_start_matches('{')
            .trim_end_matches('}')
            .split_whitespace()
            .collect();
        if f.len() >= 3 {
            if let (Ok(a), Ok(b)) = (f[0].parse::<f64>(), f[1].parse::<f64>()) {
                return (Some(a), Some(b));
            }
        }
    }
    if let Some(s) = read_first_line("/proc/loadavg") {
        let f: Vec<&str> = s.split_whitespace().collect();
        if f.len() >= 3 {
            if let (Ok(a), Ok(b)) = (f[0].parse::<f64>(), f[1].parse::<f64>()) {
                return (Some(a), Some(b));
            }
        }
    }
    (None, None)
}

fn read_first_line(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().and_then(|s| s.lines().next().map(|l| l.to_string()))
}

fn cpu_seconds() -> Option<f64> {
    // /proc/self/stat, utime + stime, in clock ticks. Linux and NetBSD (with
    // procfs mounted) both have it. Returns None where they do not, rather
    // than 0.0: "we could not measure CPU" and "the process used no CPU" are
    // different and only one of them is ever right.
    let s = std::fs::read_to_string("/proc/self/stat").ok()?;
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() < 15 {
        return None;
    }
    let a: f64 = f[13].parse().ok()?;
    let b: f64 = f[14].parse().ok()?;
    let ticks: f64 = a + b;
    let hz = capture("getconf", &["CLK_TCK"])
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(100.0);
    Some(ticks / hz)
}

pub fn now_unix_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

pub fn collect(features: &[&str]) -> Machine {
    let arch = std::env::consts::ARCH.to_string();
    // /etc/os-release is Linux-shaped; the BSDs have no equivalent, so their
    // uname is asked for instead. Either way the result states the platform,
    // because "this number is from a Mac" and "this number is from the
    // appliance" have to be distinguishable in the output.
    let os_desc = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("PRETTY_NAME="))
                .map(|l| l.trim_start_matches("PRETTY_NAME=").trim_matches('"').to_string())
        })
        .or_else(|| capture("uname", &["-srm"]).map(|u| u.replace(' ', " ")))
        .unwrap_or_else(|| format!("{} {}", std::env::consts::OS, std::env::consts::FAMILY));

    let cores_avail = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0);
    let (cpu_brand, cores, mem) = if cfg!(any(target_os = "macos", target_os = "ios")) {
        (
            Some(
                sysctl("machdep.cpu.brand_string")
                    .or_else(|| sysctl("hw.model"))
                    .unwrap_or_else(|| "unknown".into()),
            ),
            sysctl("hw.ncpu").and_then(|s| s.parse().ok()),
            sysctl("hw.memsize").and_then(|s| s.parse().ok()),
        )
    } else {
        let brand = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name") || l.starts_with("Machine"))
                .and_then(|l| l.split(':').nth(1))
                .map(|v| v.trim().to_string())
        });
        let n = std::fs::read_to_string("/proc/cpuinfo")
            .map(|s| s.lines().filter(|l| l.starts_with("processor")).count())
            .unwrap_or(0);
        let cores = if n == 0 { None } else { Some(n) };
        let mem = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()))
                .map(|kb| kb * 1024)
        });
        (brand, cores, mem)
    };
    // available_parallelism is the floor, the platform's answer the ceiling:
    // it knows about cgroup limits and about cores it will not schedule onto.
    let cores_logical = cores.unwrap_or(cores_avail).max(cores_avail);

    let (l1, l5) = loadavg();
    let git_dirty = capture("git", &["status", "--porcelain"]).map(|s| !s.is_empty());

    Machine {
        hostname: capture("hostname", &[])
            .or_else(|| read_first_line("/etc/hostname"))
            .unwrap_or_else(|| "unknown".into()),
        os_desc,
        arch,
        cpu_brand: cpu_brand.unwrap_or_else(|| "unknown".into()),
        cores_logical,
        mem_bytes: mem,
        build_profile: if cfg!(debug_assertions) { "debug" } else { "release" }.into(),
        // The workspace sets opt-level 3 and lto = true for every target, and
        // the reason is written in the root Cargo.toml: -Os on a hot numeric
        // decoder is punishing. A benchmark that does not record this cannot
        // tell a fast machine from a fast build.
        opt_level: "3 (workspace profile)".into(),
        lto: !cfg!(debug_assertions),
        debug_assertions: cfg!(debug_assertions),
        features: features.iter().map(|s| s.to_string()).collect(),
        git_commit: capture("git", &["rev-parse", "--short", "HEAD"]),
        git_dirty,
        load1m_end: l1,
        load5m_end: l5,
        wall_s: None,
        cpu_s: cpu_seconds(),
    }
}

impl Machine {
    /// Stamp the wall clock and re-read the load, so "at_end" means at the
    /// end. The load sampled at start-up is the load the *first* frames ran
    /// under, and the question this tool exists to answer - was the host busy
    /// while this was measured - is about the whole run.
    pub fn finish(&mut self, wall_s: f64) {
        self.wall_s = Some(wall_s);
        let (a, b) = loadavg();
        if a.is_some() {
            self.load1m_end = a;
            self.load5m_end = b;
        }
    }
}

/// Resident set size in KiB, best effort.
///
/// Prefers `/proc/self/statm` where it exists and falls back to `ps`. The
/// fallback costs one subprocess per call, which is why the sustained mode only
/// calls it once per window rather than per frame.
pub fn rss_kb() -> Option<u64> {
    if let Ok(s) = std::fs::read_to_string("/proc/self/statm") {
        if let Some(pages) = s.split_whitespace().nth(1) {
            if let Ok(p) = pages.parse::<u64>() {
                let page = 4096u64;
                return Some(p * page / 1024);
            }
        }
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().parse::<u64>().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_identifies_itself() {
        let m = collect(&[]);
        assert!(!m.cpu_brand.is_empty());
        assert!(m.cores_logical > 0, "a benchmark with no core count cannot judge load");
        assert_ne!(m.build_profile, "");
    }

    #[test]
    fn load_over_core_count_is_detected() {
        let mut m = collect(&[]);
        m.cores_logical = 4;
        m.load1m_end = Some(19.0);
        assert!(m.was_loaded());
        m.load1m_end = Some(0.1);
        assert!(!m.was_loaded());
    }

    #[test]
    fn rss_is_reported_when_the_platform_allows() {
        // Not asserted non-None everywhere: the point of the Option is that it
        // can be None. Asserted only that a value, if present, is sane.
        if let Some(kb) = rss_kb() {
            assert!(kb > 0);
        }
    }
}
