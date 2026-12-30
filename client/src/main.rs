#![cfg_attr(not(test), allow(dead_code))]

//! macRemoteScreen client ("mrsd"): a minimal remote-display receiver.
//!
//! Discovers a server (mDNS) or connects to `--server`, decodes its H.264 stream, and
//! renders fullscreen to the best available display. View-only.
//!
//! Run locally without a Mac:
//!     cargo run -p mrs-client -- --display null --source test   # prints frames
//!     cargo run -p mrs-client -- --display sdl --source test     # shows a window

use std::sync::Arc;

mod atomic64;
mod audio;
mod bonjour;
mod camera;
mod bootmark;
mod decoder;
mod timing;
mod discovery;
mod cpu;
mod display;
mod setup;
mod source;
mod pointer;
mod ui;
mod volume;
mod kbdlight;
mod watchdog;
mod input;
mod lid;
mod cpufreq;

use crate::display::Display;
use crate::source::Source;

#[allow(unused)]
pub mod display_fb_re_export {
    #[cfg(target_os = "netbsd")]
    pub use crate::display::fb;
    pub use crate::display::null;
    #[cfg(feature = "sdl")]
    pub use crate::display::sdl;
}

/// When the overlay is drawn.
///
/// The default is `Toggle`: nothing on screen, and CapsLock brings it up. It
/// used to be always-on, which meant the thing built to be looked at during a
/// stall was also the thing covering the screen during normal use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HudMode {
    /// Hidden until CapsLock. The default.
    Toggle,
    /// Always drawn. The escape hatch, and the reason it exists: the hotkey
    /// needs a keyboard that answers `GET_REPORT`, and the one on the appliance
    /// does not - so `--hud on` is how you get the overlay on a box whose
    /// CapsLock state cannot be read.
    On,
    /// Never drawn, and no sampler thread at all - the plain heartbeat path.
    Off,
}

impl HudMode {
    fn parse(v: &str) -> Option<Self> {
        match v.to_ascii_lowercase().as_str() {
            "off" | "0" | "no" | "false" | "none" => Some(HudMode::Off),
            "on" | "1" | "yes" | "true" => Some(HudMode::On),
            "toggle" | "caps" | "capslock" => Some(HudMode::Toggle),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            HudMode::Toggle => "toggle (CapsLock)",
            HudMode::On => "on",
            HudMode::Off => "off",
        }
    }
}

pub struct Opts {
    pub server: Option<String>,
    pub display: String,
    pub source: String,
    pub width: usize,
    pub height: usize,
    pub fps: u64,
    pub max_frames: u64,
    /// Decode a captured bitstream through the *production* decoder path and
    /// discard the result. Diagnostic, not a display mode.
    pub decode_file: Option<String>,
    pub display_delay: u64,
    /// Draw the on-screen performance HUD. See `print_help`.
    pub hud: HudMode,
    /// Initial software brightness of the streamed image, 0.0-2.0. Sent to the
    /// server over the wire and re-sent on every (re)connect. See `print_help`.
    pub brightness: Option<f64>,
    /// Initial panel backlight, 0-100. This machine's own LCD, not the picture.
    pub panel_brightness: Option<u32>,
    /// Listen for a pushed stream on this port instead of pulling from a
    /// server. With this set the appliance also advertises itself as a remote
    /// display, which is what lets the Mac offer it as a virtual screen.
    pub serve: Option<u16>,
}

/// How often the HUD sampler takes a set of counters. 2Hz: fast enough that a
/// stall is obvious, slow enough that the sampling is nowhere near the frame
/// rate it is reporting. The HUD redraws at most this often even if a counter
/// changes on every frame.
///
/// This is the sampler's tick, not every metric's rate: each metric in
/// `display::metrics` declares its own, and the expensive ones are far slower
/// than this. See the table in that module.
const HUD_SAMPLE_MS: u64 = 500;

/// How often `envstat` is forked to read the battery and the CPU temperature.
///
/// 5s, not the sampler's 500ms. `envstat` is a `fork`+`exec` of a separate
/// binary costing 2.6 ms measured on the appliance - 230x a `sysctlbyname` -
/// so at 2 Hz it would spend 0.5% of a core spawning processes to read a
/// battery that changes over minutes. At 0.2 Hz it is 0.05%, and nothing
/// looking at the display can tell the difference.
const ENVSTAT_MS: u64 = 5000;

/// Ceiling on HUD redraws, independent of the sampler. Exists so a counter that
/// changes every frame cannot turn the overlay into a repaint at 30Hz.
const HUD_MIN_REDRAW_MS: u64 = if cfg!(target_arch = "powerpc") { 1000 } else { 250 }; // 30 ms each on a G4

/// The heartbeat still reports every ten seconds; it just sums this many sample
/// windows when the HUD is doing the sampling.
const HEARTBEAT_SECS: u64 = 10;

impl Default for Opts {
    fn default() -> Self {
        Opts {
            server: std::env::var("MRS_SERVER").ok(),
            display: "auto".into(),
            source: "auto".into(),
            width: 1920,
            height: 1080,
            fps: 30,
            max_frames: u64::MAX,
            decode_file: None,
            serve: std::env::var("MRS_SERVE").ok().and_then(|v| v.parse().ok()),
            display_delay: 0,
            // Toggled, not always on. The overlay covers a corner of the
            // screen, and the screen is the product; it should be there when
            // something is wrong and not otherwise. CapsLock is a lock key, so
            // its LED is a level that holds between presses, which is what makes
            // it usable as a toggle at all - see `display::hotkey` for why that
            // is not the same as reading the key.
            //
            // It starts *hidden* even when the hotkey is unavailable, because a
            // toggle nobody can reach is not a reason to cover the screen. Use
            // `--hud on` on a machine whose keyboard cannot be read.
            hud: std::env::var("MRS_HUD")
                .ok()
                .and_then(|v| HudMode::parse(&v))
                .unwrap_or(HudMode::Toggle),
            brightness: std::env::var("MRS_BRIGHTNESS").ok().and_then(|v| v.parse().ok()),
            panel_brightness: std::env::var("MRS_PANEL_BRIGHTNESS")
                .ok()
                .and_then(|v| v.parse().ok()),
        }
    }
}

fn parse_args() -> Opts {
    let mut o = Opts::default();
    let mut a = std::env::args().skip(1).peekable();
    while let Some(arg) = a.next() {
        match arg.as_str() {
            "--server" => o.server = a.next(),
            "--display" => o.display = a.next().unwrap_or_default(),
            "--source" => o.source = a.next().unwrap_or_default(),
            "--width" => o.width = a.next().and_then(|s| s.parse().ok()).unwrap_or(o.width),
            "--height" => o.height = a.next().and_then(|s| s.parse().ok()).unwrap_or(o.height),
            "--fps" => o.fps = a.next().and_then(|s| s.parse().ok()).unwrap_or(o.fps),
            "--serve" => {
                o.serve = a.next().and_then(|s| s.parse().ok());
            }
            "--display-delay" => {
                o.display_delay = a
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(o.display_delay)
            }
            "--decode-file" => {
                o.decode_file = a.next();
            }
            "--hud" => {
                // `--hud` on its own means "always on"; `--hud toggle` is the
                // CapsLock default; `--hud off` disables it. Only consume the
                // next argument if it is a value and not the next flag, so
                // `--hud --display fb` still works. Anything unrecognised keeps
                // the default rather than guessing.
                match a.peek() {
                    Some(v) if !v.starts_with('-') => {
                        let v = a.next().unwrap_or_default();
                        match HudMode::parse(&v) {
                            Some(m) => o.hud = m,
                            None => {
                                eprintln!("unknown --hud value {v:?}; keeping {}", o.hud.label())
                            }
                        }
                    }
                    _ => o.hud = HudMode::On,
                }
            }
            "--brightness" => {
                match a.next().and_then(|v| v.parse::<f64>().ok()) {
                    Some(v) => o.brightness = Some(v),
                    None => eprintln!("--brightness needs a number, 0.0-1.0"),
                }
            }
            "--panel-brightness" => {
                match a.next().and_then(|v| v.parse::<u32>().ok()) {
                    Some(v) => o.panel_brightness = Some(v),
                    None => eprintln!("--panel-brightness needs a number, 0-100"),
                }
            }
            "--frames" => {
                o.max_frames = a
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(o.max_frames)
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            _ => eprintln!("unknown arg: {arg}"),
        }
    }
    o
}

fn print_help() {
    println!(
        "mrsd — macRemoteScreen client
  --serve PORT           listen for a pushed stream instead of pulling, and
                         advertise as a remote display (virtual screen)
  --server HOST:PORT     connect directly (skips mDNS)
  --source <auto|test>   test = local synthetic feed (dev)
  --display <auto|fb|sdl|null|off>
  --width N --height N --fps N --frames N
  --display-delay N      keep text console visible N seconds before graphics
  --brightness F         software brightness of the streamed image, 0.0-2.0.
                         Dims the PICTURE on the server, not any backlight:
                         the display being streamed is a virtual one and has
                         no backlight to move. Sent over the control channel
                         and re-sent on every (re)connect, so a server
                         restart cannot silently undo it. (MRS_BRIGHTNESS)
  --panel-brightness N   this machine's own LCD backlight, 0-100. A real
                         backlight, reached through ACPI video (or the GPU's
                         PWM on a 945GM MacBook); changes how much light the
                         panel emits rather than what is on it. Snaps to the
                         nearest of the panel's ~16 steps where ACPI has them.
                         Needs root, which mrsd already has here.
                         (MRS_PANEL_BRIGHTNESS)
  --hud [on|off|toggle]  on-screen performance overlay, top-left corner
                         (default: toggle - hidden until CapsLock; MRS_HUD
                         takes the same values). Sampled at 2Hz, redrawn only
                         when a value changes. Expensive sources have their own
                         slower rates: battery and CPU temperature 0.2Hz, CPU
                         1Hz, this process's memory 0.5Hz. --hud on forces it
                         on, for a machine whose CapsLock LED cannot be read
                         over uhid(4) - which, on this appliance, is every
                         keyboard tried so far."
    );
}

/// Exit status when another client already owns the display.
const EXIT_ALREADY_RUNNING: i32 = 3;

/// Held in `main` for the lifetime of the process, so the claim covers every
/// presented frame. See `display::single_instance`.
static mut DISPLAY_CLAIM: Option<display::single_instance::DisplayLock> = None;

fn claim_display(kind: &str) -> Result<(), String> {
    // Only the framebuffer needs a claim. `null`, `off` and `sdl` write to
    // process-private memory or a window server that arbitrates, so two of
    // them are merely wasteful rather than mutually destructive.
    if kind != "fb" {
        return Ok(());
    }
    match display::single_instance::acquire_default() {
        Ok(lock) => {
            let p = lock.path().display().to_string();
            unsafe { DISPLAY_CLAIM = Some(lock) };
            log::info!("[MRS 13] display claimed: {p}");
            Ok(())
        }
        Err(e) => {
            // A lock file that cannot be created is a warning, not a failure:
            // refusing to stream over a missing /var/run would be worse than
            // running without the guarantee. A lock that is genuinely *held* is
            // fatal, and the message says which pid to stop.
            if e.contains("continuing without a uniqueness guarantee") {
                log::warn!("[MRS 13] {e}");
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

fn build_display(kind: &str) -> Result<Box<dyn Display>, String> {
    match kind {
        "null" => Ok(Box::new(display::null::NullDisplay::new())),
        "off" => Ok(Box::new(display::null::NullDisplay::new())),
        #[cfg(target_os = "netbsd")]
        "fb" => Ok(Box::new(
            display::fb::FramebufferDisplay::open(display::fb::default_path())
                .map_err(|e| e.to_string())?,
        )),
        #[cfg(not(target_os = "netbsd"))]
        "fb" => Err("framebuffer display is only available on Linux/NetBSD".into()),
        d if d.starts_with("snapshot:") => {
            let path = &d["snapshot:".len()..];
            let size = std::env::var("MRS_SNAPSHOT_SIZE")
                .ok()
                .and_then(|v| v.split_once('x').map(|(w, h)| (w.parse().ok(), h.parse().ok())))
                .and_then(|(w, h)| Some((w?, h?)))
                .unwrap_or((1366, 768));
            Ok(Box::new(display::snapshot::SnapshotDisplay::new(path, size)))
        }
        "sdl" | "auto" => {
            #[cfg(feature = "sdl")]
            {
                Ok(Box::new(
                    display::sdl::SdlDisplay::new().map_err(|e| format!("sdl: {e}"))?,
                ))
            }
            #[cfg(not(feature = "sdl"))]
            {
                eprintln!("sdl backend not compiled in; using null");
                Ok(Box::new(display::null::NullDisplay::new()))
            }
        }
        other => Err(format!("unknown display: {other}")),
    }
}

/// The port an appliance listens on when it waits to be pushed to.
const DEFAULT_PORT: u16 = 4920;

fn build_source(
    o: &Opts,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> Result<Box<dyn Source>, String> {
    let w = o.width;
    let h = o.height;
    match o.source.as_str() {
        "test" => Ok(Box::new(source::test_pattern::TestPatternSource::new(
            w, h, o.fps, 30,
        ))),
        "remote" | "auto" => {
            // Default: wait to be pushed to. The Mac app lists the appliances it finds on the
            // network and turns each one on; the appliance advertises itself and listens.
            // A configured server (--server / MRS_SERVER) switches to the older direction,
            // where the appliance dials the Mac's broadcast server.
            let serve = o.serve.or(if o.server.is_none() { Some(DEFAULT_PORT) } else { None });
            if let Some(port) = serve {
                return source::remote::AcceptSource::new(port, w, h, o.fps as u32, stop)
                    .map(|src| Box::new(src) as Box<dyn Source>)
                    .map_err(|e| e.to_string());
            }
            // Resolved before every attempt, so a server that changed address
            // (or was not up yet) is found without restarting the client.
            let fixed = o.server.clone();
            Ok(Box::new(source::remote::RemoteSource::with_resolver(
                Box::new(move || server_for(&fixed)),
                w,
                h,
                stop,
            )))
        }
        other => Err(format!("unknown source: {other}")),
    }
}

fn server_for(fixed: &Option<String>) -> Result<String, String> {
    if let Some(s) = fixed.clone() {
        log::info!("[MRS 11] using configured server {s}");
        return Ok(s);
    }
    log::info!("[MRS 11] browsing Bonjour for _macremote._tcp");
    let ep = discovery::browse("_macremote", std::time::Duration::from_secs(5))
        .map_err(|e| format!("discovery failed ({e}); use --server HOST:PORT"))?;
    let server = format!("{}:{}", ep.host, ep.port);
    log::info!("[MRS 12] Bonjour resolved {} as {server}", ep.instance);
    Ok(server)
}

// ---------------------------------------------------------------------------
// Panel backlight
// ---------------------------------------------------------------------------
//
// The appliance's own LCD, which is a *different control* from the
// image brightness above and is deliberately kept separate. See the long note
// at the top of `source::remote.rs` for why they are not alternatives; the
// short version is that one dims the pixels the server sends and this one dims
// the light the panel emits.
//
// This is the in-process equivalent of `mrsbright` (client/src/bin/mrsbright.rs)
// and reaches the same sysctl on the Air. It does not shell out to it, for one concrete
// reason: the client already runs as root here, so spawning a helper to do a
// privileged write it is already privileged enough to do itself would add a
// process and a PATH dependency to a keypress. `mrsbright` stays the standalone
// diagnostic; this is the part the running client needs.
//
// The sysctl on the MacBook Air is `hw.acpi.acpiout1.brightness`: acpiout1 is DD02, the
// internal eDP panel. Its whole ACPI mechanism - _BCL/_BCM/_BQC and the Intel DCP BCLP
// register behind them - is documented at length in mrsbright.rs and is not repeated here.
//
// The 2006 MacBook (1,1; 945GM) has no ACPI video backlight at all: its LCD output has
// no _BCL/_BCM, and the SMI ports Linux's apple_bl uses (0xb2/0xb3) read back 0 there.
// What does work is the GPU's own backlight PWM, BLC_PWM_CTL in the i915 register BAR,
// the way Linux's i915 drives gen3 panels. So the backend is picked once: the first
// `hw.acpi.acpioutN.brightness` that exists, else a gen3 Intel GPU's PWM, else none.

#[cfg(target_os = "netbsd")]
mod panel {
    use std::ffi::CString;
    use std::sync::OnceLock;

    extern "C" {
        fn sysctlbyname(
            name: *const std::os::raw::c_char,
            oldp: *mut std::os::raw::c_void,
            oldlenp: *mut usize,
            newp: *const std::os::raw::c_void,
            newlen: usize,
        ) -> i32;
    }

    /// Why a brightness call could not be completed.
    ///
    /// `Unsupported` is separated from `Failed` because they mean different
    /// things to a user and only one of them is worth acting on: "this machine
    /// has no backlight control" is a fact about the hardware, while EPERM is
    /// a fact about how the process was started.
    pub enum Error {
        /// No backlight control this client knows how to drive.
        Unsupported(String),
        /// Everything else, including needing root.
        Failed(String),
    }

    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Error::Unsupported(m) | Error::Failed(m) => write!(f, "{m}"),
            }
        }
    }

    enum Backend {
        /// ACPI video, `hw.acpi.acpioutN.brightness` (0-100, snapped to the panel's _BCL).
        Acpi(CString),
        /// Intel gen3 BLC_PWM_CTL, mapped from /dev/mem: the register's address.
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Gen3Pwm(usize),
        /// The display driver's WSDISPLAYIO_PARAM_BRIGHTNESS (gffb on the iMac G4).
        WsParam,
        None(String),
    }

    fn backend() -> &'static Backend {
        static B: OnceLock<Backend> = OnceLock::new();
        B.get_or_init(|| {
            // acpiout1 first: on the Air it is the panel, and the others are outputs
            // that may carry brightness methods without a panel behind them.
            for n in [1, 0, 2, 3, 4, 5, 6, 7] {
                let name = CString::new(format!("hw.acpi.acpiout{n}.brightness")).unwrap();
                if sysctl_get(&name).is_ok() {
                    log::info!("[MRS 28] panel backlight: {} (ACPI video)", name.to_string_lossy());
                    return Backend::Acpi(name);
                }
            }
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            let why = match gen3::map() {
                Ok((addr, what)) => {
                    log::info!("[MRS 28] panel backlight: {what}");
                    return Backend::Gen3Pwm(addr);
                }
                Err(e) => format!("no ACPI video backlight, and {e}"),
            };
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            let why = "this kernel exposes no ACPI video backlight".to_string();
            match wsparam::range() {
                Ok((min, max)) => {
                    log::info!("[MRS 28] panel backlight: WSDISPLAYIO_PARAM_BRIGHTNESS ({min}-{max})");
                    Backend::WsParam
                }
                Err(_) => Backend::None(why),
            }
        })
    }

    fn sysctl_get(name: &CString) -> std::io::Result<i32> {
        let mut value: i32 = 0;
        let mut len = std::mem::size_of::<i32>();
        // SAFETY: `value` is a live i32, which is what an integer sysctl writes,
        // and `len` is its size going in.
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                &mut value as *mut i32 as *mut std::os::raw::c_void,
                &mut len,
                std::ptr::null(),
                0,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len != std::mem::size_of::<i32>() {
            return Err(std::io::Error::other("not an integer sysctl"));
        }
        Ok(value)
    }

    /// The current panel level, 0-100.
    pub fn get() -> Result<u32, Error> {
        match backend() {
            Backend::Acpi(name) => sysctl_get(name)
                .map(|v| v.clamp(0, 100) as u32)
                .map_err(|e| Error::Failed(format!("reading the panel brightness: {e}"))),
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Backend::Gen3Pwm(addr) => gen3::get(*addr),
            Backend::WsParam => wsparam::get(),
            Backend::None(why) => Err(Error::Unsupported(why.clone())),
        }
    }

    /// Set the panel level, 0-100, and return what the panel actually took.
    ///
    /// The return value is not the argument because the ACPI video driver snaps
    /// the request to the nearest entry in the panel's `_BCL` list. The Air
    /// offers 16 distinct levels, so asking for 55 lands on 53; reporting the
    /// request back instead would put a number on the HUD that the hardware is
    /// not using. `mrsbright` documents the level list and the read-back.
    pub fn set(percent: u32) -> Result<u32, Error> {
        let want = percent.min(100);
        match backend() {
            Backend::Acpi(name) => {
                let value = want as i32;
                // SAFETY: `value` is a live i32 for the duration of the call and `len`
                // is its size, which is what the write form of sysctlbyname expects.
                let rc = unsafe {
                    sysctlbyname(
                        name.as_ptr(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &value as *const i32 as *const std::os::raw::c_void,
                        std::mem::size_of::<i32>(),
                    )
                };
                if rc != 0 {
                    let e = std::io::Error::last_os_error();
                    return Err(Error::Failed(format!(
                        "writing the panel brightness failed: {e} (writing the panel needs root)"
                    )));
                }
                get()
            }
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Backend::Gen3Pwm(addr) => gen3::set(*addr, want),
            Backend::WsParam => wsparam::set(want),
            Backend::None(why) => Err(Error::Unsupported(why.clone())),
        }
    }

    /// The display driver's brightness parameter, through the wsdisplay device: what gffb
    /// offers for the iMac G4's GPU-driven backlight (driver/netbsd-gffb), 0-255 there.
    /// Mapped to and from 0-100 here; the driver keeps the level across a blank.
    mod wsparam {
        use super::Error;

        #[repr(C)]
        struct Param {
            param: i32,
            min: i32,
            max: i32,
            curval: i32,
            reserved: [i32; 4],
        }
        const PARAM_BRIGHTNESS: i32 = 2;
        // _IOWR('W', 82 / 83, struct wsdisplay_param): 32 bytes in and out.
        const GETPARAM: std::os::raw::c_ulong = 0xc020_5752;
        const SETPARAM: std::os::raw::c_ulong = 0xc020_5753;

        extern "C" {
            fn ioctl(fd: i32, req: std::os::raw::c_ulong, ...) -> i32;
        }

        fn call(req: std::os::raw::c_ulong, p: &mut Param) -> std::io::Result<()> {
            use std::os::fd::AsRawFd;
            let f = std::fs::OpenOptions::new().read(true).write(true).open("/dev/ttyE0")?;
            // SAFETY: `p` is a live, repr(C) wsdisplay_param for the duration of the call.
            if unsafe { ioctl(f.as_raw_fd(), req, p as *mut Param) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        fn read() -> std::io::Result<Param> {
            let mut p = Param { param: PARAM_BRIGHTNESS, min: 0, max: 0, curval: 0, reserved: [0; 4] };
            call(GETPARAM, &mut p)?;
            if p.max <= p.min {
                return Err(std::io::Error::other("empty brightness range"));
            }
            Ok(p)
        }

        pub fn range() -> std::io::Result<(i32, i32)> {
            read().map(|p| (p.min, p.max))
        }

        pub fn get() -> Result<u32, Error> {
            let p = read().map_err(|e| Error::Failed(format!("reading the panel brightness: {e}")))?;
            Ok((((p.curval - p.min) * 100 + (p.max - p.min) / 2) / (p.max - p.min)).clamp(0, 100) as u32)
        }

        pub fn set(percent: u32) -> Result<u32, Error> {
            let mut p = read().map_err(|e| Error::Failed(format!("reading the panel brightness: {e}")))?;
            p.curval = p.min + (percent.min(100) as i32 * (p.max - p.min) + 50) / 100;
            call(SETPARAM, &mut p).map_err(|e| Error::Failed(format!("writing the panel brightness: {e}")))?;
            get()
        }
    }

    /// Intel gen3 (915GM/945GM: MacBook1,1 and 2,1) backlight PWM.
    ///
    /// BLC_PWM_CTL sits at 0x61254 in BAR0 (MMADR) of the GPU at 00:02.0. Bits 31:17
    /// are the PWM period in units of two, bits 15:1 the duty cycle, bit 16 the legacy
    /// (combination) mode, which needs the LBPC config register as well and is left
    /// alone. On the MacBook1,1 the panel comes up as 0x01280128: period 296, duty 296.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    mod gen3 {
        use super::Error;

        const BLC_PWM_CTL: usize = 0x61254;
        const LEGACY_MODE: u32 = 1 << 16;
        const DUTY_MASK: u32 = 0xfffe;
        /// 915GM, 945GM, 945GME: the gen3 mobile parts that drive a panel.
        const DEVICES: [u32; 3] = [0x2592, 0x27a2, 0x27ae];

        const O_RDWR: i32 = 2;
        const PROT_READ: i32 = 1;
        const PROT_WRITE: i32 = 2;
        const MAP_SHARED: i32 = 1;
        // _IOWR('P', 2, struct pciio_bdf_cfgreg): 20 bytes in and out.
        const PCI_IOC_BDF_CFGREAD: std::os::raw::c_ulong = 0xc014_5002;

        #[repr(C)]
        struct BdfCfgreg {
            bus: u32,
            device: u32,
            function: u32,
            reg: u32,
            val: u32,
        }

        extern "C" {
            fn open(path: *const std::os::raw::c_char, flags: i32, ...) -> i32;
            fn close(fd: i32) -> i32;
            fn ioctl(fd: i32, req: std::os::raw::c_ulong, ...) -> i32;
            fn mmap(
                addr: *mut std::os::raw::c_void,
                len: usize,
                prot: i32,
                flags: i32,
                fd: i32,
                off: i64,
            ) -> *mut std::os::raw::c_void;
        }

        fn cfg_read(fd: i32, reg: u32) -> Result<u32, String> {
            let mut r = BdfCfgreg { bus: 0, device: 2, function: 0, reg, val: 0 };
            // SAFETY: `r` is the pciio_bdf_cfgreg layout the ioctl reads and fills.
            if unsafe { ioctl(fd, PCI_IOC_BDF_CFGREAD, &mut r as *mut BdfCfgreg) } != 0 {
                return Err(format!("PCI config read: {}", std::io::Error::last_os_error()));
            }
            Ok(r.val)
        }

        /// Find a gen3 Intel GPU at 00:02.0 and map its BLC_PWM_CTL register.
        pub fn map() -> Result<(usize, String), String> {
            // SAFETY: plain open(2) of NUL-terminated paths; the fds are closed below
            // (/dev/mem stays open only as long as the mapping needs it: not at all).
            let pci = unsafe { open(c"/dev/pci0".as_ptr(), O_RDWR) };
            if pci < 0 {
                return Err(format!("/dev/pci0: {}", std::io::Error::last_os_error()));
            }
            let id = cfg_read(pci, 0x00);
            let bar = cfg_read(pci, 0x10);
            unsafe { close(pci) };
            let id = id?;
            if id & 0xffff != 0x8086 || !DEVICES.contains(&(id >> 16)) {
                return Err(format!("00:02.0 is {:04x}:{:04x}, not a gen3 Intel GPU", id & 0xffff, id >> 16));
            }
            let base = (bar? & !0xf) as i64;
            let page = (BLC_PWM_CTL & !0xfff) as i64;
            let mem = unsafe { open(c"/dev/mem".as_ptr(), O_RDWR) };
            if mem < 0 {
                return Err(format!("/dev/mem: {}", std::io::Error::last_os_error()));
            }
            // SAFETY: a fresh shared mapping of one page of the GPU's register BAR; it is
            // never unmapped, so the address stays valid for the life of the process.
            let p = unsafe {
                mmap(std::ptr::null_mut(), 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, mem, base + page)
            };
            unsafe { close(mem) };
            if p as isize == -1 {
                return Err(format!("mapping the GPU registers: {}", std::io::Error::last_os_error()));
            }
            let addr = p as usize + (BLC_PWM_CTL & 0xfff);
            let v = read(addr);
            if v & LEGACY_MODE != 0 || v >> 17 == 0 {
                return Err(format!("BLC_PWM_CTL is 0x{v:08x} (legacy mode or no PWM period)"));
            }
            Ok((addr, format!("gen3 GPU PWM, BLC_PWM_CTL at 0x{:x} = 0x{v:08x}", base as usize + BLC_PWM_CTL)))
        }

        fn read(addr: usize) -> u32 {
            // SAFETY: `addr` is the mapped register, valid for the process lifetime.
            unsafe { std::ptr::read_volatile(addr as *const u32) }
        }

        pub fn get(addr: usize) -> Result<u32, Error> {
            let v = read(addr);
            let max = (v >> 17) << 1;
            if max == 0 {
                return Err(Error::Failed(format!("BLC_PWM_CTL is 0x{v:08x}: no PWM period")));
            }
            let duty = (v & DUTY_MASK).min(max);
            Ok((duty * 100 + max / 2) / max)
        }

        pub fn set(addr: usize, percent: u32) -> Result<u32, Error> {
            let v = read(addr);
            let max = (v >> 17) << 1;
            if max == 0 {
                return Err(Error::Failed(format!("BLC_PWM_CTL is 0x{v:08x}: no PWM period")));
            }
            let duty = ((max * percent + 50) / 100) & DUTY_MASK;
            // SAFETY: as in `read`; only the duty-cycle bits change.
            unsafe { std::ptr::write_volatile(addr as *mut u32, (v & !DUTY_MASK) | duty) };
            get(addr)
        }
    }
}

/// Off NetBSD there is no ACPI video backlight to read, so both calls report the
/// same thing. Kept so the wiring and the log lines are identical everywhere.
#[cfg(not(target_os = "netbsd"))]
mod panel {
    pub enum Error {
        Unsupported(String),
        Failed(String),
    }

    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Error::Unsupported(m) | Error::Failed(m) => write!(f, "{m}"),
            }
        }
    }

    fn unsupported() -> Error {
        Error::Unsupported(
            "panel backlight is only implemented on NetBSD".to_string(),
        )
    }

    pub fn get() -> Result<u32, Error> {
        Err(unsupported())
    }

    pub fn set(_percent: u32) -> Result<u32, Error> {
        Err(unsupported())
    }
}

/// How much one press of a brightness key moves the value.
///
/// 10% of full for the image, which is roughly what a hardware brightness key
/// does and fine enough to land on a comfortable setting. The panel snaps to 16
/// discrete levels anyway, so a smaller step there would change nothing for
/// several presses in a row.
const IMAGE_BRIGHTNESS_STEP: f64 = 0.1;

/// Remembered across restarts: an old tube stays dark.
const IMAGE_BRIGHTNESS_FILE: &str = "/etc/mrs-brightness";

/// Move the *image* brightness by `delta`, clamping at both ends, and report the
/// new value. The wire send is the control reporter's job, on the next tick.
fn step_image_brightness(delta: f64) -> u32 {
    let current = source::remote::image_brightness_milli() as f64 / 1000.0;
    // Not down to 0: a black picture looks like a machine that hangs.
    let milli = source::remote::set_image_brightness((current + delta).max(IMAGE_BRIGHTNESS_STEP));
    let _ = std::fs::write(IMAGE_BRIGHTNESS_FILE, format!("{milli}\n"));
    log::info!(
        "[MRS 27] image brightness {:.0}% (server-side, the streamed picture)",
        milli as f64 / 10.0
    );
    milli
}

/// How long the render loop waits for a frame before repainting the last one,
/// if the HUD has changed. Bounds the CapsLock-to-screen latency on a static
/// screen.
const IDLE_REPAINT: std::time::Duration = std::time::Duration::from_millis(100);

/// One panel key press, in percent. The panel's `_BCL` levels are 6.67 apart
/// (0 7 13 20 ... 93 100) and the driver snaps to the nearest, so 7 lands on
/// the neighbouring level in both directions.
const PANEL_STEP: i32 = 7;
/// Keys stop here rather than at 0: level 0 is a black panel, which looks
/// exactly like a crashed appliance. `--panel-brightness 0` still reaches it.
const PANEL_KEY_FLOOR: i32 = 7;

/// Move the *panel* backlight one level in `dir` (-1 or +1).
fn step_panel_brightness(dir: i32) {
    match panel::get() {
        Ok(now) => {
            let target = (now as i32 + dir * PANEL_STEP).clamp(PANEL_KEY_FLOOR, 100) as u32;
            match panel::set(target) {
                Ok(took) => log::info!(
                    "[MRS 28] panel backlight {now} -> {took} (the appliance's own LCD)"
                ),
                Err(e) => log::warn!("[MRS 28] panel backlight unchanged: {e}"),
            }
        }
        Err(panel::Error::Unsupported(e)) => {
            // No backlight to move (an iMac's tube): the keys change the picture instead.
            log::debug!("[MRS 28] panel backlight unavailable: {e}");
            step_image_brightness(dir as f64 * IMAGE_BRIGHTNESS_STEP);
        }
        Err(e) => log::warn!("[MRS 28] cannot read the panel backlight: {e}"),
    }
}

/// HUD row for the pointer speed (F3 slower / F4 faster while the HUD is up).
struct PointerSpeed;

impl display::metrics::Metric for PointerSpeed {
    fn label(&self) -> &'static str {
        "Pointer"
    }
    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        Some(display::metrics::Field::new(pointer::label()))
    }
}

/// HUD row for the image brightness: the value this client asked the server for.
struct ImageBrightness;

impl display::metrics::Metric for ImageBrightness {
    fn label(&self) -> &'static str {
        "Image brightness"
    }
    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        let milli = source::remote::image_brightness_milli();
        Some(display::metrics::Field::bar(format!("{:.0}%", milli as f64 / 10.0),
            milli as f64 / source::remote::MAX_BRIGHTNESS_MILLI as f64))
    }
}

/// HUD row for the panel backlight: the appliance's own LCD.
///
/// Reads the sysctl rather than echoing what was last requested, because the ACPI
/// driver snaps the request to the nearest of 16 levels - so this is the level
/// the panel is actually at, which is the only number worth putting on screen.
/// Hides itself entirely when there is no backlight here, per the honesty rule
/// in `display::metrics`.
struct PanelBrightness {
    /// Cached so the row costs one sysctl at its own rate, not one per tick.
    last: Option<u32>,
    supported: bool,
}

impl display::metrics::Metric for PanelBrightness {
    fn label(&self) -> &'static str {
        "Backlight"
    }
    fn interval_ms(&self) -> u64 {
        // The panel level only moves when someone asks, and reads are ~11us.
        1000
    }
    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        if !self.supported {
            return None;
        }
        match panel::get() {
            Ok(v) => {
                self.last = Some(v);
                Some(display::metrics::Field::bar(format!("{v}%"), v as f64 / 100.0))
            }
            Err(_) => {
                // The node went away, or was never there. Stop asking rather
                // than leaving a permanently dim row of dashes.
                self.supported = false;
                None
            }
        }
    }
}

/// Decode a captured bitstream through exactly the production decoder.
///
/// The point is to remove pieces from a context known to work rather than to
/// make a separate harness look more like mrsd. Same AnnexBDecoder, same
/// constructor, same decode() call the live path uses - only the socket and the
/// framebuffer are missing. If this decodes the capture and the standalone
/// benchmark does not, the capture is exonerated and the difference is in how the
/// decoder was built or linked. If this also fails, then something established
/// before the captured IDR matters, which is a much smaller search space.
fn decode_file(path: &str) -> ! {
    use crate::decoder::annexb::AnnexBDecoder;
    use crate::decoder::Decoder as _;

    let buf = std::fs::read(path).unwrap_or_else(|e| {
        log::error!("cannot read {path}: {e}");
        std::process::exit(1);
    });

    // Same MRSR framing capstream writes.
    let mut payloads: Vec<(bool, Vec<u8>)> = Vec::new();
    let mut i = 0usize;
    while i + 10 <= buf.len() {
        if &buf[i..i + 4] != b"MRSR" {
            i += 1;
            continue;
        }
        let len = u32::from_be_bytes(buf[i + 4..i + 8].try_into().unwrap()) as usize;
        let key = buf[i + 8] & 0x01 != 0;
        if i + 10 + len > buf.len() {
            break;
        }
        payloads.push((key, buf[i + 10..i + 10 + len].to_vec()));
        i += 10 + len;
    }
    log::info!("[MRS 40] capture: {} access units from {path}", payloads.len());
    if let Some((k, p)) = payloads.first() {
        log::info!("[MRS 41] first unit: keyframe={k} len={} first8={:02x?}", p.len(), &p[..8.min(p.len())]);
    }

    // Constructed exactly as the live path constructs it.
    let mut dec = AnnexBDecoder::new(1366, 768);
    let t0 = std::time::Instant::now();
    let mut ok = 0usize;
    for (key, payload) in &payloads {
        match dec.decode(payload, *key) {
            Ok(Some(_)) => ok += 1,
            Ok(None) => {}
            Err(e) => log::warn!("decode error: {e}"),
        }
    }
    let el = t0.elapsed();
    log::info!(
        "[MRS 42] decoded {ok}/{} in {:.3}s = {:.2} ms/frame = {:.2} fps",
        payloads.len(),
        el.as_secs_f64(),
        el.as_secs_f64() * 1000.0 / ok.max(1) as f64,
        ok as f64 / el.as_secs_f64()
    );
    std::process::exit(if ok == 0 { 1 } else { 0 });
}

/// Milliseconds since a fixed origin, so the HUD and the sampler can talk about
/// the age of the last frame without either of them owning a clock.
fn elapsed_ms(origin: &std::time::Instant) -> u64 {
    origin.elapsed().as_millis() as u64
}

/// The overlay's state, shared by the sampler, the input threads and the render loop.
struct HudShared {
    origin: std::time::Instant,
    /// What to draw. The sampler replaces the whole `Arc`; the render loop bumps its count.
    card: std::sync::Mutex<Arc<display::hud::Card>>,
    /// Whether the overlay is on screen, and opened. Flipped by the input threads.
    visible: std::sync::atomic::AtomicBool,
    open: std::sync::atomic::AtomicBool,
    /// Milliseconds since `origin` at which a frame was last presented, or 0 if
    /// none ever has. Written by the render loop, read by the sampler.
    last_present_ms: crate::atomic64::AtomicU64,
}

impl HudShared {
    /// The overlay is drawn only when it exists and is switched on.
    fn showing(&self) -> bool {
        self.visible.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn opened(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The counters the `MRS 98` line reports, decoupled from whoever sampled them.
///
/// `timing::take_report` resets every counter it reads, so there can be exactly
/// one caller per window. That is unremarkable for a ten-second heartbeat and a
/// hazard for a HUD that wants a sample twice a second: two callers would each
/// report the leftovers of whichever ran most recently, and the log would start
/// reading like the numbers were invented. This is the same bug `take_rendered`
/// was split out to fix, in a different place.
///
/// So the HUD sampler becomes the single caller. It keeps the short windows for
/// the overlay and accumulates them for the heartbeat, so the ten-second line
/// still describes ten seconds. Means are weighted by the frame count they were
/// taken over, which makes the merged mean exact. `p95` is the largest of the
/// short windows' p95s: the worst half-second's, not the ten seconds' own.
#[derive(Clone, Copy, Default)]
struct Window {
    calls: u64,
    some: u64,
    none: u64,
    err: u64,
    some_mean: f64,
    some_median: f64,
    some_p95: f64,
    present_ms: f64,
    /// How many frames the two means above were taken over. Not reported: it is
    /// the weight, and it is what makes merging them exact rather than a mean of
    /// means. `Report` does not expose a present count, so the decode count
    /// stands in for it - on this path a presented frame and a decoded frame are
    /// the same frame.
    mean_n: u64,
    dropped: u64,
    late: u64,
    zero_sized: u64,
    parsed: u64,
    dispatched: u64,
    controls: u64,
    /// Encoded bytes per decoded frame. Not merged: it is a ratio, and the most
    /// recent window's ratio is the one describing the stream being sent now.
    /// Only the HUD reads it; the heartbeat does not.
    kbytes_per_frame: f64,
}

impl Window {
    /// Drain the counters for one window. The only place in the client that
    /// calls `take_report`.
    fn take() -> Self {
        let r = timing::take_report();
        let (some, some_mean, some_median, some_p95) = r.some;
        let (parsed, controls, dispatched) = crate::source::remote::take_parsed();
        Window {
            calls: r.calls,
            some,
            none: r.none.0,
            err: r.err,
            some_mean,
            some_median,
            some_p95,
            present_ms: r.present_ms,
            mean_n: some,
            dropped: r.dropped,
            late: r.late,
            zero_sized: r.zero_sized,
            parsed,
            dispatched,
            controls,
            kbytes_per_frame: r.kbytes_per_frame,
        }
    }

    /// Fold a shorter window into a longer one. The two means are weighted by
    /// the frame count each was taken over, which makes the merged mean the same
    /// number a single call over the whole span would have produced.
    fn merge(&mut self, o: &Window) {
        let n = o.some as f64;
        let total = (self.mean_n + o.some) as f64;
        if total > 0.0 {
            self.some_mean = (self.some_mean * self.mean_n as f64 + o.some_mean * n) / total;
            self.present_ms = (self.present_ms * self.mean_n as f64 + o.present_ms * n) / total;
        }
        self.mean_n += o.some;
        self.calls += o.calls;
        self.some += o.some;
        self.none += o.none;
        self.err += o.err;
        self.dropped += o.dropped;
        self.late += o.late;
        self.zero_sized += o.zero_sized;
        self.parsed += o.parsed;
        self.dispatched += o.dispatched;
        self.controls += o.controls;
        // Not mergeable, and the most recent window is the informative one.
        self.some_median = o.some_median;
        self.kbytes_per_frame = o.kbytes_per_frame;
        // Worst window, not pooled: a p95 averaged over ten seconds would be
        // dragged down by the nine healthy ones, which is the whole reason the
        // number is worth having.
        self.some_p95 = self.some_p95.max(o.some_p95);
    }
}

/// The ten-second log line, unchanged. Takes a `Window` so the HUD path and the
/// no-HUD path cannot drift apart in what they say.
fn log_heartbeat(fps: u64, last_rendered: u64, w: &Window) -> u64 {
    let (decoded, calls, errs) = (w.some, w.calls, w.err);
    let (smean, smed, sp95) = (w.some_mean, w.some_median, w.some_p95);
    let (present, dropped, late, zero_sized) = (w.present_ms, w.dropped, w.late, w.zero_sized);
    let (parsed, dispatched, controls) = (w.parsed, w.dispatched, w.controls);
    let (gap, gap95, gap_max) = timing::take_gaps();
    if fps == last_rendered {
        // Nothing moved since the last heartbeat. Say so plainly: a
        // stalled client and an idle one look identical otherwise.
        log::warn!(
            "[MRS 99] no new frame in 10s (rendered {fps}); \
             last window: decode calls {calls} Some={decoded} Err={errs} \
             (mean {smean:.1} ms, p95 {sp95:.1}, median {smed:.1}), \
             present {present:.1} ms, dropped {dropped}, late {late}, \
             no-picture {zero_sized} |  socket: {parsed} parsed, \
             {dispatched} into decoder, {controls} control"
        );
    } else {
        log::info!(
            "[MRS 98] {fps} rendered, last 10s: decode {decoded}/{calls} \
             Some (mean {smean:.1} ms, p95 {sp95:.1}), present {present:.1} ms, \
             dropped {dropped}, late {late}, no-picture {zero_sized} |  \
             socket: {parsed} parsed, {dispatched} into decoder, \
             {controls} control  |  DECODING={}  |  \
             gap {gap:.1} ms, p95 {gap95:.1}, max {gap_max:.1}, {:.0} KB/frame, {} MHz",
            if w.some > 0 { "yes" } else { "no" },
            w.kbytes_per_frame,
            cpufreq::status().map_or(0, |s| s.0),
        );
    }
    fps
}

/// The no-HUD path: one ten-second window every ten seconds, taken by nobody
/// else. Identical to what ran here before the HUD existed.
fn heartbeat() {
    let mut last_rendered = 0u64;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(HEARTBEAT_SECS));
        last_rendered = log_heartbeat(timing::rendered_fps(), last_rendered, &Window::take());
    }
}

/// The metrics the overlay can show, and the `envstat` probe that feeds the
/// two of them which need it.
///
/// This is the whole "what does the HUD show" list, in one place, and it is the
/// only place a metric is named. Adding one is a `Box::new` here plus the
/// `Metric` impl in `display::metrics` - the compositor is not involved.
///
/// The battery and the temperature share a single `envstat` fork, which is the
/// only reason the battery is affordable: it is 230x the cost of a
/// `sysctlbyname`, so it gets its own 5s cadence and the temperature is
/// harvested from the same output rather than paying for a second one.
///
/// Built inside the sampler thread rather than passed in, so the registry can
/// hold `Rc`s and stay non-atomic. It never leaves that thread.
fn build_metrics(now: std::time::Instant) -> Metrics {
    use display::metrics as m;
    let env = std::rc::Rc::new(std::cell::RefCell::new(m::EnvProbe::new(now, ENVSTAT_MS)));

    // Display order: the machine, the stream, the controls. A small panel drops rows from the end.
    let peak = m::Peak::default();
    let mut registry = m::Registry::new();
    registry
        .push(now, Box::new(m::CpuBusy::new(peak.clone())))
        .push(now, Box::new(m::BusiestCore(peak)))
        .push(now, Box::new(CpuClock))
        .push(now, Box::new(m::CpuTemp::new(env.clone())))
        .push(now, Box::new(m::Battery::new(env.clone())))
        .push(now, Box::new(m::Power(env.clone())))
        .push(now, Box::new(m::Decode))
        .push(now, Box::new(m::Present))
        .push(now, Box::new(m::Replaced))
        .push(now, Box::new(m::Backlog))
        .push(now, Box::new(WifiSignal))
        .push(now, Box::new(m::MemMetric::new()))
        // Two brightnesses: the panel's own, and the one the Mac applies to the picture.
        .push(now, Box::new(PanelBrightness { last: None, supported: true }))
        .push(now, Box::new(ImageBrightness))
        .push(now, Box::new(KeyLight))
        .push(now, Box::new(PointerSpeed))
        .push(now, Box::new(Volume));
    Metrics { env, registry }
}

/// The sampler's private state. Never crosses a thread boundary, which is why
/// the `Rc` in it is allowed.
struct Metrics {
    env: std::rc::Rc<std::cell::RefCell<display::metrics::EnvProbe>>,
    registry: display::metrics::Registry,
}

/// The day this build was made, else the client's version.
fn build_date() -> String {
    let v = ui::install::own_version();
    v.split_whitespace().next().map_or_else(|| env!("CARGO_PKG_VERSION").to_string(), str::to_string)
}

/// The HUD path: sample twice a second, publish to the overlay, and accumulate
/// for the ten-second line.
///
/// This thread owns every system call the overlay makes. None of them happen on
/// the render thread, which is the whole reason a dozen metrics were affordable
/// on a four-core box that is also a video server.
fn hud_sampler(shared: Arc<HudShared>) {
    let mut metrics = build_metrics(std::time::Instant::now());
    let interval = std::time::Duration::from_millis(HUD_SAMPLE_MS);
    let ticks_per_line = (HEARTBEAT_SECS * 1000 / HUD_SAMPLE_MS).max(1) as u32;
    let mut acc = Window::default();
    let mut last_rendered = 0u64;
    let mut last_rendered_count = timing::rendered_fps();
    let mut empty_windows = 0u8;
    let mut tick = 0u32;
    let mut history = std::collections::VecDeque::new();
    // The last five seconds' windows, for the verdict: one of them is too few frames to judge by.
    let mut recent: std::collections::VecDeque<(Window, u64)> = std::collections::VecDeque::new();
    let mut env_read: Option<std::time::Instant> = None;
    loop {
        std::thread::sleep(interval);
        tick += 1;
        let now = std::time::Instant::now();
        // The expensive probe, on its own much slower cadence. Checked every
        // tick but only actually forks every ENVSTAT_MS; during a stream only for an opened HUD,
        // and twice a minute, since the fork costs the next frames (see `wait_while_streaming`).
        let streaming = source::remote::link_up();
        if !streaming
            || shared.showing() && shared.opened()
                && env_read.map_or(true, |t| now.duration_since(t) >= std::time::Duration::from_secs(30))
        {
            metrics.env.borrow_mut().refresh(now);
            env_read = Some(now);
        }

        let w = Window::take();
        let rendered = timing::rendered_fps();
        let now_ms = elapsed_ms(&shared.origin);
        let fps = (rendered.saturating_sub(last_rendered_count)) as f64 * 1000.0
            / HUD_SAMPLE_MS as f64;
        last_rendered_count = rendered;
        empty_windows = if w.some == 0 {
            empty_windows.saturating_add(1)
        } else {
            0
        };
        let cx = display::metrics::Ctx {
            valid: true,
            window_ms: HUD_SAMPLE_MS,
            fps,
            calls: w.calls,
            some: w.some,
            none: w.none,
            err: w.err,
            dec_mean_ms: w.some_mean,
            dec_p95_ms: w.some_p95,
            present_ms: w.present_ms,
            dropped: w.dropped,
            late: w.late,
            zero_sized: w.zero_sized,
            parsed: w.parsed,
            dispatched: w.dispatched,
            controls: w.controls,
            kbytes_per_frame: w.kbytes_per_frame,
        };
        metrics.registry.poll(&cx, now);
        let mbps = w.kbytes_per_frame * w.some as f64 * 1024.0 * 8.0 / 1e6 / cx.secs();
        history.push_back((fps as f32, mbps as f32));
        if history.len() > display::hud::HISTORY {
            history.pop_front();
        }
        recent.push_back((w, timing::take_lagged()));
        if recent.len() as u64 > 5000 / HUD_SAMPLE_MS {
            recent.pop_front();
        }
        let mut last = Window::default();
        recent.iter().for_each(|(w, _)| last.merge(w));
        let lagged: u64 = recent.iter().map(|r| r.1).sum();
        // Always the numbers above, so an overlay just switched on has its minute; the rest only
        // for somebody looking.
        if shared.showing() {
            let shown_ms = shared.last_present_ms.load(std::sync::atomic::Ordering::Relaxed);
            let card = Arc::new(display::hud::Card {
                valid: true,
                fps,
                mbps,
                empty_windows,
                age_ms: (shown_ms > 0).then(|| now_ms.saturating_sub(shown_ms)),
                link_alive: last.parsed + last.controls > 0,
                clone: source::remote::link_clone(),
                version: build_date(),
                lows: timing::minute_lows(),
                decode: (last.some > 0).then_some((last.some_mean, last.some_p95)),
                late: lagged as f64 / last.some.max(1) as f64,
                history: history.iter().copied().collect(),
                rows: metrics
                    .registry
                    .rows()
                    .map(|(l, f)| (l, f.clone()))
                    .collect(),
            });
            *shared.card.lock().unwrap_or_else(|p| p.into_inner()) = card;
        }
        acc.merge(&w);
        if tick % ticks_per_line == 0 {
            last_rendered = log_heartbeat(rendered, last_rendered, &acc);
            acc = Window::default();
        }
    }
}

// ---------------------------------------------------------------------------
// Input: keyboard, touchpad and mouse.
//
// One router (`input::Router`) decides where each event goes, using the
// destination the render loop publishes here. See `input.rs` for the rules.
// ---------------------------------------------------------------------------

/// What the render loop tells the input threads about where input goes.
static INPUT_DEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_dest(d: input::Dest) {
    INPUT_DEST.store(d as u8, std::sync::atomic::Ordering::Relaxed);
}

fn dest() -> input::Dest {
    match INPUT_DEST.load(std::sync::atomic::Ordering::Relaxed) {
        1 => input::Dest::Clone,
        2 => input::Dest::Extended,
        _ => input::Dest::Standby,
    }
}

/// From the input threads to the render loop (standby screen only).
enum UiMsg {
    Key(ui::keymap::UiKey),
    /// Something was touched: resets the inactivity timer, wakes a dark panel.
    Activity,
}

/// Carry out what the router decided. `led` mirrors the HUD state onto the
/// CapsLock LED where the keyboard allows it.
fn dispatch(
    outs: Vec<input::Out>,
    shared: &HudShared,
    ui_tx: &std::sync::mpsc::Sender<UiMsg>,
    led: &dyn Fn(bool),
) {
    use input::{Local, Out};
    use std::sync::atomic::Ordering::Relaxed;
    for o in outs {
        match o {
            Out::Local(Local::ToggleHud) => {
                let on = !shared.visible.fetch_xor(true, Relaxed);
                led(on);
                log::info!("[MRS 12d] CapsLock: HUD {}", if on { "on" } else { "off" });
            }
            Out::Local(Local::OpenHud) => {
                shared.open.fetch_xor(true, Relaxed);
            }
            Out::Local(Local::Panel(d)) => step_panel_brightness(d),
            Out::Local(Local::Volume(d)) => volume::step(d),
            Out::Local(Local::KeyLight(0)) => kbdlight::auto(),
            Out::Local(Local::KeyLight(d)) => kbdlight::step(d),
            Out::Local(Local::Pointer(d)) => {
                pointer::step(d);
            }
            Out::Local(Local::Image(d)) => {
                step_image_brightness(d as f64 * IMAGE_BRIGHTNESS_STEP);
            }
            Out::Ui(k) => {
                let _ = ui_tx.send(UiMsg::Key(k));
            }
            Out::Forward(ev) => source::remote::push_input(ev),
        }
    }
}

/// One key event through the router and out.
fn handle_key(
    router: &mut input::Router,
    ty: u32,
    code: i32,
    shared: &HudShared,
    ui_tx: &std::sync::mpsc::Sender<UiMsg>,
    led: &dyn Fn(bool),
) {
    router.light = kbdlight::present();
    let d = dest();
    if d == input::Dest::Standby {
        let _ = ui_tx.send(UiMsg::Activity);
    }
    let outs = router.key(ty, code, d, shared.showing(), std::time::Instant::now());
    dispatch(outs, shared, ui_tx, led);
}

fn handle_mouse(events: &[(u32, i32)], ui_tx: &std::sync::mpsc::Sender<UiMsg>) {
    if events.is_empty() {
        return;
    }
    let d = dest();
    if d == input::Dest::Standby {
        static ACT: std::sync::Mutex<input::PointerActivity> = std::sync::Mutex::new(input::PointerActivity::new());
        // What the pointer said, logged at most once a minute either way, so a phantom that gets
        // through (or a real touch that does not) can be seen in the log.
        static LAST: std::sync::Mutex<[Option<std::time::Instant>; 2]> = std::sync::Mutex::new([None, None]);
        let now = std::time::Instant::now();
        let real = ACT.lock().unwrap_or_else(|p| p.into_inner()).feed(events, now);
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        let k = real as usize;
        if last[k].map_or(true, |t| now.duration_since(t) >= std::time::Duration::from_secs(60)) {
            last[k] = Some(now);
            if real {
                log::info!("[MRS 12a] pointer use (wakes / ends idle): {events:?}");
            } else {
                log::info!("[MRS 12a] pointer noise ignored for idle: {events:?}");
            }
        }
        if real {
            let _ = ui_tx.send(UiMsg::Activity);
        }
    }
    for &(_, b) in events.iter().filter(|e| e.0 == input::EV_MOUSE_DOWN && e.1 >= input::GESTURE_FIRST) {
        log::info!("[MRS 12g] trackpad gesture {b}");
    }
    // Pointer speed: scale the motion before it is turned into wire events.
    let scaled: Vec<(u32, i32)> = events
        .iter()
        .map(|&(ty, v)| match ty {
            input::EV_DELTA_X => (ty, pointer::scale(v, 0).0),
            input::EV_DELTA_Y => (ty, pointer::scale(0, v).1),
            _ => (ty, v),
        })
        .collect();
    for ev in input::mouse_batch(&scaled, d) {
        source::remote::push_input(ev);
    }
}

struct Volume;

impl display::metrics::Metric for Volume {
    fn label(&self) -> &'static str {
        "Sound"
    }

    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        audio::speaker_on().then(|| display::metrics::Field::bar(volume::label(), volume::share()))
    }
}

struct KeyLight;

impl display::metrics::Metric for KeyLight {
    fn label(&self) -> &'static str {
        "Keyboard light"
    }

    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        kbdlight::present().then(|| display::metrics::Field::bar(kbdlight::label(), kbdlight::share()))
    }
}

/// The access point's signal: -30 dBm is next to it, -70 where it gets unreliable.
struct WifiSignal;

impl display::metrics::Metric for WifiSignal {
    fn label(&self) -> &'static str {
        "WiFi"
    }

    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        let dbm = ui::roam::signal_dbm()?;
        Some(display::metrics::Field::bar(format!("{dbm} dBm"), (dbm + 90) as f64 / 60.0))
    }
}

/// The CPU clock, so the load governor's work is visible: "800 of 1701 MHz, by load".
struct CpuClock;

impl display::metrics::Metric for CpuClock {
    fn label(&self) -> &'static str {
        "Clock"
    }
    fn interval_ms(&self) -> u64 {
        500
    }
    fn sample(&mut self, _cx: &display::metrics::Ctx) -> Option<display::metrics::Field> {
        let (cur, max, _) = cpufreq::status()?;
        Some(display::metrics::Field::bar(format!("{cur} MHz"), cur as f64 / max.max(1) as f64))
    }
}

/// Start whatever input sources this machine has. Never fatal: an appliance
/// with no keyboard still streams.
fn spawn_input(shared: Arc<HudShared>, ui_tx: std::sync::mpsc::Sender<UiMsg>) {
    pointer::load();
    volume::load();
    kbdlight::start();
    if let Ok(path) = std::env::var("MRS_INPUT_FIFO") {
        spawn_fifo_input(path, Arc::clone(&shared), ui_tx.clone());
    }
    spawn_keyboard(Arc::clone(&shared), ui_tx.clone());
    #[cfg(target_os = "netbsd")]
    std::thread::spawn(move || match input::Mouse::open() {
        Ok(mut m) => {
            log::info!("[MRS 12m] {} opened: touchpad and mouse input", input::Mouse::PATH);
            loop {
                match m.read(std::time::Duration::from_millis(250)) {
                    Ok(ev) => handle_mouse(&ev, &ui_tx),
                    Err(e) => {
                        log::warn!("[MRS 12m] pointer read failed ({e}); pointer input stops");
                        return;
                    }
                }
            }
        }
        Err(e) => log::info!("[MRS 12m] no pointer device ({e})"),
    });
    #[cfg(not(target_os = "netbsd"))]
    let _ = ui_tx;
}

/// Synthetic input from a file or FIFO, for tests and for driving the standby
/// screen on a host. One event per line:
/// `key down|up <hex usage>`, `rel <dx> <dy>`, `btn <n> down|up`, `wheel <n>`.
fn spawn_fifo_input(path: String, shared: Arc<HudShared>, ui_tx: std::sync::mpsc::Sender<UiMsg>) {
    std::thread::spawn(move || {
        use std::io::BufRead;
        use std::os::unix::fs::FileTypeExt;
        let mut router = input::Router::default();
        loop {
            let Ok(f) = std::fs::File::open(&path) else {
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            };
            let is_fifo = f.metadata().map(|m| m.file_type().is_fifo()).unwrap_or(false);
            log::info!("[MRS 12f] reading synthetic input from {path}");
            let mut rd = std::io::BufReader::new(f);
            let mut line = String::new();
            loop {
                line.clear();
                match rd.read_line(&mut line) {
                    // A regular file is tailed; a FIFO at EOF has lost its
                    // writer and is reopened.
                    Ok(0) if is_fifo => break,
                    Ok(0) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
                let line = line.trim();
                let w: Vec<&str> = line.split_whitespace().collect();
                match w.as_slice() {
                    ["key", dir, code] => {
                        if let Ok(c) = i32::from_str_radix(code.trim_start_matches("0x"), 16) {
                            let ty = if *dir == "down" { input::EV_KEY_DOWN } else { input::EV_KEY_UP };
                            handle_key(&mut router, ty, c, &shared, &ui_tx, &|_| {});
                        }
                    }
                    ["rel", dx, dy] => {
                        if let (Ok(dx), Ok(dy)) = (dx.parse::<i32>(), dy.parse::<i32>()) {
                            handle_mouse(&[(input::EV_DELTA_X, dx), (input::EV_DELTA_Y, -dy)], &ui_tx);
                        }
                    }
                    ["btn", n, dir] => {
                        if let Ok(n) = n.parse::<i32>() {
                            let ty = if *dir == "down" { input::EV_MOUSE_DOWN } else { input::EV_MOUSE_UP };
                            handle_mouse(&[(ty, n)], &ui_tx);
                        }
                    }
                    ["wheel", n] => {
                        if let Ok(n) = n.parse::<i32>() {
                            handle_mouse(&[(input::EV_DELTA_Z, n)], &ui_tx);
                        }
                    }
                    [] => {}
                    _ => log::warn!("[MRS 12f] ignoring input line {line:?}"),
                }
            }
        }
    });
}

/// The keyboard, as wscons events where the machine has wscons, else the old
/// CapsLock-LED polling (HUD toggle only).
#[cfg(target_os = "netbsd")]
fn spawn_keyboard(shared: Arc<HudShared>, ui_tx: std::sync::mpsc::Sender<UiMsg>) {
    std::thread::spawn(move || {
        // Key events first: they are the only route to the brightness keys, to
        // forwarding, and the only CapsLock route that works on the appliance.
        #[cfg(target_os = "netbsd")]
        match display::keys::Keyboard::open() {
            Ok(kbd) => return run_keyboard(kbd, &shared, &ui_tx),
            Err(e) => log::info!(
                "[MRS 12k] {} not usable for key events ({e}); falling back to the CapsLock LED",
                display::keys::Keyboard::PATH
            ),
        }
        let _ = &ui_tx;
        use display::hotkey::{Hotkey, LockState, UhidLock};
        // uhid first, then wscons: the Apple keyboard on the appliance refuses
        // GET_REPORT, but wskbd keeps the console's CapsLock LED state anyway.
        let found: Result<(Box<dyn LockState + Send>, String), String> =
            match UhidLock::discover(16) {
                Ok(dev) => {
                    let label = dev.label().to_string();
                    Ok((Box::new(dev), label))
                }
                #[cfg(target_os = "netbsd")]
                Err(uhid) => match display::hotkey::WskbdLock::discover() {
                    Ok(dev) => {
                        log::info!("[MRS 12c] uhid has no readable CapsLock ({uhid}); using wscons");
                        let label = dev.label().to_string();
                        Ok((Box::new(dev), label))
                    }
                    Err(wskbd) => Err(format!("{uhid}; {wskbd}")),
                },
                #[cfg(not(target_os = "netbsd"))]
                Err(uhid) => Err(uhid),
            };
        let mut hotkey = match found {
            Ok((dev, label)) => {
                log::info!("[MRS 12c] CapsLock hotkey watching {label}");
                Hotkey::new(dev, std::time::Instant::now())
            }
            Err(e) => {
                log::info!(
                    "[MRS 12c] no CapsLock hotkey ({e}); the overlay will not appear by itself. \
                     Start with --hud on."
                );
                return;
            }
        };
        loop {
            let now = std::time::Instant::now();
            if hotkey.due(now) {
                let visible = &shared.visible;
                let mut flip = || {
                    let was = visible.swap(
                        !visible.load(std::sync::atomic::Ordering::Relaxed),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    log::info!("[MRS 12d] CapsLock: HUD {}", if was { "off" } else { "on" });
                };
                hotkey.poll(now, &mut flip);
            }
            std::thread::sleep(
                hotkey
                    .wait(std::time::Instant::now())
                    .max(std::time::Duration::from_millis(20)),
            );
        }
    });
}

/// Off-target there is no appliance keyboard; `MRS_INPUT_FIFO` is the way in.
#[cfg(not(target_os = "netbsd"))]
fn spawn_keyboard(_shared: Arc<HudShared>, _ui_tx: std::sync::mpsc::Sender<UiMsg>) {
    log::info!("[MRS 12c] no keyboard reader on this platform; use MRS_INPUT_FIFO to inject events");
}

/// `WSKBD_TYPE_ADB` from dev/wscons/wsconsio.h.
#[cfg(target_os = "netbsd")]
const WSKBD_TYPE_ADB: u32 = 11;

/// Keyboard events in; UI keys, forwarded keys and local hotkeys out. Returns
/// when the keyboard goes away.
#[cfg(target_os = "netbsd")]
fn run_keyboard(
    mut kbd: display::keys::Keyboard,
    shared: &HudShared,
    ui_tx: &std::sync::mpsc::Sender<UiMsg>,
) {
    use std::sync::atomic::Ordering::Relaxed;
    log::info!(
        "[MRS 12c] keys: CapsLock = HUD (and still Caps on a cloned Mac); with the HUD up F1/F2 = panel backlight, Shift+F1/F2 = image brightness, F7 = details; F5/F6 = keyboard light where there is one, with Shift automatic"
    );
    kbd.set_caps_led(shared.visible.load(Relaxed));
    let mut router = input::Router::default();
    loop {
        let events = match kbd.read(router.wait(std::time::Instant::now())) {
            Ok(ev) => ev,
            Err(e) => {
                log::warn!("[MRS 12k] keyboard read failed ({e}); keys stop");
                return;
            }
        };
        for (ty, v) in events {
            log::debug!("[MRS 12k] key event type {ty} code {v:#04x}");
            // ADB keyboards (PowerBook/iBook/PowerMac G3-G4) report Mac virtual
            // key codes, not USB usages; translate so everything downstream
            // speaks HID. Their Caps Lock is a physical latch that reports a
            // "down" when it engages and an "up" when it releases, and each of
            // those is one toggle.
            let (ty, v) = if kbd.kind == WSKBD_TYPE_ADB {
                match u8::try_from(v).ok().and_then(mrs_common::input::keymap::mac_to_hid) {
                    Some(h) if h == input::usage::CAPS_LOCK as u16 => (input::EV_KEY_DOWN, h as i32),
                    Some(h) => (ty, h as i32),
                    None => continue,
                }
            } else {
                (ty, v)
            };
            handle_key(&mut router, ty, v, shared, ui_tx, &|on| kbd.set_caps_led(on));
        }
        if let Some(out) = router.tick(std::time::Instant::now()) {
            dispatch(vec![out], shared, ui_tx, &|on| kbd.set_caps_led(on));
        }
    }
}

// ---------------------------------------------------------------------------
// Panel power for the standby screen.
// ---------------------------------------------------------------------------

/// Turn the panel as dark as this machine allows: DPMS if the driver takes it,
/// backlight to 0 regardless, and a black frame where neither is available.
fn blank_panel(
    display: &mut dyn Display,
    cv: &mut ui::canvas::Canvas,
    saved_backlight: &mut Option<u32>,
) {
    let dpms = display.set_power(false);
    kbdlight::dark(true);
    *saved_backlight = panel::get().ok();
    let _ = panel::set(0);
    if !dpms {
        cv.clear(ui::canvas::BLACK);
        let _ = display.present(&cv.px, cv.w, cv.h);
    }
    log::info!(
        "[MRS 30] panel blanked (dpms {}, backlight {:?} -> 0)",
        if dpms { "ok" } else { "unavailable" },
        saved_backlight
    );
}

fn wake_panel(display: &mut dyn Display, saved_backlight: &mut Option<u32>) {
    display.set_power(true);
    kbdlight::dark(false);
    if let Some(v) = saved_backlight.take() {
        let _ = panel::set(v);
    }
    log::info!("[MRS 30] panel awake");
}

fn main() {
    bootmark::mark("mrsd: start");
    // /etc/rc runs this before anything else of ours: no logger, no display.
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--setup") {
        std::process::exit(setup::main(&args.next().unwrap_or_default()));
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let o = parse_args();
    if let Some(path) = &o.decode_file {
        decode_file(path);
    }
    log::info!(
        "[MRS 10] client started: server={:?} serve={:?} display={} source={} {}x{}@{}",
        o.server,
        o.serve,
        o.display,
        o.source,
        o.width,
        o.height,
        o.fps
    );

    log::info!("[MRS 10c] cpu: {}", cpu::summary());

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Claim first of all: before the server is dialled, before the keyboard is
    // taken, before the framebuffer is mapped. Exit status 3 tells the rc.local
    // supervisor that this was a duplicate, not a crash, so it backs off.
    if let Err(e) = claim_display(&o.display) {
        eprintln!("{e}");
        std::process::exit(EXIT_ALREADY_RUNNING);
    }

    // On a single core an ssh login held up the picture for 0.4 s. -10 is not enough against that, and
    // below -17 nobody else would get the CPU should this process ever spin (sched_4bsd's resetpriority).
    #[cfg(target_os = "netbsd")]
    if std::thread::available_parallelism().map_or(false, |n| n.get() == 1) {
        extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        unsafe { setpriority(0, 0, -17) }; // 0, 0: this process
    }

    let saved = || std::fs::read_to_string(IMAGE_BRIGHTNESS_FILE).ok()?.trim().parse::<f64>().ok().map(|m| m / 1000.0);
    if let Some(v) = o.brightness.or_else(saved) {
        let milli = source::remote::set_image_brightness(v);
        log::info!(
            "[MRS 27] image brightness set to {:.0}% (streamed picture; the panel is separate)",
            milli as f64 / 10.0
        );
    }
    if let Some(v) = o.panel_brightness {
        match panel::set(v) {
            Ok(took) => log::info!("[MRS 28] panel backlight set to {took}%"),
            Err(panel::Error::Unsupported(e)) => {
                log::info!("[MRS 28] panel backlight not set: {e}")
            }
            Err(e) => log::warn!("[MRS 28] panel backlight not set: {e}"),
        }
    }

    let uses_link = matches!(o.source.as_str(), "remote" | "auto");
    let linked = move || !uses_link || source::remote::link_up();

    if o.display_delay > 0 {
        log::info!(
            "[MRS 18] keeping text console for {} seconds before graphics",
            o.display_delay
        );
        std::thread::sleep(std::time::Duration::from_secs(o.display_delay));
    }

    // The HUD state always exists: the keyboard thread needs `visible` (it is
    // what "Caps is on" means) even when the overlay itself is disabled.
    let hud_enabled = !matches!(o.hud, HudMode::Off);
    let shared_state = Arc::new(HudShared {
        origin: std::time::Instant::now(),
        card: Default::default(),
        visible: std::sync::atomic::AtomicBool::new(matches!(o.hud, HudMode::On)),
        open: std::sync::atomic::AtomicBool::new(false),
        last_present_ms: crate::atomic64::AtomicU64::new(0),
    });
    // `Some` exactly when the overlay is enabled: the sampler, the overlay and
    // the heartbeat all hang off this one `Option` (see `take_report`).
    let shared: Option<Arc<HudShared>> = if hud_enabled {
        log::info!(
            "[MRS 12h] HUD {}: sampling every {HUD_SAMPLE_MS} ms (battery/temp every {ENVSTAT_MS} ms)",
            o.hud.label()
        );
        let sampler = Arc::clone(&shared_state);
        std::thread::spawn(move || hud_sampler(sampler));
        Some(Arc::clone(&shared_state))
    } else {
        log::info!("[MRS 12h] HUD off");
        None
    };
    let mut hud = shared.as_ref().map(|_| {
        display::hud::Hud::new().with_min_interval(std::time::Duration::from_millis(HUD_MIN_REDRAW_MS))
    });
    let mut hud_failed = false;
    if shared.is_none() {
        std::thread::spawn(heartbeat);
    }

    log::info!("[MRS 19] opening {} display", o.display);
    watchdog::start();
    let mut display = match build_display(&o.display) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let (nw, nh) = display.native_size().unwrap_or((o.width, o.height));
    log::info!("[MRS 19n] panel {nw}x{nh}");
    bootmark::mark("mrsd: display open");

    // The source connects (or listens) in the background and keeps trying forever; the
    // standby screen is what shows until it delivers a frame. Built after the display so
    // an appliance that waits to be pushed to advertises the panel's real size.
    let mut o = o;
    o.width = nw;
    o.height = nh;
    let mut source = match build_source(&o, stop.clone()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let serving = o.source != "test" && (o.serve.is_some() || o.server.is_none());
    let mut advertiser = bonjour::Advertiser::new();
    let mut last_advert: Option<std::time::Instant> = None;
    let mut lid = lid::Watch::default();
    cpufreq::start();

    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiMsg>();
    spawn_input(Arc::clone(&shared_state), ui_tx);

    let mut standby = ui::standby::Standby::new(
        ui::wifi::Wifi::start(ui::wifi::default_backend()),
        ui::sysinfo::Collector::start(),
        std::time::Instant::now(),
    );
    standby.open_from_env();
    ui::roam::start();
    let mut canvas = ui::canvas::Canvas::new(nw, nh);
    let mut saved_backlight: Option<u32> = None;
    let mut lid_exit: Option<(std::time::Instant, i32)> = None;
    let mut idle_backlight: Option<u32> = None;
    // A previous mrsd that was killed while the panel was blanked leaves the backlight at 0,
    // and nothing would ever turn it on again: start lit.
    if panel::get().ok() == Some(0) {
        let _ = panel::set(70);
        log::info!("[MRS 30] backlight was 0 (left blanked by a previous run): set to 70");
    }
    // Killed while dimmed: that level is not what the user chose.
    idle_backlight = std::fs::read_to_string(DIMMED_FROM).ok().and_then(|s| s.trim().parse().ok());
    if let Some(v) = undim(&mut idle_backlight) {
        log::info!("[MRS 30] the previous run left the panel dimmed: back to {v}");
    }
    let mut showing_stream = false;
    let mut last_linked = std::time::Instant::now();
    let mut last_redraw: Option<std::time::Instant> = None;

    let mut rendered = 0u64;
    // The last presented frame, kept so the HUD can be redrawn or removed while
    // no new frame is coming - a static Mac screen sends none, and neither does
    // a stall, which is exactly when the stall row matters.
    let mut last: Option<decoder::RgbFrame> = None;
    let mut hud_on_screen = false;
    // Over a picture in the overlay (`decoder::OVERLAY`): see-through but for the HUD. Empty: not on.
    let mut layer: Vec<u8> = Vec::new();
    let mut installing = false;
    // The frame (stream, seq) the panel shows with nothing drawn over it, if that is what it shows.
    let mut shown: Option<(u64, u32)> = None;
    while rendered < o.max_frames {
        watchdog::turn();
        let now = std::time::Instant::now();
        if linked() {
            last_linked = now;
        }
        // Leave the stream view once the link has been gone a moment (a blip
        // during a reconnect should not flash the standby screen).
        if showing_stream && !linked() && now.duration_since(last_linked) > LINK_DEBOUNCE {
            showing_stream = false;
            if let Some(mut old) = last.take() {
                old.rows = None; // may have the HUD drawn into it
                decoder::pool::give(old);
            }
            hud_on_screen = false;
            layer = Vec::new();
            if let Some(hud) = hud.as_mut() {
                hud.forget_under();
            }
            last_redraw = None;
            standby.touch(now);
            log::info!("[MRS 31] stream gone; showing the standby screen");
        }
        set_dest(if !showing_stream {
            input::Dest::Standby
        } else if source::remote::link_clone() {
            input::Dest::Clone
        } else {
            input::Dest::Extended
        });

        // Lid closed: soft sleep. The stream is dropped and the advert withdrawn, so the Mac
        // takes the screen away; the panel goes dark. Opening the lid brings all of it back.
        // The install screen keeps Macs away, and while it writes to the drive the lid waits too.
        if standby.installing() != installing {
            installing = !installing;
            source::remote::set_sleeping(installing);
        }
        if let Some(closed) = if standby.busy() { None } else { lid.poll(now) } {
            source::remote::set_sleeping(closed);
            if closed {
                advertiser = bonjour::Advertiser::new(); // kills dns-sd: a goodbye on the LAN
                if !standby.blanked() {
                    blank_panel(display.as_mut(), &mut canvas, &mut saved_backlight);
                    standby.set_blanked(true);
                }
                log::info!("[MRS 32] lid closed: sleeping (stream dropped, advert withdrawn)");
                lid_exit = lid::after_close(std::env::var("MRS_SUSPEND").ok().as_deref())
                    .map(|(wait, status)| (now + wait, status));
            } else {
                lid_exit = None;
                wake_panel(display.as_mut(), &mut saved_backlight);
                standby.set_blanked(false);
                standby.touch(now);
                last_redraw = None;
                last_advert = None;
                log::info!("[MRS 32] lid open: awake");
            }
        }
        if lid.closed() && !standby.busy() {
            if let Some((_, status)) = lid_exit.filter(|(at, _)| now >= *at) {
                // The next mrsd starts with whatever backlight it finds.
                if let Some(v) = saved_backlight.take() {
                    let _ = panel::set(v);
                }
                let what = if status == lid::EXIT_OFF { "switching off" } else { "suspending (S3)" };
                log::info!("[MRS 32] lid closed: {what} via rc");
                #[cfg(target_os = "netbsd")]
                crate::display::fb::release_and_exit(status);
                #[cfg(not(target_os = "netbsd"))]
                std::process::exit(status);
            }
            while ui_rx.try_recv().is_ok() {}
            std::thread::sleep(std::time::Duration::from_millis(250));
            continue;
        }

        if serving && last_advert.map_or(true, |t| now.duration_since(t) >= std::time::Duration::from_secs(2)) {
            last_advert = Some(now);
            let (name, ip, model) = standby.identity();
            // Nothing to dial until the machine has an address.
            if !ip.is_empty() {
                advertiser.update(bonjour::Service {
                    name,
                    port: o.serve.unwrap_or(DEFAULT_PORT),
                    width: nw,
                    height: nh,
                    fps: o.fps as u32,
                    ip,
                    model,
                });
            }
        }

        let wait = if showing_stream { IDLE_REPAINT } else { STANDBY_TICK.min(standby.redraw_interval()) };
        display.settle();
        let next = source.next_within(wait);
        let (mut frame, fresh) = match next {
            Ok(Some(f)) => (f, true),
            Ok(None) => break,
            Err(crate::source::SourceError::Closed) => break,
            Err(crate::source::SourceError::Idle) if !showing_stream => {
                standby.set_caps(shared_state.visible.load(std::sync::atomic::Ordering::Relaxed));
                standby_step(
                    &mut standby,
                    &mut canvas,
                    display.as_mut(),
                    &ui_rx,
                    &mut saved_backlight,
                    &mut last_redraw,
                    &mut idle_backlight,
                );
                continue;
            }
            Err(crate::source::SourceError::Idle) => {
                let showing = shared.as_ref().is_some_and(|s| s.showing());
                let due = showing != hud_on_screen
                    || (showing && hud.as_ref().is_some_and(|h| h.wants_redraw() || h.is_open() != shared_state.opened()));
                match last.take() {
                    Some(mut f) if due => {
                        if let Some(hud) = hud.as_mut().filter(|_| f.picture.is_none()) {
                            hud.restore_under(&mut f.data, f.width, f.height);
                        }
                        (f, false)
                    }
                    other => {
                        last = other;
                        continue;
                    }
                }
            }
            Err(e) => {
                log::error!("source error: {e}");
                break;
            }
        };
        if fresh && !showing_stream {
            showing_stream = true;
            shown = None;
            while ui_rx.try_recv().is_ok() {}
            if standby.blanked() {
                wake_panel(display.as_mut(), &mut saved_backlight);
                standby.set_blanked(false);
            }
            // Dimmed while it waited: only the standby screen would light it again.
            if let Some(v) = undim(&mut idle_backlight) {
                log::info!("[MRS 30] stream: panel back to {v}");
            }
            log::info!("[MRS 17] first decoded frame received ({}x{}); leaving standby", frame.width, frame.height);
        }
        while ui_rx.try_recv().is_ok() {}
        let w = frame.width;
        let h = frame.height;
        if fresh {
            if let Some(hud) = hud.as_mut() {
                // The outgoing frame is recycled as a picture, so take the box off it first.
                if let Some(old) = last.as_mut().filter(|f| hud_on_screen && f.picture.is_none()) {
                    hud.restore_under(&mut old.data, old.width, old.height);
                }
            }
            if let Some(shared) = shared.as_ref() {
                shared
                    .last_present_ms
                    .store(elapsed_ms(&shared.origin), std::sync::atomic::Ordering::Relaxed);
            }
        }
        // The overlay, when it is switched on. See `hud.rs` for why `compose`
        // runs on every frame and is not gated.
        let showing = shared.as_ref().is_some_and(|s| s.showing());
        // A decoder's picture goes to the overlay; the box is drawn into a layer above it, and only
        // when it changes.
        let mut layer_rows = 0;
        if frame.picture.is_some() {
            if layer.is_empty() {
                layer = OVERLAY_KEY.repeat(nw * nh);
                layer_rows = nh;
                hud_on_screen = false;
            }
            let redraw = showing != hud_on_screen
                || (showing && hud.as_ref().is_some_and(|h| h.wants_redraw() || h.is_open() != shared_state.opened()));
            if let Some(hud) = hud.as_mut().filter(|_| redraw) {
                layer_rows = layer_rows.max(hud.rows());
                hud.restore_under(&mut layer, nw, nh);
                if showing {
                    let card = Arc::clone(&shared_state.card.lock().unwrap_or_else(|p| p.into_inner()));
                    hud.set_open(shared_state.opened());
                    hud.compose(&mut layer, nw, nh, &card);
                    layer_rows = layer_rows.max(hud.rows());
                }
            }
        } else {
            layer = Vec::new(); // the frame covers it
        }
        if showing && frame.picture.is_none() {
            if let (Some(hud), Some(shared)) = (hud.as_mut(), shared.as_ref()) {
                let card = Arc::clone(&shared.card.lock().unwrap_or_else(|p| p.into_inner()));
                hud.set_open(shared.opened());
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hud.compose(&mut frame.data, w, h, &card)
                }));
                if outcome.is_err() {
                    hud_failed = true;
                }
            }
        }
        if hud_failed && hud.take().is_some() {
            frame.rows = None; // half a box may be in it
            log::warn!("[MRS 60] HUD failed; turning it off. Streaming is unaffected.");
        }
        let t_present = std::time::Instant::now();
        let overlay = showing && hud.is_some();
        let result = match (&frame.rows, shown) {
            _ if frame.picture.is_some() => display.present_picture(
                frame.picture.as_ref().expect("just checked"), (layer_rows > 0).then_some((&layer, layer_rows))),
            (Some(rows), Some((stream, seq))) if !overlay && rows.stream == stream => {
                display.present_changed(&frame.data, w, h, &|y| rows.changed_at[y / 2] > seq)
            }
            _ => display.present(&frame.data, w, h),
        };
        shown = match (&result, &frame.rows) {
            (Ok(()), Some(rows)) if !overlay => Some((rows.stream, rows.seq)),
            _ => None,
        };
        if let Err(e) = result {
            log::warn!("present: {e}");
        }
        hud_on_screen = overlay;
        if let Some(old) = last.replace(frame) {
            decoder::pool::give(old);
        }
        if !fresh {
            // An idle repaint is not a rendered frame.
            continue;
        }
        timing::record_present(t_present.elapsed().as_nanos() as u64);
        rendered += 1;
        timing::record_rendered();
        if rendered % 100 == 0 && shared.is_none() {
            // Only when the HUD is off: `take_report` resets what it reads, so
            // this and the sampler cannot both drain the same counters.
            log::info!("rendered {rendered} frame(s)");
            let r = timing::take_report();
            let (sc, smean, smed, sp95) = r.some;
            let (nc, nmean, _nmed, _np95) = r.none;
            log::info!(
                "decode calls {}: Some={sc} (mean {smean:.1} ms, median {smed:.1}, p95 {sp95:.1}), \
                 None={nc} (mean {nmean:.1} ms), Err={}  |  present {:.1} ms, dropped {}, late {}  |  \
                 {:.1} kB per decoded frame  |  DECODING={}",
                r.calls, r.err, r.present_ms, r.dropped, r.late, r.kbytes_per_frame,
                if r.decoding { "yes" } else { "NO - nothing is being decoded" }
            );
            if !r.decoding {
                log::warn!(
                    "no picture was produced in this window; a presented frame is not \
                     evidence of decoding"
                );
            }
        }
    }
    log::info!("rendered {rendered} frame(s); shutting down");
    source.close();
}

/// B, G, R, X of the pixels an overlay picture shows through (`KEY` in native/nv.c). The UI has 255 last.
const OVERLAY_KEY: [u8; 4] = [1, 0, 1, 0];
/// How often the render loop wakes while the standby screen is up: fast enough
/// that typing a password feels immediate.
/// The panel's brightness while the standby screen is idle, as a share of what it was.
const IDLE_DIM_PERCENT: u32 = 30;
/// The level before the idle dim, for a restart in the middle of it.
const DIMMED_FROM: &str = "/var/run/mrsd-dimmed-from";

/// End the idle dim, if there is one: the level the panel went back to.
fn undim(idle_backlight: &mut Option<u32>) -> Option<u32> {
    let v = idle_backlight.take()?;
    let _ = panel::set(v);
    let _ = std::fs::remove_file(DIMMED_FROM);
    Some(v)
}
const STANDBY_TICK: std::time::Duration = std::time::Duration::from_millis(50);
/// How long the link may be down before the stream view gives way to standby.
const LINK_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(1500);

/// One pass of the standby screen: input, blanking, redraw.
fn standby_step(
    standby: &mut ui::standby::Standby,
    cv: &mut ui::canvas::Canvas,
    display: &mut dyn Display,
    ui_rx: &std::sync::mpsc::Receiver<UiMsg>,
    saved_backlight: &mut Option<u32>,
    last_redraw: &mut Option<std::time::Instant>,
    idle_backlight: &mut Option<u32>,
) {
    let now = std::time::Instant::now();
    let mut redraw = last_redraw.is_none();
    while let Ok(msg) = ui_rx.try_recv() {
        if standby.activity(now) {
            // The first touch only wakes the panel; it is not a keystroke.
            wake_panel(display, saved_backlight);
            standby.set_blanked(false);
            redraw = true;
            continue;
        }
        if let UiMsg::Key(k) = msg {
            standby.key(k);
        }
        redraw = true;
    }
    if standby.should_blank(now) {
        blank_panel(display, cv, saved_backlight);
        standby.set_blanked(true);
        return;
    }
    if standby.blanked() {
        return;
    }
    standby.tick(now);
    // Idle view: dim the panel (the backlight is the biggest draw left); the first touch
    // ends idle and puts it back.
    if standby.is_idle(now) {
        if idle_backlight.is_none() {
            // 0 is a panel that is off (blanked), not a level to dim from.
            if let Ok(v) = panel::get().map_err(|_| ()).and_then(|v| if v > 0 { Ok(v) } else { Err(()) }) {
                *idle_backlight = Some(v);
                let _ = std::fs::write(DIMMED_FROM, v.to_string());
                let _ = panel::set((v * IDLE_DIM_PERCENT / 100).max(1));
                log::info!("[MRS 30] idle: panel dimmed {v} -> {}", (v * IDLE_DIM_PERCENT / 100).max(1));
            }
        }
    } else if let Some(v) = undim(idle_backlight) {
        log::info!("[MRS 30] active: panel back to {v}");
    }
    if redraw || last_redraw.map_or(true, |t| now.duration_since(t) >= standby.redraw_interval()) {
        let link = ui::standby::LinkInfo {
            serving: source::remote::link_serving(),
            connected: source::remote::link_up(),
            server: {
                let p = source::remote::link_peer();
                if p.is_empty() { source::remote::link_target() } else { p }
            },
        };
        standby.render(cv, now, &link);
        let drawn = now.elapsed();
        let shown = match (&standby.touched, last_redraw.is_some()) {
            (Some(rows), true) => display.present_changed(&cv.px, cv.w, cv.h, &|y| rows.contains(&y)),
            _ => display.present(&cv.px, cv.w, cv.h),
        };
        if let Err(e) = shown {
            log::warn!("present: {e}");
        }
        log::debug!("standby: drawn in {drawn:.1?}, on screen after {:.1?}", now.elapsed());
        bootmark::mark(if standby.booting() { "mrsd: boot screen shown" } else { "mrsd: standby screen shown" });
        *last_redraw = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(some: u64, mean: f64, present: f64) -> Window {
        Window {
            calls: some + 1,
            some,
            none: 1,
            some_mean: mean,
            some_p95: mean * 2.0,
            present_ms: present,
            mean_n: some,
            ..Default::default()
        }
    }

    /// The heartbeat must still describe ten seconds after the sampler has
    /// chopped them into two-second pieces, or the log line becomes a report
    /// about whatever the last chunk happened to contain.
    #[test]
    fn merge_sums_counts() {
        let mut acc = Window::default();
        for _ in 0..20 {
            acc.merge(&short(30, 2.0, 7.0));
        }
        assert_eq!(acc.some, 600);
        assert_eq!(acc.calls, 620);
        assert_eq!(acc.none, 20);
    }

    #[test]
    fn merge_weights_means_by_frame_count() {
        // 15 frames at 1ms then 15 at 9ms is 5ms overall, not the mean of the two
        // window means and not the last one.
        let mut acc = Window::default();
        acc.merge(&short(15, 1.0, 1.0));
        acc.merge(&short(15, 9.0, 9.0));
        assert!((acc.some_mean - 5.0).abs() < 1e-9, "{}", acc.some_mean);
        assert!((acc.present_ms - 5.0).abs() < 1e-9, "{}", acc.present_ms);
    }

    #[test]
    fn merge_takes_the_worst_window_not_the_average() {
        // A p95 pooled over ten seconds would be dragged down by the nine
        // healthy ones. The point of the number is the bad one.
        let mut acc = Window::default();
        for _ in 0..19 {
            acc.merge(&short(30, 2.0, 7.0));
        }
        acc.merge(&short(30, 40.0, 7.0));
        assert!((acc.some_p95 - 80.0).abs() < 1e-9, "{}", acc.some_p95);
        // The median is not mergeable, so the most recent window's is used.
        assert_eq!(acc.some_median, 0.0);
    }

    #[test]
    fn merge_of_nothing_stays_zero() {
        let mut acc = Window::default();
        acc.merge(&Window::default());
        assert_eq!(acc.some_mean, 0.0);
        assert_eq!(acc.present_ms, 0.0);
    }
}
