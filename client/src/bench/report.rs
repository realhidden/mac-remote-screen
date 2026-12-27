//! The two outputs: a table for a person, JSON for a diff.
//!
//! The JSON exists because the user wants to compare this over time and
//! comparing screenshots of text is not that. The schema is versioned
//! (`mrsbench/1`) and additive-only: a field is added, never repurposed, so a
//! file written by an older build stays readable and a diff between two files
//! means what it looks like.
//!
//! The table exists because a JSON file does not tell you at a glance which
//! stage dominates, and that is the question most runs are being made to
//! answer. Every row carries its own machine, its own verdict, and an asterisk
//! when the run is not valid - so an invalid row cannot be skimmed past as
//! just another number.

use super::json::J;
use super::machine::Machine;
use super::stats::Verdict;
use super::sustained::Sustained;
use super::sweep::Arm;

/// Bump when the schema changes incompatibly. Additive changes do not need it.
pub const SCHEMA: &str = "mrsbench/1";

/// What a run is. Fixed strings, so a diff can group by them.
pub fn mode_caveat(mode: &str) -> &'static str {
    match mode {
        "micro" => super::sweep::Mode::Micro.caveat(),
        "pipeline" => super::sweep::Mode::Pipeline.caveat(),
        _ => "unknown mode",
    }
}

/// The header line every table carries: the machine, the build, and the load.
///
/// This is the line that stops a host number being read as an appliance number.
/// It is printed above the table *and* written into the JSON, because a JSON
/// file that has been through a paste or a merge still has it.
pub fn machine_banner(m: &Machine) -> String {
    let load = match m.load1m_end {
        Some(l) => format!("{l:.2}"),
        None => "unavailable".into(),
    };
    format!(
        "{}\n  {} / {} cores / {} RAM | build {} (lto={}) features [{}] | git {} {} | load(1m) {load}",
        m.cpu_brand,
        m.os_desc,
        m.cores_logical,
        m.mem_bytes
            .map(|b| format!("{:.1} GB", b as f64 / 1e9))
            .unwrap_or_else(|| "?".into()),
        m.build_profile,
        m.lto,
        if m.features.is_empty() { "none".to_string() } else { m.features.join(",") },
        m.git_commit.as_deref().unwrap_or("?"),
        match m.git_dirty {
            Some(true) => "(dirty tree)",
            Some(false) => "",
            None => "",
        },
        load = load
    )
}

fn fmt(v: Option<f64>, dp: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{:.*}", dp, x),
        _ => "-".into(),
    }
}

fn verdict_mark(v: &Verdict) -> &'static str {
    match v.level.as_str() {
        "quiet" => ".",
        "moderate" => "~",
        "noisy" => "!",
        _ => "?",
    }
}

/// The per-stage breakdown for one arm: p50/p95/p99, and the share of the
/// frame. This is the table that makes "conversion is 74% of it" a number
/// rather than a claim.
pub fn stage_table(arm: &Arm) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "\n  {}  [{}]  {}\n",
        arm.id,
        arm.mode,
        if arm.valid { "" } else { "  ** INVALID **" }
    ));
    s.push_str(&format!(
        "    {:<24} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>8}\n",
        "stage", "n", "p50", "p90", "p95", "p99", "mean", "share"
    ));
    for (name, unit, sp) in &arm.stages {
        let share = arm
            .shares
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| *v)
            .unwrap_or(0.0);
        s.push_str(&format!(
            "    {:<24} {:>7} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.1}%  {}\n",
            name,
            sp.n,
            sp.p50,
            sp.p90,
            sp.p95,
            sp.p99,
            sp.mean,
            share * 100.0,
            unit.as_str(),
        ));
    }
    let t = &arm.total_spread;
    s.push_str(&format!(
        "    {:<24} {:>7} {:>7.3} {:>7.3} {:>7.3} {:>7.3} {:>7.3}{}\n",
        "TOTAL per frame",
        t.n,
        t.p50,
        t.p90,
        t.p95,
        t.p99,
        t.mean,
        if arm.per_frame_distribution { "" } else { "   <- sum of means, not a distribution" }
    ));
    if let Some(b) = arm.blended_mean_ms {
        // The check that makes the breakdown trustworthy. If the production
        // decoder's own blended time and the sum of the decomposed stages
        // disagree by much, one of them is not the client's path. Measured on the
        // same bitstream in the same process, so the comparison is like for like.
        let delta = if arm.total_mean_ms > 0.0 {
            (b - arm.total_mean_ms) / arm.total_mean_ms * 100.0
        } else {
            0.0
        };
        let flag = if delta.abs() > 15.0 { "   <-- TOO LARGE: the split is not the client's path" } else { "" };
        s.push_str(&format!(
            "    reference: production AnnexBDecoder::decode, same stream, same process: \
             {b:.3} ms ({delta:+.1}% vs the decomposed total){flag}\n"
        ));
    }
    s.push_str(&format!(
        "    verdict {} {}{}\n",
        verdict_mark(&arm.verdict),
        arm.verdict.level,
        if arm.verdict.reasons.is_empty() {
            String::new()
        } else {
            format!("\n      - {}", arm.verdict.reasons.join("\n      - "))
        }
    ));
    if !arm.invalid_reasons.is_empty() {
        s.push_str(&format!("    NOT A RESULT:\n      - {}\n", arm.invalid_reasons.join("\n      - ")));
    }
    for n in &arm.notes {
        s.push_str(&format!("    note: {n}\n"));
    }
    s
}

/// The sweep table: one row per arm, so a curve is visible as a shape.
pub fn sweep_table(arms: &[Arm]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "\n{:<34} {:>7} {:>8} {:>7} {:>7} {:>7} {:>7} {:>6} {:>7} {:>5}\n",
        "arm", "res", "backend", "decT", "convT", "p50tot", "fps", "conv%", "frames", "verdict"
    ));
    for a in arms {
        let conv = a.shares.iter().find(|(k, _)| k == "convert").map(|(_, v)| *v).unwrap_or(0.0);
        s.push_str(&format!(
            "{:<34} {:>7} {:>8} {:>7} {:>7} {:>7.3} {:>7.1} {:>5.0}% {:>7} {:>3}{} {}\n",
            a.id,
            format!("{}x{}", a.width, a.height),
            a.backend,
            a.decode_threads,
            a.conv_threads,
            a.total_mean_ms,
            a.fps,
            conv * 100.0,
            match &a.pipeline {
                Some(o) => format!("{}p/{}au", o.presented, o.rec.aus_dispatched),
                None => format!("{}fr/{}au", a.frames_out, a.aus_dispatched),
            },
            verdict_mark(&a.verdict),
            a.verdict.level,
            if a.valid { "" } else { " ** INVALID **" },
        ));
    }
    s
}

/// The sustained table: one row per second, so drift is a shape and not a
/// claim.
pub fn sustained_table(sus: &Sustained) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "\nsustained: {:.0}s requested, {:.1}s measured, {} windows, {} access units available\n",
        sus.requested_s, sus.outcome.wall_s, sus.windows.len(), sus.max_aus
    ));
    if sus.exhausted_input {
        s.push_str("  ** the capture ran out before the requested time; the drift figures do not apply **\n");
    }
    s.push_str(&format!(
        "    {:>4} {:>7} {:>7} {:>7} {:>7} {:>7} {:>6} {:>6} {:>8} {:>6}\n",
        "t", "fps", "decode", "convert", "present", "drops", "busy", "wait", "rss_kb", "none"
    ));
    for w in &sus.windows {
        let m = |n: &str| w.means.iter().find(|(k, _)| k == n).and_then(|(_, v)| *v);
        s.push_str(&format!(
            "    {:>4.0} {:>7.1} {:>7} {:>7} {:>7} {:>7} {:>5.0}% {:>5.0}% {:>8} {:>6}\n",
            w.t_end_s,
            w.fps(),
            fmt(m("decode"), 2),
            fmt(m("convert"), 2),
            fmt(m("present"), 2),
            w.drops,
            w.busy * 100.0,
            w.waiting * 100.0,
            w.rss_kb.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            w.none_out,
        ));
    }
    s.push_str("\n  drift:\n");
    s.push_str(&format!(
        "    presented fps, first/mid/last tenth: {:.1} / {:.1} / {:.1}\n",
        sus.drift.fps_tenths[0], sus.drift.fps_tenths[1], sus.drift.fps_tenths[2]
    ));
    for (k, a, b) in &sus.drift.stage_first_last {
        s.push_str(&format!(
            "    {k:<10} first tenth {:>7} ms   last tenth {:>7} ms   ratio {}\n",
            fmt(*a, 3),
            fmt(*b, 3),
            match (a, b) {
                (Some(x), Some(y)) if *x > 0.0 => format!("{:.2}", y / x),
                _ => "-".into(),
            }
        ));
    }
    for (k, v) in &sus.drift.slopes {
        s.push_str(&format!("    slope {k:<10} {v:+.5} ms per second of wall clock\n"));
    }
    s.push_str(&format!(
        "    RSS first/peak/last: {} / {} / {} KiB, slope {:.0} KiB/min\n",
        sus.drift.rss_first_kb.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        sus.drift.rss_peak_kb.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        sus.drift.rss_last_kb.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        sus.drift.rss_slope_kb_per_min
    ));
    s.push_str(&format!(
        "    reader busy {:.0}% of wall (first tenth {:.0}%, last tenth {:.0}%), waiting in \
         read() {:.0}%\n",
        sus.drift.busy_mean * 100.0,
        sus.drift.busy_first * 100.0,
        sus.drift.busy_last * 100.0,
        sus.drift.waiting_mean * 100.0
    ));
    s.push_str(
        "    `busy` is dispatch over wall: the fraction of the run spent decoding, converting\n    \
         and handing over. `wait` is read() and is mostly blocking. A healthy client that is\n    \
         keeping up shows a high `wait` and a low `busy` - it has finished its work and is\n    \
         waiting for the sender, and no rearrangement of the client makes a frame arrive\n    \
         sooner.\n",
    );
    for f in &sus.drift.findings {
        s.push_str(&format!("    - {f}\n"));
    }
    s
}

/// The whole JSON document.
pub fn document(
    m: &Machine,
    invocation: &str,
    inputs: &[(String, String, usize, usize, usize, f64)],
    arms: &[Arm],
    sustained: Option<&Sustained>,
    trim: f64,
) -> J {
    J::obj(vec![
        ("schema", J::s(SCHEMA)),
        ("tool", J::s("mrsbench")),
        ("invocation", J::s(invocation)),
        ("generated_unix_ms", J::Int(super::machine::now_unix_ms() as i64)),
        ("machine", machine_json(m)),
        (
            "inputs",
            J::Arr(
                inputs
                    .iter()
                    .map(|(path, digest, aus, w, h, kbpau)| {
                        J::obj(vec![
                            ("path", J::s(path.clone())),
                            ("digest_fnv1a64", J::s(digest.clone())),
                            ("access_units", J::Int(*aus as i64)),
                            ("width", J::Int(*w as i64)),
                            ("height", J::Int(*h as i64)),
                            ("mean_kb_per_au", J::num(*kbpau)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "schema_notes",
            J::obj(vec![
                ("additive_only", J::Bool(true)),
                (
                    "stage_units",
                    J::s(
                        "every stage carries a `unit`: per-au, per-batch, per-frame or per-second. \
                         A per-batch stage is never folded into a per-frame total.",
                    ),
                ),
                (
                    "total",
                    J::s(
                        "`total` is the sum of per-frame and per-AU stage MEANS. It is not wall \
                         clock and it excludes the channel handoff, the reader thread's \
                         scheduling, and the blocking wait inside read(). Use the pipeline arm's \
                         fps for throughput.",
                    ),
                ),
                (
                    "null_vs_zero",
                    J::s("a null field means 'not measured'. Zero means measured, and zero."),
                ),
                (
                    "micro_vs_pipeline",
                    J::s(
                        "`mode` is micro or pipeline and they are not comparable: micro is a \
                         cache-hot loop over a RAM-resident stream with nothing dropped; pipeline \
                         is the client's own structure with frames arriving through a socket. \
                         Both historical openh264 numbers (1.37 ms decode, 5.42 ms with \
                         conversion) are micro numbers.",
                    ),
                ),
                ("outlier_trim", J::s("raw samples by default; no outlier removal")),
            ]),
        ),
        ("trim", J::num(trim)),
        ("arms", J::Arr(arms.iter().map(|a| a.to_json()).collect())),
        (
            "sustained",
            match sustained {
                Some(s) => s.to_json(),
                None => J::Null,
            },
        ),
    ])
}

pub fn machine_json(m: &Machine) -> J {
    J::obj(vec![
        ("hostname", J::s(&m.hostname)),
        ("os", J::s(&m.os_desc)),
        ("arch", J::s(&m.arch)),
        ("cpu", J::s(&m.cpu_brand)),
        ("logical_cores", J::Int(m.cores_logical as i64)),
        ("mem_bytes", J::opt_i(m.mem_bytes.map(|v| v as i64))),
        ("build_profile", J::s(&m.build_profile)),
        ("lto", J::Bool(m.lto)),
        ("debug_assertions", J::Bool(m.debug_assertions)),
        ("features", J::arr_s(&m.features)),
        ("git_commit", J::opt_s(m.git_commit.as_deref())),
        ("git_dirty", match m.git_dirty { Some(v) => J::Bool(v), None => J::Null }),
        ("load1m_at_end", J::opt(m.load1m_end)),
        ("load5m_at_end", J::opt(m.load5m_end)),
        ("host_was_overloaded", J::Bool(m.was_loaded())),
        (
            "host_was_overloaded_note",
            J::s(
                "true means the 1-minute load exceeded the logical core count while this was \
                 measured. The numbers are real but they are a loaded machine, and comparing them \
                 to a run on a quiet machine compares two different machines.",
            ),
        ),
        ("cpu_s", J::opt(m.cpu_s)),
        ("wall_s", J::opt(m.wall_s)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        let mut m = crate::bench::machine::collect(&["edge264"]);
        m.cpu_brand = "Test CPU".into();
        m.cores_logical = 8;
        m.load1m_end = Some(9.5);
        m
    }

    #[test]
    fn the_banner_names_the_machine_and_says_it_was_loaded() {
        // The one line that stops a host number reading as an appliance one.
        let b = machine_banner(&machine());
        assert!(b.contains("Test CPU"), "{b}");
        assert!(b.contains("8 cores"), "{b}");
        assert!(b.contains("load(1m) 9.50"), "{b}");
    }

    #[test]
    fn an_overloaded_host_is_marked_in_the_json_too() {
        let j = machine_json(&machine());
        let s = j.to_pretty();
        assert!(s.contains("\"host_was_overloaded\": true"), "{s}");
    }

    #[test]
    fn the_document_is_versioned_and_declares_itself_additive() {
        let d = document(&machine(), "mrsbench micro", &[], &[], None, 0.0);
        let s = d.to_pretty();
        assert!(s.contains("\"schema\": \"mrsbench/1\""), "{s}");
        assert!(s.contains("\"additive_only\": true"), "{s}");
        assert!(s.contains("micro_vs_pipeline"), "{s}");
    }

    #[test]
    fn micro_and_pipeline_caveats_are_distinct() {
        assert!(mode_caveat("micro").contains("MICRO-BENCHMARK"));
        assert!(mode_caveat("pipeline").contains("PIPELINE"));
        assert_ne!(mode_caveat("micro"), mode_caveat("pipeline"));
    }
}
