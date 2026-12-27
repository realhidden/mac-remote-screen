//! Percentiles, spread, and the verdict on whether a run is worth quoting.
//!
//! This project's history is that measurements were wrong and had to be
//! retracted. The specific failure was not a wrong code path - it was a
//! *precise-looking number produced by a noisy run*, compared against another
//! precise-looking number from a different noisy run, and the difference read
//! as a result. `1e006aa` records it directly: the same code measured 5.06 ms in
//! one run and 23.86 ms in the next, on a host with another process at 97% CPU,
//! and a 4x "win" was drawn from that pair.
//!
//! So no number leaves this tool without, alongside it:
//!   * the iteration count,
//!   * whether outliers were trimmed, and if so how many,
//!   * a spread measure, so a 1.0 and a 4.0 cannot both be "precise",
//!   * a verdict, and the machine it came from.
//!
//! Percentile definition, one definition everywhere: **nearest-rank on the
//! sorted sample vector, index = ceil(q * n) - 1, no interpolation.** So every
//! percentile reported is a value that was actually observed, never a number
//! invented between two samples. `decbench` and `timing.rs` both use a
//! different index expression; this file does not, and the reason is that the
//! definition has to be fixed before two runs can be compared.

/// One recorded set of samples, in milliseconds.
#[derive(Default, Clone, Debug)]
pub struct Samples {
    pub v: Vec<f64>,
    /// The cap this set is holding itself to. Separate from `SAMPLE_CAP` so a
    /// test can exercise the truncation path without pushing two million
    /// samples, and so the two cannot be quietly changed apart.
    pub limit: usize,
    /// Set if the vector hit its cap and later samples were discarded. A
    /// truncated set still has honest percentiles for the samples it holds,
    /// but they describe the beginning of the run, not the whole of it, and a
    /// reader is entitled to know that.
    pub truncated: bool,
    /// Samples discarded once the cap was hit.
    pub dropped_samples: u64,
}

/// Cap on samples retained per stage. At the ~700 fps a flat micro run
/// reaches, 2M samples is about 48 minutes of one stage; no run this tool
/// invites should reach it, and if one does the truncation is reported rather
/// than absorbed.
pub const SAMPLE_CAP: usize = 2_000_000;

impl Samples {
    pub fn with_capacity(n: usize) -> Self {
        Samples { v: Vec::with_capacity(n), limit: SAMPLE_CAP, truncated: false, dropped_samples: 0 }
    }

    /// A set that will refuse to grow past `limit`, and say so.
    #[cfg(test)]
    pub fn with_limit(limit: usize) -> Self {
        Samples { v: Vec::with_capacity(limit.min(64)), limit, truncated: false, dropped_samples: 0 }
    }

    #[inline]
    pub fn push(&mut self, ms: f64) {
        if self.v.len() == self.limit {
            self.truncated = true;
            self.dropped_samples += 1;
            return;
        }
        self.v.push(ms);
    }

    pub fn len(&self) -> usize {
        self.v.len()
    }

    /// Arithmetic mean, or 0.0 for an empty set. Used for the between-run
    /// spread, where an empty set is a broken run rather than a fast one.
    pub fn mean(&self) -> f64 {
        if self.v.is_empty() {
            0.0
        } else {
            self.v.iter().sum::<f64>() / self.v.len() as f64
        }
    }

    pub fn is_empty(&self) -> bool {
        self.v.is_empty()
    }

    /// Drop the highest and lowest `frac` of samples, keeping the middle.
    ///
    /// **Off by default.** Trimming is defensible when the tail is known to be
    /// something other than the thing being measured - a scheduler preemption,
    /// a first-touch page fault - and indefensible as a way to make a number
    /// look better. The client knows the first case and not the second, so a
    /// trimmed run is labelled as trimmed in every output and carries the count
    /// removed, and the untrimmed statistics are still reported alongside.
    pub fn trimmed(&self, frac: f64) -> Samples {
        if self.v.is_empty() || frac <= 0.0 {
            return self.clone();
        }
        let mut s: Vec<f64> = self.v.clone();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let cut = ((s.len() as f64) * frac).floor() as usize;
        let n = s.len().saturating_sub(2 * cut);
        if n == 0 {
            return self.clone();
        }
        Samples {
            v: s[cut..cut + n].to_vec(),
            limit: self.limit,
            truncated: self.truncated,
            dropped_samples: self.dropped_samples,
        }
    }
}

/// Everything the report says about one stage's distribution.
#[derive(Default, Clone, Debug)]
#[allow(dead_code)]
pub struct Spread {
    pub n: usize,
    pub min: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: f64,
    pub max: f64,
    pub mean: f64,
    pub stddev: f64,
    /// Interquartile range, ms. The most robust spread measure there is, and
    /// the one to look at first: it is unaffected by the tail entirely.
    pub iqr: f64,
    /// p90 / p50. 1.0 means the fast half and the slow tail are the same.
    pub p90_over_p50: f64,
    /// Coefficient of variation. Ignores the tail by construction and is the
    /// number to compare across stages of different means.
    pub cv: f64,
    /// Samples removed by the trim, if one was applied.
    pub trimmed: usize,
    /// True if the sample vector hit its cap.
    pub truncated: bool,
}

/// Nearest-rank percentile. See the module note for why this definition.
pub fn pct(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let n = sorted.len();
    let rank = (q * n as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(n - 1);
    sorted[idx]
}

pub fn summarise(s: &Samples) -> Spread {
    if s.v.is_empty() {
        return Spread::default();
    }
    let mut v = s.v.clone();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    let mean = v.iter().sum::<f64>() / n as f64;
    let var = if n > 1 {
        v.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / (n - 1) as f64
    } else {
        0.0
    };
    let p50 = pct(&v, 0.50);
    let p75 = pct(&v, 0.75);
    let p25 = pct(&v, 0.25);
    let p90 = pct(&v, 0.90);
    Spread {
        n,
        min: v[0],
        p50,
        p90,
        p95: pct(&v, 0.95),
        p99: pct(&v, 0.99),
        p999: pct(&v, 0.999),
        max: v[n - 1],
        mean,
        stddev: var.sqrt(),
        iqr: p75 - p25,
        p90_over_p50: if p50 > 0.0 { p90 / p50 } else { 0.0 },
        cv: if mean > 0.0 { var.sqrt() / mean } else { 0.0 },
        trimmed: 0,
        truncated: s.truncated,
    }
}

/// How the samples were produced, and whether to trust them.
#[derive(Clone, Debug, Default)]
pub struct Verdict {
    /// "quiet" | "moderate" | "noisy" | "unusable"
    pub level: String,
    pub reasons: Vec<String>,
}

impl Verdict {
    fn worst(a: usize, b: usize) -> usize {
        a.max(b)
    }

    fn level_of(n: usize) -> &'static str {
        match n {
            0 => "quiet",
            1 => "moderate",
            _ => "noisy",
        }
    }
}

/// Classify a run from the two spreads that matter: the within-run tail
/// (p90/p50, cv) and the between-run spread of the median, if the arm was
/// repeated.
///
/// The between-run figure is the honest one for the failure in `1e006aa`:
/// a single run's p50 can look tight while the same arm repeated five times
/// swings 4x. Repeats exist so that is visible, and it costs little.
pub fn verdict(within: &Spread, between: Option<&BetweenRuns>, load1m: Option<f64>, cores: usize) -> Verdict {
    let mut sev = 0usize;
    let mut reasons = Vec::new();

    let wr = if within.p90_over_p50 > 2.0 || within.cv > 0.5 {
        2
    } else if within.p90_over_p50 > 1.35 || within.cv > 0.2 {
        1
    } else {
        0
    };
    if wr > 0 {
        reasons.push(format!(
            "within-run spread: p90/p50 {:.2}, cv {:.2} over {} samples",
            within.p90_over_p50, within.cv, within.n
        ));
    }
    sev = Verdict::worst(sev, wr);

    if let Some(b) = between {
        if b.rel_spread > 0.30 {
            sev = Verdict::worst(sev, 2);
            reasons.push(format!(
                "between-run spread {:.0}% over {} repeats (medians {})",
                b.rel_spread * 100.0,
                b.repeats,
                b.medians.iter().map(|m| format!("{m:.3}")).collect::<Vec<_>>().join(", ")
            ));
        } else if b.rel_spread > 0.12 {
            sev = Verdict::worst(sev, 1);
            reasons.push(format!(
                "between-run spread {:.0}% over {} repeats",
                b.rel_spread * 100.0, b.repeats
            ));
        }
    }

    // Machine load is not the run's fault, but it is the reader's business:
    // a benchmark taken on a loaded host is not a faster or slower machine, it
    // is a different machine, and conflating the two is what produced the
    // retracted numbers.
    if let Some(l) = load1m {
        if cores > 0 && l > cores as f64 {
            sev = Verdict::worst(sev, 2);
            reasons.push(format!(
                "host load {:.2} exceeds {} logical cores while the run was measured",
                l, cores
            ));
        } else if cores > 0 && l > cores as f64 * 0.5 {
            sev = Verdict::worst(sev, 1);
            reasons.push(format!("host load {:.2} against {} logical cores", l, cores));
        }
    }

    if within.n < 30 {
        reasons.push(format!("only {} samples - too few for a p95 to mean anything", within.n));
        sev = Verdict::worst(sev, 1);
    }
    if within.truncated {
        reasons.push("sample vector hit its cap and later samples were discarded".into());
        sev = Verdict::worst(sev, 2);
    }

    Verdict { level: Verdict::level_of(sev).into(), reasons }
}

/// One run of the same arm, and how far apart the runs of it were.
#[derive(Clone, Debug, Default)]
pub struct BetweenRuns {
    pub repeats: usize,
    /// The per-repeat figure, in ms. Whatever was chosen as the arm's headline
    /// number, in the order the runs happened.
    pub medians: Vec<f64>,
    /// (max - min) / **median** of the repeats.
    ///
    /// The median and not the mean, deliberately. The failure this exists to
    /// catch is one wild repeat among several good ones - which is exactly
    /// what `1e006aa` recorded (5.06 ms, then 23.86 ms) - and a mean is dragged
    /// up by the outlier, which *shrinks* the very ratio meant to expose it.
    /// With the five repeats `1e006aa` implies, the mean gives 2.1 and the
    /// median gives 3.7.
    pub rel_spread: f64,
}

pub fn between(medians: Vec<f64>) -> Option<BetweenRuns> {
    if medians.len() < 2 {
        return None;
    }
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for m in &medians {
        lo = lo.min(*m);
        hi = hi.max(*m);
    }
    let mut sorted = medians.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = stats_median(&sorted);
    Some(BetweenRuns {
        repeats: medians.len(),
        medians,
        rel_spread: if med > 0.0 { (hi - lo) / med } else { 0.0 },
    })
}

/// Middle of a sorted slice; the mean of the middle two for an even count.
fn stats_median(sorted: &[f64]) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

/// Least-squares slope of `y` against `x`, for drift detection.
pub fn slope(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return 0.0;
    }
    let mx = xs[..n].iter().sum::<f64>() / n as f64;
    let my = ys[..n].iter().sum::<f64>() / n as f64;
    let mut num = 0.0;
    let mut den = 0.0;
    for i in 0..n {
        num += (xs[i] - mx) * (ys[i] - my);
        den += (xs[i] - mx) * (xs[i] - mx);
    }
    if den == 0.0 {
        0.0
    } else {
        num / den
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_hits_observed_samples() {
        let v: Vec<f64> = (1..=100).map(|i| i as f64).collect();
        // ceil(0.5*100)-1 = 49 -> the 50th sample.
        assert_eq!(pct(&v, 0.5), 50.0);
        assert_eq!(pct(&v, 0.95), 95.0);
        assert_eq!(pct(&v, 0.99), 99.0);
        assert_eq!(pct(&v, 1.0), 100.0);
        // Every percentile is a real sample, never an interpolation.
        for q in [0.1, 0.25, 0.5, 0.75, 0.9, 0.95, 0.99] {
            assert!(v.contains(&pct(&v, q)), "p{q} is not an observed sample");
        }
    }

    #[test]
    fn percentile_handles_degenerate_input() {
        assert_eq!(pct(&[], 0.5), 0.0);
        assert_eq!(pct(&[7.0], 0.99), 7.0);
    }

    /// The exact failure this file exists for: five repeats of one arm, the
    /// first two wildly different, must not be reported as a quiet run.
    #[test]
    fn between_run_spread_is_reported() {
        // The recorded `1e006aa` pair, surrounded by three ordinary runs.
        let b = between(vec![5.06, 5.10, 23.86, 5.08, 5.02]).expect("repeats");
        assert!(b.rel_spread > 3.0, "rel_spread {} should be > 3", b.rel_spread);
        let s = summarise(&Samples { v: vec![5.06, 5.10, 5.08, 5.02], ..Default::default() });
        let v = verdict(&s, Some(&b), None, 10);
        assert_eq!(v.level, "noisy");
        assert!(v.reasons.iter().any(|r| r.contains("between-run")));
    }

    #[test]
    fn a_repeat_agreement_is_quiet() {
        let b = between(vec![5.06, 5.08, 5.02, 5.09]).expect("repeats");
        assert!(b.rel_spread < 0.02);
        let s = summarise(&Samples { v: (0..500).map(|i| 5.0 + (i % 3) as f64 * 0.01).collect(), ..Default::default() });
        assert_eq!(verdict(&s, Some(&b), Some(0.2), 10).level, "quiet");
    }

    /// A loaded host is a different machine, and the verdict has to say so
    /// even when the run's own spread is tight.
    #[test]
    fn load_over_core_count_downgrades_the_verdict() {
        let s = summarise(&Samples { v: (0..500).map(|i| 5.0 + (i % 3) as f64 * 0.01).collect(), ..Default::default() });
        let v = verdict(&s, None, Some(18.0), 10);
        assert_eq!(v.level, "noisy");
        assert!(v.reasons.iter().any(|r| r.contains("host load")));
    }

    #[test]
    fn trimming_keeps_the_middle_and_is_reported_as_a_reduction() {
        let s = Samples { v: (0..1000).map(|i| i as f64).collect(), ..Default::default() };
        let full = summarise(&s);
        let cut = summarise(&s.trimmed(0.05));
        assert_eq!(cut.n, 900);
        // 5% off each tail of 0..1000 leaves 50..949. The median barely moves -
        // a symmetric trim of a symmetric distribution should not shift it -
        // but the range and the IQR shrink, and that is what trimming is for.
        assert_eq!(cut.min, 50.0);
        assert_eq!(cut.max, 949.0);
        assert_eq!(cut.p50, 499.0);
        assert!(cut.iqr < full.iqr);
        // Trimming nothing is not an error, just a no-op.
        assert_eq!(s.trimmed(0.0).len(), 1000);
    }

    #[test]
    fn slope_detects_drift_and_ignores_a_flat_run() {
        let xs: Vec<f64> = (0..20).map(|i| i as f64).collect();
        let rising: Vec<f64> = xs.iter().map(|x| 1.0 + 0.5 * x).collect();
        assert!((slope(&xs, &rising) - 0.5).abs() < 1e-9);
        let flat: Vec<f64> = xs.iter().map(|_| 3.0).collect();
        assert_eq!(slope(&xs, &flat), 0.0);
        assert_eq!(slope(&xs[..1], &flat[..1]), 0.0);
    }

    #[test]
    fn sample_cap_is_reported_not_hidden() {
        // A cap of four, so the test does not have to push two million.
        let mut s = Samples::with_limit(4);
        for i in 0..10 {
            s.push(i as f64);
        }
        assert!(s.truncated);
        assert_eq!(s.dropped_samples, 6);
        assert_eq!(s.len(), 4);
    }
}
