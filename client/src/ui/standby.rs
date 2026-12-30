//! Standby screen state, input handling and rendering.

use std::time::{Duration, Instant};

use super::boot::{self, LogView};
use super::canvas::{dim, rgb, units, Canvas, Color, BLACK};
use super::install::{self, Installer, Stick, StickWatch};
use super::demo::Demo;
use super::keycap::{self, hint, Hint};
use super::keymap::UiKey;
use super::names::{name_for, MachineName};
use super::sysinfo::{Collector, Info};
use super::tailscale::{self, Ts, TsSnapshot, TsState};
use super::wifi::{psk_ok, LinkState, Network, Wifi, WifiSnapshot};

/// No input for this long and the panel goes dark.
pub const BLANK_AFTER: Duration = Duration::from_secs(5 * 60);
/// Seconds between burn-in shifts of the composition.
const DRIFT_STEP: u64 = 30;
const RESCAN_EVERY: Duration = Duration::from_secs(30);

const FG: Color = rgb(200, 200, 210);
const DIM: Color = rgb(120, 120, 132);
const FAINT: Color = rgb(60, 60, 70);
const OK: Color = rgb(80, 200, 110);
const WARN: Color = rgb(255, 176, 0);
const NO_WPA: &str = "This card cannot do WPA";
const SEL: Color = rgb(255, 255, 255);
/// QR codes are read dark-on-light, whatever the screen's theme.
const QR_LIGHT: Color = rgb(235, 235, 235);
const QR_DARK: Color = rgb(0, 0, 0);

/// What the network link to the Mac looks like, for the info box.
#[derive(Debug, Clone, Default)]
pub struct LinkInfo {
    /// This appliance waits to be pushed to (the Mac app turns it on), so "nothing connected"
    /// is the normal idle state and not a search.
    pub serving: bool,
    pub connected: bool,
    pub server: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    List,
    /// `known_secured`: false for a typed-in network, where an empty password
    /// means "open network".
    Password { ssid: String, known_secured: bool, show: bool },
    Manual,
}

/// The right-hand panel shows one of these; Tab switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Wifi,
    Tailscale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TsMode {
    List,
    /// Typing an auth key.
    Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TsAction {
    TurnOn,
    TurnOff,
    LoginKey,
    LoginLink,
    Logout,
}

fn ts_items(s: &TsSnapshot) -> Vec<(TsAction, &'static str)> {
    match s.state {
        TsState::NotInstalled => vec![],
        TsState::Off => vec![(TsAction::TurnOn, "Turn on")],
        TsState::Starting => vec![(TsAction::TurnOff, "Turn off")],
        TsState::NeedsLogin => vec![
            (TsAction::LoginKey, "Log in with a key..."),
            (TsAction::LoginLink, "Log in with a link"),
            (TsAction::TurnOff, "Turn off"),
        ],
        TsState::Running => vec![(TsAction::Logout, "Log out"), (TsAction::TurnOff, "Turn off")],
    }
}

/// The help screen goes away by itself after this long.
const HELP_FOR: Duration = Duration::from_secs(120);
const SCROLLER: &str = "MACREMOTESCREEN   ...   OLD MACS NEVER DIE, THEY JUST BECOME DISPLAYS   ...   NO VSYNC, NO GPU, NO PROBLEM   \
    ...   CODE: ZSOMBOR PAROCZI   ...   GREETINGS TO EVERY MACBOOK, IBOOK AND POWERBOOK STILL GLOWING IN THE DARK   ...   \
    WRAP!";

pub struct Standby {
    wifi: Wifi,
    ts: Ts,
    page: Page,
    ts_mode: TsMode,
    ts_sel: usize,
    sys: Collector,
    mode: Mode,
    sel: usize,
    input: String,
    last_input: Instant,
    start: Instant,
    next_scan: Instant,
    blanked: bool,
    message: Option<String>,
    blank_after: Duration,
    name: Option<(String, MachineName)>,
    /// Still on the boot screen (until an address arrives, or it times out).
    booting: bool,
    show_log: bool,
    /// The help and about screen, and its backdrop since when.
    help: bool,
    demo: Option<(Instant, Demo)>,
    /// The CPU cannot repaint the screen at speed: on the help page only a strip moves.
    slow: bool,
    /// Then the page without the strip, and what it says.
    still: Option<(String, Vec<u8>)>,
    /// The rows the last `render` can have changed, if it knows.
    pub touched: Option<std::ops::Range<usize>>,
    log: LogView,
    log_page: usize,
    /// CapsLock (the HUD) is on: keep the full view, never go idle.
    caps: bool,
    /// 0 = full view, 1 = idle (panels hidden, the name block in the middle); moves smoothly.
    idle_anim: f32,
    anim_at: Instant,
    /// The install / update screen, while it is open.
    install: Option<Installer>,
    /// Running from a USB stick, which can be installed on the Mac.
    on_usb: bool,
    sticks: StickWatch,
    /// The stick whose update was offered, so "not now" holds until it is pulled out.
    offered: Option<Stick>,
}

/// No touch and no key for this long: hide the panels and float the name block to the middle.
const IDLE_AFTER: Duration = Duration::from_secs(30);
const IDLE_SLIDE: f32 = 0.6; // seconds
/// The light sweep over the name: once a minute, for this long.
const SHEEN_EVERY: u64 = 60;
const SHEEN_FOR: f32 = 2.2;

impl Standby {
    pub fn new(wifi: Wifi, sys: Collector, now: Instant) -> Self {
        let blank_after = std::env::var("MRS_BLANK_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(BLANK_AFTER, Duration::from_secs);
        Standby {
            wifi,
            ts: Ts::start(tailscale::default_backend()),
            page: Page::Wifi,
            ts_mode: TsMode::List,
            ts_sel: 0,
            sys,
            mode: Mode::List,
            sel: 0,
            input: String::new(),
            last_input: now,
            start: now,
            next_scan: now,
            blanked: false,
            message: None,
            blank_after,
            name: None,
            // Straight to the name page: the name no longer waits for an address (it comes
            // from the machine's SMBIOS id) and the page says "no network yet" on its own.
            // MRS_BOOT_SCREEN=1 brings the old sweep-bar screen back.
            booting: std::env::var("MRS_BOOT_SCREEN").map_or(false, |v| v == "1"),
            show_log: false,
            help: false,
            demo: None,
            slow: cfg!(target_arch = "powerpc"),
            still: None,
            touched: None,
            log: LogView::new(),
            caps: false,
            idle_anim: 0.0,
            anim_at: now,
            log_page: 20,
            install: None,
            on_usb: install::on_usb(),
            sticks: StickWatch::start(),
            offered: None,
        }
    }

    /// (machine name, address, model) - what the Mac's menu shows and what to dial.
    pub fn identity(&self) -> (String, String, String) {
        let info = self.sys.snapshot();
        let ip = info.primary_ip();
        (name_for(info.name_key(&ip), &info.model).text(), ip, info.model)
    }

    pub fn booting(&self) -> bool {
        self.booting
    }

    pub fn showing_log(&self) -> bool {
        self.show_log
    }

    /// `MRS_PAGE=help`: start on the help page, to time or photograph it without a keyboard.
    pub fn open_from_env(&mut self) {
        if std::env::var("MRS_PAGE").as_deref() == Ok("help") {
            (self.booting, self.help) = (false, true);
            self.demo = Some((Instant::now(), Demo::new(SCROLLER)));
        }
    }

    /// How often the screen wants repainting: the boot bar animates, the rest
    /// only drifts.
    pub fn redraw_interval(&self) -> Duration {
        if let Some(i) = &self.install {
            return i.redraw_interval();
        }
        if self.help {
            Duration::from_millis(if self.slow { 40 } else { 25 })
        } else if self.booting && !self.show_log {
            Duration::from_millis(80)
        } else if self.show_log {
            Duration::from_millis(1000)
        } else if self.page == Page::Tailscale && self.ts.snapshot().busy {
            Duration::from_millis(100) // the working spinner moves
        } else if self.moving(Instant::now()) {
            Duration::from_millis(50) // sliding to/from idle, or the light sweep
        } else if self.idle(Instant::now()) {
            Duration::from_millis(1000) // only the heartbeat dot changes: wake the CPU less
        } else {
            Duration::from_millis(500)
        }
    }

    /// The install screen is up: no Mac may take the screen over.
    pub fn installing(&self) -> bool {
        self.install.is_some()
    }

    /// A drive is being written: no sleep, no blanking.
    pub fn busy(&self) -> bool {
        self.install.as_ref().is_some_and(|i| i.working())
    }

    /// The HUD / CapsLock state, from the input side.
    pub fn set_caps(&mut self, on: bool) {
        self.caps = on;
    }

    fn idle(&self, now: Instant) -> bool {
        !self.caps && self.install.is_none() && now.duration_since(self.last_input) >= IDLE_AFTER
    }

    /// Seconds into the current light sweep, if one is running.
    fn sheen_at(&self, now: Instant) -> Option<f32> {
        let t = now.duration_since(self.start);
        let into = (t.as_secs() % SHEEN_EVERY) as f32 + t.subsec_millis() as f32 / 1000.0;
        (t.as_secs() >= SHEEN_EVERY / 2 && into < SHEEN_FOR).then_some(into)
    }

    /// The idle view is up (no input for IDLE_AFTER, CapsLock off): the panel can dim.
    pub fn is_idle(&self, now: Instant) -> bool {
        self.idle(now)
    }

    /// Something on screen is animating and wants a fast redraw.
    fn moving(&self, now: Instant) -> bool {
        let target = if self.idle(now) { 1.0 } else { 0.0 };
        (self.idle_anim - target).abs() > 0.001 || self.sheen_at(now).is_some()
    }

    pub fn blanked(&self) -> bool {
        self.blanked
    }

    pub fn set_blanked(&mut self, b: bool) {
        self.blanked = b;
    }

    /// Reset the inactivity timer, e.g. when the stream ends and this screen
    /// comes back.
    pub fn touch(&mut self, now: Instant) {
        self.last_input = now;
        self.next_scan = now;
    }

    pub fn should_blank(&self, now: Instant) -> bool {
        !self.blanked && !self.busy() && now.duration_since(self.last_input) >= self.blank_after
    }

    /// Any input. Returns `true` if it only woke the panel (swallow the key).
    pub fn activity(&mut self, now: Instant) -> bool {
        self.last_input = now;
        self.next_scan = self.next_scan.max(now);
        self.blanked
    }

    /// Periodic work. Returns true when a redraw is worthwhile.
    pub fn tick(&mut self, now: Instant) -> bool {
        // A stick with another build was plugged into a Mac that runs from its own drive.
        let stick = self.sticks.other_build();
        if stick != self.offered {
            if stick.is_none() {
                if self.install.as_ref().is_some_and(|i| i.is_offer()) {
                    self.install = None;
                }
                self.offered = None;
            } else if self.install.is_none() {
                self.offered = stick.clone();
                self.install = stick.map(Installer::offer);
                self.last_input = now;
            }
        }
        if self.help && now.duration_since(self.last_input) >= HELP_FOR {
            self.help = false; // back to the name when nobody is reading
        }
        if !self.help {
            self.demo = None;
        }
        if self.blanked {
            return false;
        }
        if self.booting && !self.show_log {
            let e = now.duration_since(self.start);
            if e >= boot::MIN_BOOT && (!self.sys.snapshot().primary_ip().is_empty() || e >= boot::MAX_BOOT) {
                self.booting = false;
                self.last_input = now;
                self.next_scan = now;
            }
        }
        if self.booting {
            return true;
        }
        if now >= self.next_scan {
            self.next_scan = now + RESCAN_EVERY;
            if self.mode == Mode::List && !matches!(self.wifi.snapshot().state, LinkState::Connecting(_)) {
                self.wifi.scan();
            }
        }
        true
    }

    pub fn key(&mut self, k: UiKey) {
        self.message = None;
        if let Some(i) = self.install.as_mut() {
            if i.key(k) {
                self.install = None;
            }
            return;
        }
        if self.show_log {
            match k {
                UiKey::Shift | UiKey::Esc => self.show_log = false,
                other => self.log.key(other, self.log_page),
            }
            return;
        }
        // Help: any key closes it, and one that means something then does it.
        if self.help {
            self.help = false;
            if matches!(k, UiKey::Char('h' | 'H') | UiKey::Esc | UiKey::Enter) {
                return;
            }
        } else if matches!(k, UiKey::Char('h' | 'H')) && !self.booting && self.at_list() {
            self.help = true;
            self.demo = Some((Instant::now(), Demo::new(SCROLLER)));
            return;
        }
        // Shift opens the boot log (dmesg and the appliance log): from the boot screen, and from
        // the name page now that it is the first thing shown - except while typing a password or
        // a network name, where Shift is a capital letter.
        if k == UiKey::Shift && (self.booting || (self.page != Page::Tailscale && matches!(self.mode, Mode::List))) {
            self.show_log = true;
            self.log.refresh(Instant::now());
            return;
        }
        if self.booting {
            return;
        }
        if self.page == Page::Tailscale {
            self.ts_key(k);
            return;
        }
        let snap = self.wifi.snapshot();
        match self.mode.clone() {
            Mode::List => {
                let rows = snap.networks.len() + 1; // + "Other network..."
                match k {
                    UiKey::Left => {
                        crate::pointer::step(-1);
                    }
                    UiKey::Right => {
                        crate::pointer::step(1);
                    }
                    UiKey::Tab => self.page = Page::Tailscale,
                    UiKey::Char('i' | 'I') if self.on_usb => self.install = Some(Installer::open()),
                    UiKey::Up => self.sel = self.sel.saturating_sub(1),
                    UiKey::Down => self.sel = (self.sel + 1).min(rows - 1),
                    UiKey::F7 => {
                        self.wifi.rescan();
                        self.next_scan = Instant::now() + RESCAN_EVERY;
                    }
                    UiKey::Enter => {
                        if snap.iface.is_none() {
                            self.message = Some("No WiFi adapter in this machine".into());
                        } else if self.sel >= snap.networks.len() {
                            self.input.clear();
                            self.mode = Mode::Manual;
                        } else {
                            let n = &snap.networks[self.sel];
                            if n.secured && snap.no_wpa() {
                                self.message = Some(NO_WPA.into());
                            } else if n.secured {
                                self.input.clear();
                                self.mode = Mode::Password { ssid: n.ssid.clone(), known_secured: true, show: false };
                            } else {
                                self.wifi.connect(&n.ssid, None);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Mode::Manual => match k {
                UiKey::Esc => self.mode = Mode::List,
                UiKey::Backspace => {
                    self.input.pop();
                }
                UiKey::Char(c) if self.input.len() < 32 && !c.is_control() => self.input.push(c),
                UiKey::Enter if !self.input.is_empty() => {
                    let ssid = std::mem::take(&mut self.input);
                    self.mode = Mode::Password { ssid, known_secured: false, show: false };
                }
                _ => {}
            },
            Mode::Password { ssid, known_secured, show } => match k {
                UiKey::Esc => {
                    self.input.clear();
                    self.mode = Mode::List;
                }
                UiKey::Tab => self.mode = Mode::Password { ssid, known_secured, show: !show },
                UiKey::Backspace => {
                    self.input.pop();
                }
                UiKey::Char(c) if self.input.len() < 63 && !c.is_control() => self.input.push(c),
                UiKey::Enter => {
                    let open = self.input.is_empty() && !known_secured;
                    let res = if open {
                        Ok(())
                    } else if snap.no_wpa() {
                        Err(NO_WPA.into())
                    } else {
                        psk_ok(&self.input)
                    };
                    match res {
                        Ok(()) => {
                            let psk = (!open).then(|| self.input.clone());
                            self.wifi.connect(&ssid, psk.as_deref());
                            self.input.clear();
                            self.mode = Mode::List;
                        }
                        Err(e) => self.message = Some(e),
                    }
                }
                _ => {}
            },
        }
    }

    /// Nothing is being typed: letters are commands.
    fn at_list(&self) -> bool {
        match self.page {
            Page::Wifi => self.mode == Mode::List,
            Page::Tailscale => self.ts_mode == TsMode::List,
        }
    }

    /// Name for this node on the tailnet: the machine's name, lower-cased with dashes.
    fn ts_hostname(&self) -> String {
        let n = self.name.as_ref().map(|(_, n)| n.text()).unwrap_or_else(|| "mrs".into());
        n.to_lowercase().replace(' ', "-")
    }

    fn ts_key(&mut self, k: UiKey) {
        let snap = self.ts.snapshot();
        match self.ts_mode {
            TsMode::List => {
                let items = ts_items(&snap);
                match k {
                    UiKey::Char('i' | 'I') if self.on_usb => self.install = Some(Installer::open()),
                    UiKey::Left => {
                        crate::pointer::step(-1);
                    }
                    UiKey::Right => {
                        crate::pointer::step(1);
                    }
                    UiKey::Tab | UiKey::Esc => self.page = Page::Wifi,
                    UiKey::Up => self.ts_sel = self.ts_sel.saturating_sub(1),
                    UiKey::Down => self.ts_sel = (self.ts_sel + 1).min(items.len().saturating_sub(1)),
                    UiKey::Enter => {
                        let Some((action, _)) = items.get(self.ts_sel).copied() else { return };
                        match action {
                            TsAction::TurnOn => self.ts.enable(&self.ts_hostname()),
                            TsAction::TurnOff => self.ts.disable(),
                            TsAction::LoginKey => {
                                self.input.clear();
                                self.ts_mode = TsMode::Key;
                            }
                            TsAction::LoginLink => self.ts.login(None, &self.ts_hostname()),
                            TsAction::Logout => self.ts.logout(),
                        }
                        self.ts_sel = 0;
                    }
                    _ => {}
                }
            }
            TsMode::Key => match k {
                UiKey::Esc => {
                    self.input.clear();
                    self.ts_mode = TsMode::List;
                }
                UiKey::Backspace => {
                    self.input.pop();
                }
                UiKey::Char(c) if self.input.len() < 160 && !c.is_control() => self.input.push(c),
                UiKey::Enter => {
                    let key = std::mem::take(&mut self.input);
                    if key.trim().is_empty() {
                        self.message = Some("Type the auth key (tskey-auth-...)".into());
                    } else {
                        self.ts.login(Some(key.trim()), &self.ts_hostname());
                        self.ts_mode = TsMode::List;
                    }
                }
                _ => {}
            },
        }
    }

    /// Slow drift of the whole composition, so no pixel stays lit in one place.
    /// A Lissajous path with coprime periods: it never retraces quickly.
    pub fn drift(&self, now: Instant, w: usize, h: usize) -> (i32, i32) {
        // Moves in steps of DRIFT_STEP seconds: a continuous creep shows up as the whole screen
        // twitching by a pixel every few seconds, a rare small shift does not.
        let t = (now.duration_since(self.start).as_secs() / DRIFT_STEP * DRIFT_STEP) as f64;
        // A few pixels are enough to keep any pixel from staying lit; more only makes the
        // margins look uneven (the panels would sit visibly off-centre most of the time).
        let ax = (w.min(h) / 96) as f64;
        let ay = (w.min(h) / 72) as f64;
        let x = ax * (t * std::f64::consts::TAU / 251.0).sin();
        let y = ay * (t * std::f64::consts::TAU / 173.0).sin();
        (x.round() as i32, y.round() as i32)
    }

    pub fn render(&mut self, cv: &mut Canvas, now: Instant, link: &LinkInfo) {
        self.touched = None;
        let still = self.still.take(); // only good while nothing else is drawn
        if let Some(i) = &self.install {
            i.render(cv, now);
            return;
        }
        if self.show_log {
            self.log.refresh(now);
            self.log_page = LogView::page_rows(cv);
            self.log.render(cv);
            return;
        }
        let info = self.sys.snapshot();
        if self.booting {
            let status = if info.primary_ip().is_empty() {
                "Starting network..."
            } else {
                "Connecting to the Mac..."
            };
            boot::render(cv, now.duration_since(self.start), status);
            return;
        }
        let snap = self.wifi.snapshot();
        let ip = info.primary_ip();
        if self.name.as_ref().map_or(true, |(i, _)| *i != ip) {
            self.name = Some((ip.clone(), name_for(info.name_key(&ip), &info.model)));
        }
        let name = self.name.as_ref().map(|(_, n)| n.clone()).unwrap();
        let (dx, dy) = self.drift(now, cv.w, cv.h);

        if self.help && self.slow {
            self.help_slow(cv, now, &info, link, &name, still);
            return;
        }
        cv.clear(BLACK);
        if self.help {
            if let Some((since, d)) = &self.demo {
                let u = (cv.h / 384).max(1).min((cv.w / 480).max(1));
                let sy = cv.h as i32 * 77 / 100;
                d.draw(cv, u, now.saturating_duration_since(*since).as_secs_f32(), name.rgb, sy);
            }
            self.help_page(cv, &info, link, &name.text());
            return;
        }
        let (w, h) = (cv.w as i32, cv.h as i32);
        let u = (cv.h / 384).max(1); // 2 at 768 rows
        let cx = w / 2 + dx;

        // --- the name, with its animal beside it --------------------------------
        let text = name.text();
        let sprite = super::sprite::for_animal(name.animal);
        // The animal gets a whole-pixel scale that makes it about 30% of the screen tall (and no
        // wider than a third of it); sprite + gap + name are then centred as one group.
        let sk = sprite.map_or(1, |s| ((h * 30 / 100 + s.h as i32 / 2) / s.h as i32).min((w / 3) / s.w as i32).clamp(1, 4));
        let sw = sprite.map_or(0, |s| s.w as i32 * sk);
        let sgap = if sprite.is_some() { units(24, u) } else { 0 };
        // As wide as fits, but no taller than the screen allows: on a 4:3 panel (the iBook's
        // 1024x768) the width alone gave a name that crowded the panels below.
        let ns = Canvas::fit_scale(&text, (cv.w * 85 / 100).saturating_sub((sw + sgap) as usize), (cv.h / 128).clamp(2, 16));
        let base_ny = h / 12 + dy;
        let nw = Canvas::text_width(&text, ns) as i32;
        let nh = 9 * ns as i32; // 7 rows plus the descenders of g j p q y
        let sub = if ip.is_empty() { format!("{}   no network yet", info.model) } else { format!("{}   {}", info.model, ip) };
        // The line under the name is smaller than it (at most half its scale) and shares its
        // column right of the animal: centred under a short name, "PowerBook6,5   192.168.1.20"
        // ran into the sprite. The column is as wide as the wider of the two lines.
        let ss = Canvas::fit_scale(&sub, (cv.w * 85 / 100).saturating_sub((sw + sgap) as usize), (ns / 2).clamp(1, 2 * u));
        let colw = nw.max(Canvas::text_width(&sub, ss) as i32);
        let group_left = cx - (sw + sgap + colw) / 2;
        let name_cx = group_left + sw + sgap + colw / 2;
        let sub_cx = name_cx;
        let base_sy = base_ny + nh + units(14, u);
        let sh = sprite.map_or(0, |s| s.h as i32 * sk);
        let base_spy = ((base_ny + base_sy + 7 * ss as i32) / 2 - sh / 2).max(units(4, u));

        // Idle (no input for IDLE_AFTER, CapsLock off): the panels fade out and the name block
        // floats to the vertical middle; any touch brings both back. Eased, IDLE_SLIDE long.
        let target = if self.idle(now) { 1.0 } else { 0.0 };
        let dt = now.duration_since(self.anim_at).as_secs_f32();
        self.anim_at = now;
        let step = dt / IDLE_SLIDE;
        // Toward the target, and stop there: with only a "greater than" test, a finished slide
        // (anim == target == 1) took the decrease branch, and at the idle redraw rate (1 s, a
        // step of 1.7) dropped straight back to 0, so the whole slide replayed every few seconds.
        self.idle_anim = if self.idle_anim < target {
            (self.idle_anim + step).min(target)
        } else {
            (self.idle_anim - step).max(target)
        };
        let e = self.idle_anim * self.idle_anim * (3.0 - 2.0 * self.idle_anim); // smoothstep
        let top = base_ny.min(if sprite.is_some() { base_spy } else { base_ny });
        let bottom = (base_sy + 7 * ss as i32).max(base_spy + sh);
        let lift = (e * (h / 2 - (top + bottom) / 2) as f32) as i32;
        let (ny, sy, spy) = (base_ny + lift, base_sy + lift, base_spy + lift);

        // --- panels ---------------------------------------------------------
        // gap | info | gap | wifi | gap, all three gaps equal, so the margins match.
        // (The drift moves the whole composition; it is zero on average.) They stay where they
        // are while idle and only fade; drawn first so the name block can float over them.
        if e < 0.999 {
            let gap = ((w as f64 * 0.04) as i32).max(units(16, u));
            let pw = (w - 3 * gap) / 2;
            // Below the text block and below the animal: the sprite is ~30% of the screen tall
            // and centred on the text, so on a 4:3 panel (1024x768) its feet reached into the
            // MACHINE box's top edge while the panels were placed from the text alone.
            let py = (base_sy + units(14, u) * 2 + units(28, u)).max(base_spy + sh + units(14, u));
            let ph = (h - py - units(20, u) + dy).max(60);
            let lx = gap + dx;
            let rx = lx + pw + gap;
            self.info_box(cv, lx, py, pw, ph, u, &info);
            self.wifi_box(cv, rx, py, pw, ph, u, &snap, now);
            keycap::draw(cv, rx + pw - units(8, u), py + ph - units(8, u), u, &self.hints());
            if e > 0.0 {
                cv.fade(lx - 2, py - 2, rx + pw - lx + 4, ph + 4, 1.0 - e);
            }
        }

        // --- the name block -------------------------------------------------
        cv.text_centered(name_cx, ny, &text, ns, name.rgb);
        if let Some(t) = self.sheen_at(now) {
            let band = 6.0 * ns as f32;
            cv.sheen(name_cx - nw / 2, ny - ns as i32, nw, nh + 2 * ns as i32, t / SHEEN_FOR, band);
        }
        // Heartbeat: a dot that blinks once a second beside the subtitle. The
        // only thing that changes between redraws most of the time.
        cv.text_centered(sub_cx, sy, &sub, ss, DIM);
        let on = now.duration_since(self.start).as_secs() % 2 == 0;
        let dot = units(3, u);
        let dotx = sub_cx + Canvas::text_width(&sub, ss) as i32 / 2 + units(10, u);
        cv.fill(dotx, sy + units(2, u), dot, dot, if on { OK } else { FAINT });
        if let Some(s) = sprite {
            s.draw(cv, group_left.max(units(4, u)), spy, sk, name.rgb);
        }
    }

    /// The right panel's corner: help, which has all the keys. Only where letters are typed, H
    /// among them, the keys that work there instead.
    fn hints(&self) -> Vec<Hint> {
        if self.at_list() {
            return vec![hint(&["H"], "help")];
        }
        let mut v = match (&self.mode, self.page) {
            (_, Page::Tailscale) => vec![hint(&["Enter"], "log in")],
            (Mode::Password { .. }, _) => vec![hint(&["Enter"], "connect"), hint(&["Tab"], "show")],
            _ => vec![hint(&["Enter"], "next")],
        };
        v.push(hint(&["Esc"], "cancel"));
        v
    }

    /// Every key and what this is. The standby screen only points here.
    fn help_slow(&mut self, cv: &mut Canvas, now: Instant, i: &Info, link: &LinkInfo, name: &MachineName,
                 still: Option<(String, Vec<u8>)>) {
        let Some((since, d)) = &self.demo else { return };
        let u = (cv.h / 384).max(1).min((cv.w / 480).max(1));
        let sy = cv.h as i32 * 77 / 100;
        let rows = Demo::strip_rows(u, sy, cv.h);
        let at = rows.start * cv.w * 4..rows.end * cv.w * 4;
        let says = format!("{} {} {} {}", i.primary_ip(), link.connected, link.serving, link.server);
        let still = match still.filter(|(s, px)| *s == says && px.len() == at.len()) {
            Some(s) => {
                cv.px[at].copy_from_slice(&s.1);
                self.touched = Some(rows);
                s
            }
            None => {
                d.draw_still(cv, u, name.rgb);
                self.help_page(cv, i, link, &name.text());
                (says, cv.px[at].to_vec())
            }
        };
        d.draw_strip(cv, u, now.saturating_duration_since(*since).as_secs_f32(), name.rgb, sy);
        self.still = Some(still);
    }

    fn help_page(&self, cv: &mut Canvas, i: &Info, link: &LinkInfo, name: &str) {
        let u = (cv.h / 384).max(1).min((cv.w / 480).max(1));
        let uu = u as i32;
        let (w, h) = (cv.w as i32, cv.h as i32);
        let margin = (w / 20).max(units(12, u));
        let mid = w / 2 + units(6, u);
        let top = h / 12;
        const SOFT: Color = rgb(160, 160, 172); // a DIM that holds up on the backdrop
        cv.text(margin, top, "Keys", u * 2, SEL);
        let mut y = top + units(30, u);
        let mut keys: Vec<(&[&str], &str, Option<Color>)> = vec![];
        if self.on_usb {
            keys.push((&["I"], "install or update", Some(OK)));
        }
        keys.extend::<[(&[&str], &str, Option<Color>); 9]>([
            (&["Shift"], "logs", None),
            (&["up", "down"], "pick a network", None),
            (&["Enter"], "join it", None),
            (&["F7"], "look for networks again", None),
            (&["Tab"], "WiFi or Tailscale", None),
            (&["left", "right"], "pointer speed", None),
            (&["F1", "F2"], "brightness", None),
            (&["F10", "F11", "F12"], "mute, quieter, louder", None),
            (&["Caps Lock"], "stats box, F7 for details", None),
        ]);
        if crate::kbdlight::present() {
            let at = keys.len() - 2; // after the backlight
            keys.insert(at, (&["F5", "F6"], "key light, Shift: automatic", None));
        }
        let col = keys.iter().map(|k| keycap::keys_width(k.0, u)).max().unwrap_or(0) + units(10, u);
        for (k, what, accent) in keys {
            keycap::draw_keys(cv, margin, y, u, k, accent);
            cv.text(margin + col, y + units(3, u) - uu / 2, what, u, accent.unwrap_or(FG));
            y += units(keycap::LINE, u);
        }

        cv.text(mid, top, "About", u * 2, SEL);
        let mut y = top + units(33, u);
        let ip = i.primary_ip();
        let mac = if link.connected {
            if link.serving { format!("in use by {}", link.server) } else { link.server.clone() }
        } else if link.serving {
            "waiting for a Mac".into()
        } else if link.server.is_empty() {
            "looking for a Mac".into()
        } else {
            format!("{} (down)", link.server)
        };
        let cols = ((w - margin - mid) / (units(6, u))) as usize;
        for (label, v) in [("name", name), ("address", if ip.is_empty() { "none yet" } else { &ip }), ("model", &i.model),
            ("system", &i.os), ("build", &install::own_version()), ("status", &mac)] {
            if !v.is_empty() {
                cv.text(mid, y, label, u, SOFT);
                cv.text(mid + units(54, u), y, &v.chars().take(cols.saturating_sub(9)).collect::<String>(), u, FG);
                y += units(13, u);
            }
        }
        y += units(12, u);
        cv.text(mid, y, "\u{a9} 2026 Zsombor Paróczi", u, SOFT);
        cv.text(mid, y + units(13, u), "github.com/realhidden/mac-remote-screen", u, FG);
        keycap::draw(cv, w - margin, h - top / 2, u, &[hint(&["Esc"], "close")]);
    }

    /// Without a title its first row takes the title's place.
    fn panel(cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, u: usize, title: &str) -> (i32, i32) {
        cv.outline(x, y, w, h, 1, FAINT);
        if title.is_empty() {
            return (x + units(8, u), y + units(6, u));
        }
        cv.text(x + units(8, u), y + units(6, u), title, u, DIM);
        (x + units(8, u), y + units(6, u) + units(14, u))
    }

    fn info_box(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, u: usize, i: &Info) {
        let (tx, mut ty) = Self::panel(cv, x, y, w, h, u, "");
        let lh = units(11, u);
        let cols = ((w - units(16, u)) / (units(6, u))) as usize;
        let mut row = |cv: &mut Canvas, label: &str, val: &str, c: Color| {
            if ty + lh > y + h {
                return;
            }
            cv.text(tx, ty, label, u, DIM);
            let v: String = val.chars().take(cols.saturating_sub(10)).collect();
            cv.text(tx + units(54, u), ty, &v, u, c);
            ty += lh;
        };
        row(cv, "model", &i.model, FG);
        row(cv, "cpu", &i.cpu, FG);
        row(cv, "isa", &i.isa, FG);
        if i.mem_mb > 0 {
            row(cv, "memory", &format!("{} MB", i.mem_mb), FG);
        }
        for (label, v) in &i.parts {
            row(cv, label, v, FG);
        }
        row(cv, "system", &i.os, FG);
        let build = install::own_version();
        if !build.is_empty() {
            row(cv, "build", &build, FG);
        }
        let mut shown = 0;
        // Linked only: a WiFi interface that lost its network keeps its old lease (bwi0 on the
        // iBook showed an unreachable address, next to the wired address).
        for f in i.ifaces.iter().filter(|f| !f.name.starts_with("lo") && f.linked() && f.ipv4.is_some()).take(4) {
            shown += 1;
            let v = match (&f.ipv4, &f.ssid) {
                (Some(ip), Some(s)) => format!("{ip}  {s}"),
                (Some(ip), None) => ip.clone(),
                (None, _) => "no address".into(),
            };
            let c = if f.ipv4.as_deref().map_or(false, |a| !a.starts_with("169.254.")) { FG } else { WARN };
            row(cv, &f.name.chars().take(9).collect::<String>(), &v, c);
        }
        if shown == 0 {
            row(cv, "network", "no address yet", WARN);
        }
        // Tailscale lives behind Tab on the right-hand panel; say so here, where it is always seen.
        let ts = self.ts.snapshot();
        let tsrow = match ts.state {
            TsState::NotInstalled => None,
            TsState::Off => Some(("off".to_string(), DIM)),
            TsState::Starting => Some(("starting...".to_string(), WARN)),
            TsState::NeedsLogin => Some(("not logged in".to_string(), WARN)),
            TsState::Running => Some((ts.ip.clone().unwrap_or_else(|| "connected".into()), OK)),
        };
        if let Some((v, c)) = tsrow {
            row(cv, "tailnet", &v, c);
        }
        // Only devices that are there: an empty list has nothing to say.
        for (label, v) in [("keyboard", &i.keyboards), ("usb", &i.usb), ("pointer", &i.pointers)] {
            if !v.is_empty() {
                row(cv, label, &v.join(" "), FG);
            }
        }
        if !i.pointers.is_empty() {
            row(cv, "speed", &format!("{} {}", crate::pointer::bar(), crate::pointer::label()), FG);
        }
        let e = &i.env;
        if e.present {
            // "43%  4.8 of 54 Wh, 841 cycles  on AC": the wear is what explains a short ETA
            let mut v = format!("{:.0}%", e.percent);
            if let (Some(f), Some(d)) = (e.full_wh(), e.design_wh) {
                v += &format!("  {f:.1} of {d:.0} Wh");
            }
            if let Some(n) = e.cycles {
                v += &format!(", {n} cycles");
            }
            let (state, c) = if e.charging {
                ("  charging", OK)
            } else if e.ac == Some(true) {
                ("  on AC, not charging", if e.percent < 95.0 { WARN } else { FG })
            } else {
                ("", if e.percent < 20.0 { WARN } else { FG })
            };
            row(cv, "battery", &(v + state), c);
        }
        // draw and ETA: SMC on AC, the battery's own discharge on battery
        let w = e.system_w();
        let eta = if e.charging {
            e.min_to_full.map(|m| format!("full in {}", crate::display::metrics::fmt_minutes(m)))
        } else {
            e.eta_empty_min().map(|m| format!("{} left", crate::display::metrics::fmt_minutes(m)))
        };
        if w.is_some() || eta.is_some() {
            let v = match (w, &eta) {
                (Some(w), Some(t)) => format!("{w:.1} W  {t}"),
                (Some(w), None) => format!("{w:.1} W{}", if e.ac == Some(true) { " from AC" } else { "" }),
                (None, Some(t)) => t.clone(),
                (None, None) => unreachable!(),
            };
            row(cv, "power", &v, FG);
        }
        if let Some(t) = i.temp_c {
            row(cv, "temp", &format!("{t:.0} C"), FG);
        }
    }

    fn wifi_box(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, u: usize, s: &WifiSnapshot, now: Instant) {
        if self.page == Page::Tailscale {
            self.ts_box(cv, x, y, w, h, u, now);
            return;
        }
        let title = match &s.iface {
            Some(i) => format!("WIFI  {i}{}", if s.scanning { "  scanning..." } else { "" }),
            None => "WIFI".to_string(),
        };
        let (tx, mut ty) = Self::panel(cv, x, y, w, h, u, &title);
        let lh = units(12, u);
        let cols = ((w - units(16, u)) / (units(6, u))) as usize;
        let clip = |t: &str, n: usize| -> String { t.chars().take(n).collect() };

        if s.iface.is_none() {
            cv.text(tx, ty, "No WiFi adapter found", u, WARN);
            cv.text(tx, ty + lh, &clip("Use wired Ethernet or", cols), u, DIM);
            cv.text(tx, ty + 2 * lh, &clip("a USB WiFi dongle", cols), u, DIM);
            return;
        }
        let (st, c) = match &s.state {
            LinkState::Connected { ssid, ip } => (format!("Connected: {ssid}{}", ip.as_ref().map(|i| format!("  {i}")).unwrap_or_default()), OK),
            LinkState::Connecting(n) => (format!("Connecting to {n}..."), WARN),
            LinkState::Disconnected => ("Not connected".to_string(), DIM),
        };
        cv.text(tx, ty, &clip(&st, cols), u, c);
        ty += lh;
        // Errors and notices get their own line right under the status, so they never share
        // space with the list or the key hints (and the list below simply starts one row lower).
        if let Some(m) = self.message.as_ref().or(s.refused.as_ref()).or(s.error.as_ref()) {
            cv.text(tx, ty, &clip(m, cols), u, WARN);
            ty += lh;
        }
        if s.no_wpa() && !matches!(s.state, LinkState::Connected { .. }) {
            for t in ["AirPort card from before WPA:", "open networks only.", "Use a network cable."] {
                cv.text(tx, ty, &clip(t, cols), u, DIM);
                ty += lh;
            }
        }
        ty += units(4, u);

        match &self.mode {
            Mode::List => {
                let visible = (((y + h - units(keycap::CAP + 12, u) - ty) / lh).max(1)) as usize;
                let rows = s.networks.len() + 1;
                let first = self.sel.saturating_sub(visible - 1).min(rows.saturating_sub(visible));
                for idx in first..rows.min(first + visible) {
                    let selected = idx == self.sel;
                    if selected {
                        cv.text(tx, ty, ">", u, SEL);
                    }
                    if let Some(n) = s.networks.get(idx) {
                        cv.text(tx + units(12, u), ty, &clip(&n.ssid, cols.saturating_sub(18)), u, if selected { SEL } else { FG });
                        Self::bars(cv, x + w - units(50, u), ty, u, n);
                    } else {
                        cv.text(tx + units(12, u), ty, "Other network...", u, if selected { SEL } else { DIM });
                    }
                    ty += lh;
                }
            }
            Mode::Manual => {
                cv.text(tx, ty, "Network name:", u, DIM);
                self.field(cv, tx, ty + lh, u, &self.input, now);
            }
            Mode::Password { ssid, known_secured, show } => {
                cv.text(tx, ty, &clip(&format!("Password for {ssid}:"), cols), u, DIM);
                let shown = if *show { self.input.clone() } else { "*".repeat(self.input.chars().count()) };
                self.field(cv, tx, ty + lh, u, &shown, now);
                if !known_secured {
                    cv.text(tx, ty + 2 * lh, &clip("(leave empty for an open network)", cols), u, FAINT);
                }
            }
        }
    }

    fn ts_box(&self, cv: &mut Canvas, x: i32, y: i32, w: i32, h: i32, u: usize, now: Instant) {
        let s = self.ts.snapshot();
        let (tx, mut ty) = Self::panel(cv, x, y, w, h, u, "TAILSCALE");
        let lh = units(12, u);
        let full_cols = ((w - units(16, u)) / (units(6, u))) as usize;
        let mut cols = full_cols;
        // The login link as a QR code, at the right of the panel so the menu does not move;
        // the text column narrows to stay clear of it. Not while a key is typed, which needs the width.
        if let Some(url) = s.login_url.as_ref().filter(|_| self.ts_mode != TsMode::Key) {
            if let Some(side) = Self::qr(cv, x + w - units(8, u), ty, (h / 2).min(w / 3), url) {
                cols = cols.saturating_sub(((side + units(8, u)) / (units(6, u))) as usize);
            }
        }
        let clip = |t: &str, n: usize| -> String { t.chars().take(n).collect() };

        let (st, c) = match s.state {
            TsState::NotInstalled => ("Not in this image".to_string(), WARN),
            TsState::Off => ("Off".to_string(), DIM),
            TsState::Starting => ("Starting...".to_string(), WARN),
            TsState::NeedsLogin => ("Needs login".to_string(), WARN),
            TsState::Running => (format!("Connected  {}", s.ip.clone().unwrap_or_default()), OK),
        };
        cv.text(tx, ty, &clip(&st, cols), u, c);
        ty += lh;
        if s.busy {
            Self::spinner(cv, tx + units(4, u), ty + units(4, u), u, now);
            cv.text(tx + units(14, u), ty, &clip(if s.state == TsState::Running { "working..." } else { "logging in..." }, cols), u, WARN);
            ty += lh;
        }
        if s.state == TsState::Running && !s.host.is_empty() {
            cv.text(tx, ty, &clip(&format!("as {}", s.host), cols), u, DIM);
            ty += lh;
        }
        if let Some(m) = self.message.as_ref().or(s.error.as_ref()) {
            cv.text(tx, ty, &clip(m, cols), u, WARN);
            ty += lh;
        }
        ty += units(4, u);

        if self.ts_mode == TsMode::Key {
            cv.text(tx, ty, "Auth key (tskey-auth-...):", u, DIM);
            self.field(cv, tx, ty + lh, u, &self.input, now);
            return;
        }
        if let Some(url) = &s.login_url {
            cv.text(tx, ty, &clip("Scan, or open:", cols), u, DIM);
            ty += lh;
            // The address wraps over as many rows as it needs.
            let mut rest = url.as_str();
            while !rest.is_empty() {
                let n = rest.chars().count().min(cols.max(8));
                let cut = rest.char_indices().nth(n).map_or(rest.len(), |(i, _)| i);
                cv.text(tx, ty, &rest[..cut], u, SEL);
                rest = &rest[cut..];
                ty += lh;
            }
            ty += units(4, u);
        }
        let items = ts_items(&s);
        for (i, (_, label)) in items.iter().enumerate() {
            let selected = i == self.ts_sel.min(items.len().saturating_sub(1));
            if selected {
                cv.text(tx, ty, ">", u, SEL);
            }
            cv.text(tx + units(12, u), ty, &clip(label, cols.saturating_sub(3)), u, if selected { SEL } else { FG });
            ty += lh;
        }
    }

    /// Eight dots in a ring, one bright, turning ten times a second.
    fn spinner(cv: &mut Canvas, cx: i32, cy: i32, u: usize, now: Instant) {
        const RING: [(i32, i32); 8] = [(0, -3), (2, -2), (3, 0), (2, 2), (0, 3), (-2, 2), (-3, 0), (-2, -2)];
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let lit = now.duration_since(*START.get_or_init(Instant::now)).as_millis() as u64 / 100 % 8;
        for (i, (dx, dy)) in RING.iter().enumerate() {
            let back = (i as u64 + 8 - lit) % 8; // 0 = the bright one, then a fading tail
            let c = if back == 0 { SEL } else if back < 3 { DIM } else { FAINT };
            let r = u as i32;
            cv.fill(cx + dx * r - r / 2, cy + dy * r - r / 2, r.max(1), r.max(1), c);
        }
    }

    /// Draw `text` as a QR code whose right edge is at `right`, top at `top`, at most `max` px
    /// on a side (quiet zone included). Returns the side drawn, or None if it does not fit.
    fn qr(cv: &mut Canvas, right: i32, top: i32, max: i32, text: &str) -> Option<i32> {
        let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::L).ok()?;
        let n = code.width() as i32;
        let module = (max / (n + 8)).min(4);
        if module < 2 {
            return None;
        }
        let side = (n + 8) * module;
        let (x0, y0) = (right - side, top);
        cv.fill(x0, y0, side, side, QR_LIGHT);
        for my in 0..n {
            for mx in 0..n {
                if code[(mx as usize, my as usize)] == qrcode::Color::Dark {
                    cv.fill(x0 + (mx + 4) * module, y0 + (my + 4) * module, module, module, QR_DARK);
                }
            }
        }
        Some(side)
    }

    fn field(&self, cv: &mut Canvas, x: i32, y: i32, u: usize, text: &str, now: Instant) {
        let cols = 30;
        let t: String = text.chars().rev().take(cols).collect::<Vec<_>>().into_iter().rev().collect();
        let w = units(cols as i32 * 6 + 8, u);
        cv.outline(x, y - units(3, u), w, units(12, u) + 2, 1, DIM);
        cv.text(x + units(4, u), y, &t, u, SEL);
        if now.duration_since(self.start).as_millis() / 500 % 2 == 0 {
            let cx = x + units(4, u) + Canvas::text_width(&t, u) as i32 + units(2, u);
            cv.fill(cx, y, u as i32, units(7, u), SEL);
        }
    }

    fn bars(cv: &mut Canvas, x: i32, y: i32, u: usize, n: &Network) {
        let lit = match n.signal {
            s if s >= -55 => 4,
            s if s >= -65 => 3,
            s if s >= -75 => 2,
            _ => 1,
        };
        for b in 0..4 {
            let bh = (2 + b * 2) as i32 * u as i32 / 2 + u as i32;
            cv.fill(x + b as i32 * units(4, u), y + units(7, u) - bh, units(3, u), bh, if b < lit { FG } else { dim(FG, 50) });
        }
        if n.secured {
            cv.text(x + units(18, u), y, "WPA", u, DIM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::wifi::Mock;
    use super::*;

    fn standby() -> Standby {
        let mut s = Standby::new(Wifi::start(Box::new(Mock::new())), Collector::start(), Instant::now());
        s.booting = false;
        s
    }

    fn wait_networks(s: &Standby) {
        s.wifi.scan();
        let t = Instant::now();
        while s.wifi.snapshot().networks.is_empty() && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn blanks_after_the_timeout_and_wakes_on_input() {
        let t0 = Instant::now();
        let mut s = standby();
        s.blank_after = Duration::from_secs(300);
        s.last_input = t0;
        assert!(!s.should_blank(t0 + Duration::from_secs(299)));
        assert!(s.should_blank(t0 + Duration::from_secs(300)));
        s.set_blanked(true);
        assert!(!s.should_blank(t0 + Duration::from_secs(900)), "already blank");
        assert!(s.activity(t0 + Duration::from_secs(901)), "first input only wakes");
        s.set_blanked(false);
        assert!(!s.should_blank(t0 + Duration::from_secs(902)));
    }

    #[test]
    fn typing_a_password_and_connecting() {
        let mut s = standby();
        wait_networks(&s);
        s.key(UiKey::Enter); // strongest = HomeNet (secured)
        assert!(matches!(s.mode, Mode::Password { .. }));
        for c in "sup3rsecret".chars() {
            s.key(UiKey::Char(c));
        }
        s.key(UiKey::Enter);
        assert_eq!(s.mode, Mode::List);
        let t = Instant::now();
        while !matches!(s.wifi.snapshot().state, LinkState::Connected { .. }) && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(s.wifi.snapshot().state, LinkState::Connected { ref ssid, .. } if ssid == "HomeNet"));
    }

    fn with(m: Mock) -> Standby {
        let mut s = Standby::new(Wifi::start(Box::new(m)), Collector::start(), Instant::now());
        s.booting = false;
        wait_networks(&s);
        s
    }

    fn dump(s: &mut Standby, name: &str) {
        if let Ok(d) = std::env::var("MRS_DUMP_DIR") {
            let mut cv = Canvas::new(1024, 768);
            s.render(&mut cv, Instant::now(), &LinkInfo::default());
            std::fs::write(format!("{d}/standby-{name}.png"), crate::display::snapshot::encode_png_bgra(&cv.px, 1024, 768)).unwrap();
        }
    }

    /// "Connecting..." for good was all that a wrong password brought.
    #[test]
    fn a_network_that_does_not_let_us_in_is_named() {
        let mut m = Mock::new();
        m.shut = "HomeNet";
        let mut s = with(m);
        s.key(UiKey::Enter);
        for c in "wrongpassword".chars() {
            s.key(UiKey::Char(c));
        }
        s.key(UiKey::Enter);
        let t = Instant::now();
        while s.wifi.snapshot().refused.is_none() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let w = s.wifi.snapshot();
        assert!(w.refused.is_some_and(|r| r.contains("HomeNet")) && w.state == LinkState::Disconnected);
        wait_networks(&s); // a scan does not take it away
        assert!(s.wifi.snapshot().refused.is_some());
        dump(&mut s, "refused");
        s.wifi.connect("CoffeeShop Guest", None);
        let t = Instant::now();
        while !matches!(s.wifi.snapshot().state, LinkState::Connected { .. }) && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matches!(s.wifi.snapshot().state, LinkState::Connected { .. }) && s.wifi.snapshot().refused.is_none());
    }

    #[test]
    fn a_card_without_wpa_asks_for_no_password() {
        let mut m = Mock::new();
        m.iface = "wi0";
        let mut s = with(m);
        assert!(s.wifi.snapshot().no_wpa());
        s.key(UiKey::Enter); // HomeNet (secured)
        assert_eq!((&s.mode, s.message.as_deref()), (&Mode::List, Some(NO_WPA)));
        dump(&mut s, "no-wpa");
        for i in ["bwi0", "wlan0", "bwn_pci0", "iwn0", "ath0"] {
            assert!(!WifiSnapshot { iface: Some(i.into()), ..Default::default() }.no_wpa(), "{i}");
        }
    }

    #[test]
    fn short_password_is_refused_with_a_message() {
        let mut s = standby();
        wait_networks(&s);
        s.key(UiKey::Enter);
        s.key(UiKey::Char('x'));
        s.key(UiKey::Enter);
        assert!(matches!(s.mode, Mode::Password { .. }), "stays on the prompt");
        assert!(s.message.is_some());
    }

    #[test]
    fn manual_network_entry_flows_to_the_password_prompt() {
        let mut s = standby();
        wait_networks(&s);
        for _ in 0..10 {
            s.key(UiKey::Down);
        }
        s.key(UiKey::Enter);
        assert_eq!(s.mode, Mode::Manual);
        for c in "Hidden".chars() {
            s.key(UiKey::Char(c));
        }
        s.key(UiKey::Enter);
        assert!(matches!(&s.mode, Mode::Password { ssid, known_secured: false, .. } if ssid == "Hidden"));
    }

    #[test]
    fn drift_stays_within_its_amplitude_and_moves() {
        let s = standby();
        let t0 = s.start;
        let mut seen = std::collections::HashSet::new();
        for k in 0..600 {
            let (x, y) = s.drift(t0 + Duration::from_secs(k * 5), 1366, 768);
            assert!(x.abs() <= 8 && y.abs() <= 11);
            seen.insert((x, y));
        }
        assert!(seen.len() > 20);
    }

    #[test]
    fn every_page_draws_and_help_has_install_only_from_usb() {
        let green = |cv: &Canvas| cv.px.chunks(4).filter(|p| p[..3] == OK[..3]).count();
        let link = LinkInfo { serving: true, ..Default::default() };
        for (w, h) in [(1366, 768), (1024, 768), (1280, 800), (800, 600), (2560, 1600)] {
            for page in ["main", "tailscale", "password", "help"] {
                let mut count = [0, 0];
                for usb in [false, true] {
                    let mut s = standby();
                    s.booting = false;
                    s.on_usb = usb;
                    match page {
                        "tailscale" => s.page = Page::Tailscale,
                        "password" => s.mode = Mode::Password { ssid: "home".into(), known_secured: true, show: false },
                        "help" => s.key(UiKey::Char('h')),
                        _ => {}
                    }
                    let mut cv = Canvas::new(w, h);
                    let now = Instant::now() + Duration::from_millis(if page == "help" { 5200 } else { 0 });
                    s.render(&mut cv, now, &link);
                    count[usb as usize] = green(&cv);
                    if let (true, Ok(d)) = (usb, std::env::var("MRS_DUMP_DIR")) {
                        std::fs::write(format!("{d}/standby-{page}-{w}.png"), crate::display::snapshot::encode_png_bgra(&cv.px, w, h)).unwrap();
                    }
                }
                assert_eq!(count[1] > count[0] + 20, page == "help", "{page} {w}x{h}: {count:?}");
            }
        }
    }

    /// The page a slow Mac shows: whole at first, then only its strip moves.
    #[test]
    fn slow_help_repaints_only_its_strip() {
        let mut s = standby();
        (s.booting, s.slow) = (false, true);
        s.key(UiKey::Char('h'));
        let (mut cv, t0, link) = (Canvas::new(1024, 768), Instant::now(), LinkInfo::default());
        s.render(&mut cv, t0 + Duration::from_millis(1000), &link);
        assert!(s.touched.is_none());
        // The address arrives in the background, and makes the page whole once more.
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(20));
            s.render(&mut cv, t0 + Duration::from_millis(1000), &link);
        }
        let first = cv.px.clone();
        for ms in [1040, 5200, 9000] {
            s.render(&mut cv, t0 + Duration::from_millis(ms), &link);
            let rows = s.touched.clone().expect("only the strip");
            assert_ne!(cv.px, first);
            for (y, (a, b)) in cv.px.chunks(4096).zip(first.chunks(4096)).enumerate() {
                assert!(a == b || rows.contains(&y), "row {y}");
            }
        }
        if let Ok(d) = std::env::var("MRS_DUMP_DIR") {
            std::fs::write(format!("{d}/standby-help-slow.png"), crate::display::snapshot::encode_png_bgra(&cv.px, 1024, 768)).unwrap();
        }
        // The page as somebody else left the canvas: whole again.
        s.key(UiKey::Esc);
        s.render(&mut cv, t0 + Duration::from_millis(9100), &link);
        assert!(s.touched.is_none());
        s.key(UiKey::Char('h'));
        s.render(&mut cv, t0 + Duration::from_millis(9200), &link);
        assert!(s.touched.is_none());
    }

    #[test]
    fn h_opens_help_but_types_an_h_in_a_password() {
        let mut s = standby();
        s.booting = false;
        s.key(UiKey::Char('h'));
        assert!(s.help);
        s.key(UiKey::Shift); // still the key it says it is
        assert!(!s.help && s.show_log);
        s.key(UiKey::Shift);
        s.key(UiKey::Char('H'));
        s.key(UiKey::Esc);
        assert!(!s.help);
        s.mode = Mode::Password { ssid: "x".into(), known_secured: true, show: false };
        s.key(UiKey::Char('h'));
        assert!(!s.help && s.input == "h");
        s.mode = Mode::List;
        s.page = Page::Tailscale;
        s.key(UiKey::Char('h'));
        assert!(s.help);
    }

    #[test]
    fn renders_at_several_sizes_without_panicking() {
        let mut s = standby();
        wait_networks(&s);
        let link = LinkInfo::default();
        for (w, h) in [(1366, 768), (1024, 768), (800, 600), (1920, 1080), (640, 480), (320, 200)] {
            let mut cv = Canvas::new(w, h);
            s.render(&mut cv, Instant::now(), &link);
            assert!(cv.px.iter().any(|&b| b != 0));
        }
    }

    #[test]
    fn boot_screen_waits_for_min_time_then_ends_on_timeout_without_network() {
        let t0 = Instant::now();
        let mut s = Standby::new(Wifi::start(Box::new(Mock::new())), Collector::start(), t0);
        s.booting = true;
        s.tick(t0 + Duration::from_secs(1));
        assert!(s.booting(), "too early");
        s.tick(t0 + boot::MAX_BOOT + Duration::from_secs(1));
        assert!(!s.booting(), "gave up waiting for an address");
    }

    #[test]
    fn shift_during_boot_opens_the_log_and_shift_or_esc_closes_it() {
        let t0 = Instant::now();
        let mut s = Standby::new(Wifi::start(Box::new(Mock::new())), Collector::start(), t0);
        s.booting = true;
        s.key(UiKey::Char('a'));
        assert!(!s.showing_log(), "other keys do nothing on the boot screen");
        s.key(UiKey::Shift);
        assert!(s.showing_log());
        // The boot screen must not end while the log is open.
        s.tick(t0 + boot::MAX_BOOT * 2);
        assert!(s.booting());
        s.key(UiKey::Esc);
        assert!(!s.showing_log());
        s.key(UiKey::Shift);
        s.key(UiKey::Shift);
        assert!(!s.showing_log());
        let mut cv = Canvas::new(1024, 768);
        s.render(&mut cv, Instant::now(), &LinkInfo::default());
    }

    #[test]
    fn shift_opens_the_log_from_the_standby_screen() {
        let mut s = standby();
        s.key(UiKey::Shift);
        assert!(s.showing_log());
        s.key(UiKey::Shift);
        assert!(!s.showing_log());
    }

    #[test]
    fn panels_have_equal_margins_left_right_and_between() {
        for (w, h) in [(1366, 768), (1024, 768), (1920, 1080), (800, 600)] {
            let mut s = standby();
            let mut cv = Canvas::new(w, h);
            let now = s.start; // zero drift
            s.render(&mut cv, now, &LinkInfo::default());
            // Lit columns in the lower half, where only the two panels are.
            let lit = |x: usize| (h / 2..h).any(|y| cv.px[(y * w + x) * 4..(y * w + x) * 4 + 3] != [0, 0, 0]);
            let cols: Vec<usize> = (0..w).filter(|&x| lit(x)).collect();
            let (first, last) = (cols[0], *cols.last().unwrap());
            if std::env::var("MRS_DUMP").is_ok() { std::fs::write(format!("/tmp/standby-{w}.png"), crate::display::snapshot::encode_png_bgra(&cv.px, w, h)).unwrap(); }
            let left = first;
            let right = w - 1 - last;
            assert!((left as i32 - right as i32).abs() <= 2, "{w}x{h}: left {left} right {right}");
            // The gap between the panels: the longest run of unlit columns inside.
            let mut best = 0;
            let mut run = 0;
            for x in first..=last {
                if lit(x) { run = 0 } else { run += 1; best = best.max(run) }
            }
            assert!((best as i32 - left as i32).abs() <= 2, "{w}x{h}: middle gap {best} vs margin {left}");
        }
    }

    fn wait_ts(s: &Standby, f: impl Fn(&TsSnapshot) -> bool) -> TsSnapshot {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = s.ts.snapshot();
            if f(&snap) || Instant::now() > end {
                return snap;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn idle_after_30_s_hides_the_panels_and_caps_or_a_touch_brings_them_back() {
        let mut s = standby();
        s.booting = false;
        let t0 = Instant::now();
        s.last_input = t0;
        let mut cv = Canvas::new(800, 480);
        let link = LinkInfo::default();
        s.render(&mut cv, t0, &link);
        assert!(!s.idle(t0) && s.idle_anim == 0.0);
        let later = t0 + IDLE_AFTER + Duration::from_secs(1);
        assert!(s.idle(later) && s.moving(later));
        s.anim_at = later;
        s.render(&mut cv, later + Duration::from_secs(1), &link); // past IDLE_SLIDE: fully idle
        assert_eq!(s.idle_anim, 1.0);
        s.set_caps(true);
        assert!(!s.idle(later), "CapsLock keeps the full view");
        s.set_caps(false);
        s.activity(later + Duration::from_secs(2));
        assert!(!s.idle(later + Duration::from_secs(3)), "a touch brings it back");
    }

    #[test]
    fn the_idle_view_stays_put_at_the_idle_redraw_rate() {
        let mut s = standby();
        s.booting = false;
        let link = LinkInfo::default();
        let mut cv = Canvas::new(800, 480);
        let t0 = Instant::now();
        s.last_input = t0;
        s.anim_at = t0;
        let mut t = t0 + IDLE_AFTER;
        let mut seen = Vec::new();
        for _ in 0..20 {
            s.render(&mut cv, t, &link);
            seen.push(s.idle_anim);
            t += Duration::from_secs(1); // idle redraws once a second
        }
        assert!(seen[2..].iter().all(|&a| a == 1.0), "slid once and stayed: {seen:?}");
    }

    #[test]
    fn tab_switches_to_tailscale_and_an_auth_key_logs_in() {
        let mut s = standby();
        assert_eq!(s.page, Page::Wifi);
        s.key(UiKey::Tab);
        assert_eq!(s.page, Page::Tailscale);
        wait_ts(&s, |t| t.state == TsState::Off);
        s.key(UiKey::Enter); // "Turn on"
        wait_ts(&s, |t| t.state == TsState::NeedsLogin);
        s.key(UiKey::Enter); // "Log in with a key..."
        assert_eq!(s.ts_mode, TsMode::Key);
        for c in "tskey-auth-abc".chars() {
            s.key(UiKey::Char(c));
        }
        s.key(UiKey::Enter);
        assert_eq!(s.ts_mode, TsMode::List);
        let up = wait_ts(&s, |t| t.state == TsState::Running);
        assert_eq!(up.state, TsState::Running);
        // It renders in every state without panicking, at several sizes.
        for (w, h) in [(1366, 768), (800, 600), (640, 480)] {
            let mut cv = Canvas::new(w, h);
            s.render(&mut cv, Instant::now(), &LinkInfo::default());
            assert!(cv.px.iter().any(|&b| b != 0));
        }
        s.key(UiKey::Tab);
        assert_eq!(s.page, Page::Wifi);
    }

    #[test]
    fn a_wrong_auth_key_shows_the_error_and_esc_cancels_typing() {
        let mut s = standby();
        s.key(UiKey::Tab);
        wait_ts(&s, |t| t.state == TsState::Off);
        s.key(UiKey::Enter);
        wait_ts(&s, |t| t.state == TsState::NeedsLogin);
        s.key(UiKey::Enter);
        s.key(UiKey::Char('x'));
        s.key(UiKey::Enter);
        let bad = wait_ts(&s, |t| t.error.is_some());
        assert!(bad.error.unwrap_or_default().contains("invalid key"));
        s.key(UiKey::Enter);
        assert_eq!(s.ts_mode, TsMode::Key);
        s.key(UiKey::Esc);
        assert_eq!(s.ts_mode, TsMode::List);
    }
}

