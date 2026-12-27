//! mrsbench - one speed benchmark for the whole client pipeline.
//!
//! The other benchmarks in this tree each answer one question: `decbench` for
//! the decoder, `fbbench` for the framebuffer, `e264check` for correctness,
//! `mrsperf` for the link. They are good and they are partial, and the numbers
//! that ended up in the history were taken across several of them at once -
//! which is how a micro-benchmark and a pipeline number came to be compared.
//!
//! So this one tool measures the whole path, from the record scan to the
//! blit, and is built around three commitments:
//!
//!   * **Stage decomposition.** read/scan, decode, convert, present, each with
//!     p50/p90/p95/p99 and its share of the frame. The "conversion is 71-74%
//!     of it" claim is a number here, not a comment.
//!   * **Micro and pipeline are different runs.** A cache-hot loop over a
//!     RAM-resident bitstream, and the client's own structure with frames
//!     arriving through a socket. They differ, and the tool says so in every
//!     table header and in every JSON record.
//!   * **No number without its conditions.** Iteration count, whether outliers
//!     were trimmed, the spread, a verdict, and the machine - in the table and
//!     in the JSON.
//!
//! # Usage
//!
//! ```
//! # stage decomposition, micro (RAM-resident, cache-hot, nothing dropped)
//! mrsbench micro /tmp/motion.mrsr --n 300 --repeat 3
//!
//! # the same bitstream through the client's read/scan/dispatch/present, at 30 fps
//! mrsbench pipeline /tmp/motion.mrsr --fps 30 --n 600
//!
//! # one thing at a time: resolution, then conversion threads, then the
//! # edge264 threading question, each repeated so the spread is visible
//! mrsbench sweep /tmp/motion.mrsr /tmp/motion-1024x576.mrsr --res 1366x768,1024x576 \
//!        --conv-threads 1,2,4,8 --e264-threads 0,2,4 --repeat 3
//!
//! # two minutes, to see what a short run cannot
//! mrsbench sustained /tmp/motion.mrsr --seconds 60 --fps 30
//!
//! # machine-readable, for diffing against next month
//! mrsbench micro /tmp/motion.mrsr --json out.json
//! ```
//!
//! # What it does not measure
//!
//! The appliance's link. There is no network path in this tool, by design: the
//! appliance's link is down, and a number that silently substituted loopback
//! for it would be the exact failure this tool was written to prevent. TCP
//! throughput over the USB link stays with `image/netbsd/mrsperf.c`, which is
//! the only thing that can measure it.
//!
//! The Mac's encoder. Every number here is the client's. `5c9b9ce`'s 31 fps
//! windowed / 2.1-3.5 fps fullscreen asymmetry is a server-side observation and
//! this tool cannot confirm or refute it.

#[path = "../bench/mod.rs"]
mod bench;

use std::path::PathBuf;
use std::time::Instant;

use bench::decode;
use bench::input;
use bench::machine;
use bench::pipeline::{Config, Transport};
use bench::present::PresentKind;
use bench::report;
use bench::stats;
use bench::sweep::{Arm, Input, Mode, Sweep};

const USAGE: &str = "\
mrsbench - one speed benchmark for the whole client pipeline

USAGE
  mrsbench <command> [options]

COMMANDS
  micro       RAM-resident bitstream, cache-hot, nothing dropped. The mode the
              historical '1.37 ms decode / 5.42 ms with conversion' numbers
              were taken in. Stage decomposition, micro-benchmark numbers only.
  pipeline    The client's own read/scan/dispatch/depth-1-channel/present
              structure, with frames arriving through a socket.
  sweep       One thing at a time: resolution, conversion thread count, and
              edge264's internal threading, each repeated so the spread
              between repeats is visible.
  sustained   A long paced run with per-second windows: drift, allocation
              growth, thermal decay, and whether the reader thread saturates.
  info        What this machine and this binary are, as JSON. Everything else
              stamps its output with this.
  gen         Re-encode a capture at another resolution, reproducibly.
  arm         One micro pass, printed as a single machine-readable line. Used by
              `sweep` to run an edge264 arm in a child process, because that
              library's internal threading aborts or hangs and must not be able
              to take the benchmark down with it.

INPUT
  <file>      An MRSR capture (capstream, or the decoder's MRS_DUMP) or an
              MRS1 live-wire capture. Detected from the first four bytes.
              Several files may be given; each is one point of the resolution
              axis. /tmp/motion.mrsr is the 30s 1366x768 real-motion capture
              the historical client numbers were taken from.

OPTIONS
  -n, --iters N          Access units or frames per pass        (default 300)
      --n N               Alias for --iters
      --warmup N         Access units to decode before timing   (default 30)
      --repeat N         Repeats per arm, for the between-run spread (default 3)
      --backend NAME     openh264 | edge264. Defaults to MRS_DECODER, and to
                         edge264 where it is compiled in - the same preference
                         order source::remote::make_decoder uses.
      --conv-threads L   Conversion row-split thread counts to sweep  (default 1)
      --convert K        simd | scalar. `simd` is the client's path: openh264's
                         write_rgba8 plus the R/B swap, one thread, no choice.
                         `scalar` is the row-split BT.601 the open question in
                         1e006aa is about: it writes BGRA in channel order with
                         no swap, and it splits across cores. Only a `scalar`
                         arm can answer a thread-count question.
      --e264-threads L   edge264 internal decoder thread counts to sweep (default 0)
      --res WxH,...      Resolution axis, for labelling and for the table
      --fps N            Arrival rate for pipeline and sustained        (default 30)
      --seconds N        Duration for sustained                       (default 30)
      --transport K      loopback | in-process, for pipeline  (default loopback)
      --sockbuf N        Loopback socket buffer in bytes, 0 for the OS default
      --dirty-pct N      Present only the top N% of rows                (default 0)
      --present K        mem | fb. fb is the real wsdisplay framebuffer and
                         needs /dev/ttyE0; it is never substituted silently.
      --trim F           Remove this fraction from each tail, e.g. 0.01.
                         OFF by default: the untrimmed p50/p95 are reported
                         alongside any trimmed figure either way.
      --json PATH        Write the JSON document here as well as to stdout
      --quiet            JSON only, no table

ENVIRONMENT (the client's own knobs, honoured so a run can be reproduced by
exporting them rather than by rebuilding)
  MRS_DECODER=openh264      force the openh264 backend
  MRS_FLUSH=none|auto|flush openh264 flush mode                    (default none)
  MRS_E264_THREADS=N        edge264's internal decode threads
  MRS_CONV_THREADS=N        conversion row-split threads
";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match try_main(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("mrsbench: {e}");
            std::process::exit(2);
        }
    }
}

fn try_main(argv: &[String]) -> Result<i32, String> {
    // Without this every `log::warn!` in the library - including the edge264
    // FFI self-check and the sustained run's warnings - is silently dropped,
    // and a diagnostic that appears not to work is indistinguishable from one
    // that was never wired up. That mistake is recorded in decbench's header.
    env_logger::builder()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .init();

    if argv.len() < 2 || argv[1] == "-h" || argv[1] == "--help" {
        println!("{USAGE}");
        return Ok(0);
    }
    let cmd = argv[1].clone();
    let mut o = Opts::parse(&argv[2..])?;

    if cmd == "info" {
        let feats: Vec<&str> = if decode::edge264_available() { vec!["edge264"] } else { vec![] };
        let m = machine::collect(&feats);
        let d = report::document(&m, &o.invocation, &[], &[], None, o.trim);
        print!("{}", d.to_pretty());
        return Ok(0);
    }
    o.require_files()?;

    let feats: Vec<&str> = if decode::edge264_available() { vec!["edge264"] } else { vec![] };
    let mut m = machine::collect(&feats);
    let t_all = Instant::now();
    bench::pipeline::set_dirty_pct(o.dirty_pct);

    let mut inputs: Vec<Input> = Vec::new();
    for f in &o.files {
        let cap = input::load(f)?;
        log::info!(
            "{}: {} access units, {} keyframes, {:.1} kB/au, digest {}",
            f.display(),
            cap.aus.len(),
            cap.keyframes(),
            cap.mean_kb(),
            cap.digest
        );
        inputs.push(Input::from_capture(cap));
    }
    if let Some(r) = o.res.first() {
        for inp in inputs.iter() {
            if inp.res != *r && o.files.len() == 1 {
                log::warn!(
                    "capture is {}x{} but --res says {}x{}; the capture's own geometry wins, \
                     because the frames carry it. The label will follow the capture.",
                    inp.res.0, inp.res.1, r.0, r.1
                );
            }
        }
    }

    let present_kind = o.present.unwrap_or(PresentKind::Mem);
    if present_kind == PresentKind::Fb {
        // Checked up front, so an appliance run that cannot open the device
        // fails before it has spent a minute measuring the other stages.
        bench::present::Present::open(PresentKind::Fb)?;
    }
    let present_caveat = present_kind.caveat(o.dirty_pct);
    let (backend, backend_note) = decode::resolve_backend(o.backend.as_deref());
    if !backend_note.is_empty() {
        log::warn!("{backend_note}");
    }

    let mode = match cmd.as_str() {
        "micro" | "sweep" => Mode::Micro,
        "pipeline" | "sustained" => Mode::Pipeline,
        "gen" => {
            return gen(&mut o, &mut m);
        }
        "arm" => {
            return arm(&mut o, &mut m);
        }
        other => return Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };

    let input_meta: Vec<(String, String, usize, usize, usize, f64)> = inputs
        .iter()
        .map(|i| (i.path.clone(), i.capture.digest.clone(), i.capture.aus.len(), i.res.0, i.res.1, i.capture.mean_kb()))
        .collect();

    let mut sustained: Option<bench::sustained::Sustained> = None;
    let arms: Vec<Arm> = match cmd.as_str() {
        "micro" | "pipeline" => {
            // A single command still repeats, so the between-run spread is on
            // the record even without a sweep. Repeating an arm is the only
            // way the 5.06-vs-23.86 failure of `1e006aa` could have been
            // caught, and it costs seconds.
            let repeats = o.repeat.max(1);
            let mut arms = Vec::new();
            for inp in &inputs {
                let conv = o.conv_threads.first().copied().unwrap_or_else(|| decode::conversion_threads(None));
                let mut totals: Vec<f64> = Vec::new();
                let mut last: Option<bench::sweep::Pass> = None;
                for r in 0..repeats {
                    let p = one_pass(mode, &inp.capture, &backend, &backend_note, &o, conv)?;
                    totals.push(p.rec.total().mean());
                    if r + 1 < repeats {
                        log::info!("  repeat {}/{} of {}", r + 1, repeats, mode.as_str());
                    }
                    last = Some(p);
                }
                let between = stats::between(totals);
                let p = last.expect("at least one pass");
                let mut arm = bench::sweep::to_arm(
                    &format!("{}-{}-{}x{}", mode.as_str(), backend, inp.res.0, inp.res.1),
                    "single",
                    mode,
                    &backend,
                    inp.res.0,
                    inp.res.1,
                    decode::e264_decoder_threads(),
                    conv,
                    p,
                    o.trim,
                    between,
                    m.load1m_end,
                    m.cores_logical,
                );
                if !backend_note.is_empty() {
                    arm.notes.push(backend_note.clone());
                }
                arms.push(arm);
            }
            arms
        }
        "sweep" => {
            let mut sw = Sweep {
                inputs,
                mode,
                backend: backend.clone(),
                backend_note: backend_note.clone(),
                conv_threads: if o.conv_threads.is_empty() {
                    vec![decode::conversion_threads(None)]
                } else {
                    o.conv_threads.clone()
                },
                e264_decode_threads: if o.e264_threads.is_empty() {
                    vec![decode::e264_decoder_threads()]
                } else {
                    o.e264_threads.clone()
                },
                iters: o.iters,
                warmup: o.warmup,
                repeats: o.repeat,
                // Generous: a healthy arm at 1366x768 takes a couple of seconds, and a
                // configuration that hangs must be caught rather than waited on
                // forever. 10 minutes is far past any legitimate arm.
                child_timeout: std::time::Duration::from_secs(600),
                trim: o.trim,
                dirty_pct: o.dirty_pct,
                present: present_kind,
                convert: o.convert,
                feed_fps: o.fps,
                transport: o.transport.unwrap_or(Transport::Loopback),
                sockbuf: o.sockbuf,
                machine: machine::collect(&feats),
            };
            sw.execute()
        }
        "sustained" => {
            let cfg = Config {
                transport: o.transport.unwrap_or(Transport::Loopback),
                feed_fps: o.fps,
                iters: o.iters.max(1),
                warmup: o.warmup,
                dirty_pct: o.dirty_pct,
                conv_threads: o.conv_threads.first().copied(),
                e264_decode_threads: decode::e264_decoder_threads(),
                backend: backend.clone(),
                backend_note: backend_note.clone(),
                sockbuf: o.sockbuf,
            };
            sustained = Some(bench::sustained::run(&inputs[0].capture, &cfg, o.seconds)?);
            Vec::new()
        }
        _ => unreachable!("command checked above"),
    };

    m.finish(t_all.elapsed().as_secs_f64());
    let doc = report::document(&m, &o.invocation, &input_meta, &arms, sustained.as_ref(), o.trim);

    if !o.quiet {
        println!("\n{}", report::machine_banner(&m));
        println!("\n  command   : {cmd}");
        println!("  mode      : {}\n  {}", mode.as_str(), report::mode_caveat(mode.as_str()));
        println!("  present   : {present_caveat}");
        println!("  convert   : {}", o.convert.as_str());
        if !backend_note.is_empty() {
            println!("  backend   : {backend}  ({backend_note})");
        } else {
            println!("  backend   : {backend}");
        }
        println!(
            "  input     : {}",
            input_meta.iter().map(|(p, ..)| p.clone()).collect::<Vec<_>>().join(", ")
        );
        println!("  iterations: {} per arm, {} repeats, {} warmup", o.iters, o.repeat, o.warmup);
        println!("  trimming  : {}", if o.trim > 0.0 {
            format!("{:.1}% from each tail - the untrimmed p50/p95 are in the JSON alongside", o.trim * 100.0)
        } else {
            "none - raw samples".to_string()
        });
        println!("{}", report::sweep_table(&arms));
        for a in &arms {
            print!("{}", report::stage_table(a));
        }
        if let Some(s) = &sustained {
            print!("{}", report::sustained_table(s));
        }
        println!(
            "\n  A host number is not an appliance number. The pipeline transport is loopback, so\n  nothing here measures the appliance's link, its framebuffer, or its CPU.\n"
        );
    }

    if let Some(p) = &o.json {
        std::fs::write(p, doc.to_pretty()).map_err(|e| format!("write {}: {e}", p.display()))?;
        if !o.quiet {
            println!("  JSON      : {}", p.display());
        }
    } else if o.quiet {
        print!("{}", doc.to_pretty());
    } else {
        // Always available, never on by default: a table that cannot be
        // diffed is the thing this tool was built to replace.
        println!("  (add --json PATH for the machine-readable form, schema {})", report::SCHEMA);
    }
    Ok(0)
}

/// `mrsbench arm <file.mrsr> --backend edge264 --e264-threads N ...`
///
/// One pass, and one `MRSBENCH-ARM` line on stdout for the parent `sweep` to
/// read. Deliberately thin: it exists so a configuration that kills the process
/// can be measured *as* a configuration that kills the process.
fn arm(o: &mut Opts, m: &machine::Machine) -> Result<i32, String> {
    let cap = input::load(&o.files[0])?;
    let (backend, backend_note) = decode::resolve_backend(o.backend.as_deref());
    let conv = o.conv_threads.first().copied().unwrap_or_else(|| decode::conversion_threads(None));
    let p = bench::sweep::pass_micro(
        &cap,
        &backend,
        o.iters,
        o.warmup,
        o.trim,
        o.dirty_pct,
        o.convert,
        conv,
    );
    let spread = stats::summarise(&p.rec.frame_total().0);
    let verdict = stats::verdict(&spread, None, m.load1m_end, m.cores_logical);
    bench::sweep::print_summary(&p, &p.rec, input::res_or_default(&cap), &verdict);
    if !backend_note.is_empty() {
        log::warn!("{backend_note}");
    }
    Ok(0)
}

/// `mrsbench gen <src.mrsr> --res WxH [--bitrate K] [--fps N] [--frames N] [--out PATH]`
///
/// Data preparation, not measurement: nothing in the timing path depends on
/// ffmpeg, and the derived file is stamped `synthetic: true` in a sidecar
/// recording the exact command that made it.
fn gen(o: &mut Opts, m: &machine::Machine) -> Result<i32, String> {
    let src = o.files[0].clone();
    let res = o.res.first().copied().ok_or("gen needs --res WxH")?;
    let out = o
        .out
        .clone()
        .unwrap_or_else(|| {
            let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            o.files
                .get(1)
                .cloned()
                .unwrap_or_else(|| std::path::PathBuf::from(format!("{stem}-{}x{}.mrsr", res.0, res.1)))
        });
    let d = bench::gen::rescale(&src, &out, res.0, res.1, o.bitrate_kbps, o.fps, o.frames)?;
    println!("{}", d.to_json().to_pretty());
    if let Some(p) = &o.json {
        std::fs::write(p, d.to_json().to_pretty()).map_err(|e| format!("write {}: {e}", p.display()))?;
    }
    let _ = m;
    Ok(0)
}

// ─── options ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
struct Opts {
    // The conversion mode has a non-zero default, so Default cannot be derived
    // and the other defaults are spelled out in `parse`.
    files: Vec<PathBuf>,
    iters: usize,
    warmup: usize,
    repeat: usize,
    backend: Option<String>,
    conv_threads: Vec<usize>,
    e264_threads: Vec<i32>,
    res: Vec<(usize, usize)>,
    fps: u32,
    seconds: f64,
    transport: Option<Transport>,
    sockbuf: usize,
    dirty_pct: usize,
    present: Option<PresentKind>,
    trim: f64,
    json: Option<PathBuf>,
    quiet: bool,
    invocation: String,
    convert: decode::ConvertMode,
    /// `gen` only.
    bitrate_kbps: u32,
    frames: Option<usize>,
    out: Option<PathBuf>,
}

impl Opts {
    fn parse(a: &[String]) -> Result<Opts, String> {
        let mut o = Opts {
            iters: 300,
            warmup: 30,
            repeat: 3,
            fps: 30,
            seconds: 30.0,
            bitrate_kbps: 4000,
            convert: decode::ConvertMode::Simd,
            files: Vec::new(),
            backend: None,
            conv_threads: Vec::new(),
            e264_threads: Vec::new(),
            res: Vec::new(),
            transport: None,
            present: None,
            json: None,
            out: None,
            frames: None,
            quiet: false,
            invocation: String::new(),
            trim: 0.0,
            dirty_pct: 0,
            sockbuf: 0,
        };
        let mut i = 0usize;
        // A missing or malformed option is an error, not a panic: a panic here
        // prints a backtrace note and the usage, and the backtrace note reads
        // like a crash rather than a typo.
        let need = |i: usize, what: &str| -> Result<String, String> {
            a.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("{what} needs a value\n\n{USAGE}"))
        };
        while i < a.len() {
            let s = a[i].as_str();
            let mut took = false;
            let mut val = |what: &str| -> Result<String, String> {
                let v = need(i, what)?;
                took = true;
                Ok(v)
            };
            match s {
                "-n" | "--n" | "--iters" => o.iters = parse_num(&val(s)?, s)?,
                "--warmup" => o.warmup = parse_num(&val(s)?, s)?,
                "--repeat" => o.repeat = parse_num(&val(s)?, s)?,
                "--backend" => o.backend = Some(val(s)?),
                "--conv-threads" => o.conv_threads = parse_list(&val(s)?),
                "--convert" => {
                    o.convert = match val(s)?.as_str() {
                        "simd" => decode::ConvertMode::Simd,
                        "scalar" => decode::ConvertMode::Scalar,
                        other => {
                            return Err(format!("--convert wants simd or scalar, got {other:?}"))
                        }
                    }
                }
                "--e264-threads" => o.e264_threads = parse_list(&val(s)?),
                "--res" => {
                    for r in val(s)?.split(',').filter(|x| !x.is_empty()) {
                        let (w, h) = r
                            .split_once(['x', 'X'])
                            .ok_or_else(|| format!("--res wants WxH, got {r:?}"))?;
                        o.res.push((
                            w.trim()
                                .parse()
                                .map_err(|_| format!("--res: {r:?} has a non-numeric width"))?,
                            h.trim()
                                .parse()
                                .map_err(|_| format!("--res: {r:?} has a non-numeric height"))?,
                        ));
                    }
                }
                "--fps" => o.fps = parse_num(&val(s)?, s)?,
                "--seconds" => o.seconds = parse_num(&val(s)?, s)?,
                "--frames" => o.frames = Some(parse_num(&val(s)?, s)?),
                "--bitrate" => o.bitrate_kbps = parse_num(&val(s)?, s)?,
                "--out" => o.out = Some(PathBuf::from(val(s)?)),
                "--transport" => {
                    o.transport = Some(match val(s)?.as_str() {
                        "loopback" => Transport::Loopback,
                        "in-process" => Transport::InProcess,
                        other => return Err(format!("--transport wants loopback or in-process, got {other:?}")),
                    })
                }
                "--sockbuf" => o.sockbuf = parse_num(&val(s)?, s)?,
                "--dirty-pct" => o.dirty_pct = parse_num(&val(s)?, s)?,
                "--present" => {
                    o.present = Some(match val(s)?.as_str() {
                        "mem" => PresentKind::Mem,
                        "fb" => PresentKind::Fb,
                        other => return Err(format!("--present wants mem or fb, got {other:?}")),
                    })
                }
                "--trim" => o.trim = parse_num(&val(s)?, s)?,
                "--json" => o.json = Some(PathBuf::from(val(s)?)),
                "--quiet" => o.quiet = true,
                _ if s.starts_with('-') => return Err(format!("unknown option {s:?}\n\n{USAGE}")),
                _ => o.files.push(PathBuf::from(s)),
            }
            // Two for an option that took a value, one otherwise. Getting this
            // wrong makes the *value* into the next positional, so
            // `--n 200 file.mrsr` tries to read a file called "200" - which is
            // a confusing way to learn about an off-by-one.
            i += if took { 2 } else { 1 };
        }
        Ok(o)
    }

    fn require_files(&self) -> Result<(), String> {
        if self.files.is_empty() {
            return Err(format!("no capture given.\n\n{USAGE}"));
        }
        Ok(())
    }
}

/// One pass of a single-arm command, in either mode.
fn one_pass(
    mode: Mode,
    cap: &bench::input::Capture,
    backend: &str,
    backend_note: &str,
    o: &Opts,
    conv: usize,
) -> Result<bench::sweep::Pass, String> {
    if mode == Mode::Micro {
        Ok(bench::sweep::pass_micro(
            cap,
            backend,
            o.iters,
            o.warmup,
            o.trim,
            o.dirty_pct,
            o.convert,
            conv,
        ))
    } else {
        let cfg = Config {
            transport: o.transport.unwrap_or(Transport::Loopback),
            feed_fps: o.fps,
            iters: o.iters,
            warmup: o.warmup,
            dirty_pct: o.dirty_pct,
            conv_threads: Some(conv),
            e264_decode_threads: decode::e264_decoder_threads(),
            backend: backend.to_string(),
            backend_note: backend_note.to_string(),
            sockbuf: o.sockbuf,
        };
        bench::sweep::pass_pipeline(cap, &cfg)
    }
}

fn parse_num<T: std::str::FromStr>(v: &str, what: &str) -> Result<T, String> {
    v.trim()
        .parse()
        .map_err(|_| format!("{what}: {v:?} is not a number"))
}

fn parse_list<T: std::str::FromStr>(s: &str) -> Vec<T> {
    s.split(',').filter(|x| !x.trim().is_empty()).filter_map(|x| x.trim().parse().ok()).collect()
}

// ─── commands ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Opts {
        Opts::parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).expect("options parse")
    }

    #[test]
    fn defaults_match_the_documented_ones() {
        let o = args(&[]);
        assert_eq!(o.iters, 300);
        assert_eq!(o.repeat, 3);
        assert_eq!(o.fps, 30);
        assert_eq!(o.seconds, 30.0);
        assert_eq!(o.trim, 0.0, "trimming must be off unless asked for");
        assert!(o.conv_threads.is_empty());
    }

    #[test]
    fn a_resolution_list_parses() {
        let o = args(&["--res", "1366x768,1024x576"]);
        assert_eq!(o.res, vec![(1366, 768), (1024, 576)]);
    }

    #[test]
    fn bare_arguments_are_captures_and_flags_are_not() {
        let o = args(&["/tmp/a.mrsr", "--n", "50", "/tmp/b.mrsr"]);
        assert_eq!(o.files.len(), 2);
        assert_eq!(o.iters, 50);
    }

    /// A typo has to be an error with a name in it, not a panic with a
    /// backtrace note: the note reads like a crash, and the real problem - a
    /// mistyped flag silently defaulting to 300 iterations - would be missed.
    #[test]
    fn a_bad_option_is_an_error_naming_the_option() {
        let e = Opts::parse(&["--nope".to_string()]).unwrap_err();
        assert!(e.contains("--nope"), "{e}");
        let e = Opts::parse(&["--iters".to_string()]).unwrap_err();
        assert!(e.contains("--iters needs a value"), "{e}");
        let e = Opts::parse(&["--fps".to_string(), "fast".to_string()]).unwrap_err();
        assert!(e.contains("--fps") && e.contains("not a number"), "{e}");
        let e = Opts::parse(&["--res".to_string(), "big".to_string()]).unwrap_err();
        assert!(e.contains("WxH"), "{e}");
    }

    #[test]
    fn the_n_alias_works_because_the_documented_examples_use_it() {
        assert_eq!(args(&["--n", "50"]).iters, 50);
        assert_eq!(args(&["-n", "50"]).iters, 50);
        assert_eq!(args(&["--iters", "50"]).iters, 50);
    }

    /// The value of an option must not become the next positional argument.
    /// `--n 200 f.mrsr` has to read f.mrsr, and the bug this guards against
    /// tried to open a capture called "200".
    #[test]
    fn an_options_value_is_not_also_a_capture() {
        let o = args(&["--n", "200", "/tmp/motion.mrsr", "--repeat", "2"]);
        assert_eq!(o.iters, 200);
        assert_eq!(o.repeat, 2);
        assert_eq!(o.files.len(), 1);
        assert_eq!(o.files[0], PathBuf::from("/tmp/motion.mrsr"));
    }

    #[test]
    fn captures_before_and_after_options_are_both_found() {
        let o = args(&["/tmp/a.mrsr", "--warmup", "5", "/tmp/b.mrsr"]);
        assert_eq!(o.warmup, 5);
        assert_eq!(o.files, vec![PathBuf::from("/tmp/a.mrsr"), PathBuf::from("/tmp/b.mrsr")]);
    }

    #[test]
    fn a_thin_thread_list_is_parsed_as_a_list() {
        assert_eq!(args(&["--conv-threads", "1,2,4,8"]).conv_threads, vec![1, 2, 4, 8]);
        assert_eq!(args(&["--e264-threads", "0,2,4"]).e264_threads, vec![0, 2, 4]);
        // A stray comma or a non-number is dropped rather than becoming zero
        // threads, which would silently measure a different configuration.
        assert_eq!(args(&["--conv-threads", "1,,x,4"]).conv_threads, vec![1, 4]);
    }

    #[test]
    fn running_with_no_capture_says_so_instead_of_benchmarking_nothing() {
        let o = args(&[]);
        assert!(o.require_files().unwrap_err().contains("no capture given"));
    }
}
