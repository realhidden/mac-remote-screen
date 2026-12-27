//! Keyboard and pointer input: who gets each event.
//!
//! Three consumers, one rule each:
//!
//! * **The standby screen** (no stream shown): every key is a UI key, F1/F2
//!   are the backlight, the pointer is ignored.
//! * **A Mac's screen** (a clone of a real display, or an extended display
//!   beside it): everything is forwarded to the Mac, except the local hotkeys
//!   below. On an extended display the Mac starts the pointer on this screen
//!   and keeps it there.
//!
//! Local hotkeys, always: CapsLock toggles the HUD *and* is still forwarded
//! (so the HUD being visible is the same thing as Caps being on), and F1/F2
//! (+Shift for the image) move the brightness *while the HUD is visible*. With
//! the HUD hidden they belong to the Mac. The sound keys (F10-F12) and, where the keyboard has a
//! light, F5/F6 are always ours, because what they set is here.
//!
//! The router is pure (no I/O) so all of this is tested on the host; the wscons
//! readers at the bottom feed it on the appliance.

use std::time::{Duration, Instant};

use mrs_common::input::Event;

use crate::ui::keymap::{ui_key, UiKey};

/// USB HID usages, which is what wskbd reports for a USB keyboard.
pub mod usage {
    pub const CAPS_LOCK: u16 = 0x39;
    pub const F1: u16 = 0x3a;
    pub const F2: u16 = 0x3b;
    /// Brightness down/up on Apple's full-size keyboards.
    /// The keyboard's own light, darker and brighter; with Shift, back to the light sensor.
    pub const F5: u16 = 0x3e;
    pub const F6: u16 = 0x3f;
    /// The HUD's detailed view.
    pub const F7: u16 = 0x40;
    pub const F14: u16 = 0x69;
    /// Pointer speed (with the HUD up, or on the standby screen).
    pub const F3: u16 = 0x3c;
    pub const F4: u16 = 0x3d;
    pub const F15: u16 = 0x6a;
    pub const LEFT_SHIFT: u16 = 0xe1;
    pub const RIGHT_SHIFT: u16 = 0xe5;
}

/// `WSCONS_EVENT_*` from dev/wscons/wsconsio.h.
pub const EV_KEY_UP: u32 = 1;
pub const EV_KEY_DOWN: u32 = 2;
pub const EV_ALL_KEYS_UP: u32 = 3;
pub const EV_MOUSE_UP: u32 = 4;
pub const EV_MOUSE_DOWN: u32 = 5;
pub const EV_DELTA_X: u32 = 6;
pub const EV_DELTA_Y: u32 = 7;
pub const EV_DELTA_Z: u32 = 10;
pub const EV_DELTA_W: u32 = 14;
pub const EV_HSCROLL: u32 = 16;
pub const EV_VSCROLL: u32 = 17;

/// Decides whether pointer events are someone using the pointer, for the idle and blanking
/// timers. A trackpad nobody touches still reports now and then - zero deltas, and short
/// bursts of a few counts (phantom touches) - which woke the panel and replayed the idle
/// animation. A click or a scroll counts at once; motion only once it adds up to WAKE_COUNTS
/// within WAKE_WINDOW, which a real swipe does in a fraction of that and a phantom never does.
pub struct PointerActivity {
    window_start: Option<std::time::Instant>,
    moved: i32,
}

pub const WAKE_COUNTS: i32 = 24;
pub const WAKE_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

impl PointerActivity {
    pub const fn new() -> Self {
        PointerActivity { window_start: None, moved: 0 }
    }

    pub fn feed(&mut self, events: &[(u32, i32)], now: std::time::Instant) -> bool {
        let mut moved = 0;
        for &(ty, v) in events {
            match ty {
                EV_MOUSE_DOWN | EV_MOUSE_UP => return true,
                EV_DELTA_Z | EV_DELTA_W | EV_HSCROLL | EV_VSCROLL if v != 0 => return true,
                EV_DELTA_X | EV_DELTA_Y => moved += v.abs(),
                _ => {}
            }
        }
        if moved == 0 {
            return false;
        }
        if self.window_start.map_or(true, |t| now.duration_since(t) > WAKE_WINDOW) {
            self.window_start = Some(now);
            self.moved = 0;
        }
        self.moved += moved;
        if self.moved >= WAKE_COUNTS {
            self.window_start = None;
            self.moved = 0;
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    ToggleHud,
    /// Open or close the HUD's detailed view.
    OpenHud,
    /// The appliance's backlight, one step (-1 / +1).
    Panel(i32),
    /// The streamed picture's brightness, server side.
    Image(i32),
    /// Pointer speed, one step (-1 slower / +1 faster).
    Pointer(i32),
    /// Sound volume, one step (-1 / +1), or 0 for mute.
    Volume(i32),
    /// The keyboard's light, one step (-1 / +1), or 0 for the light sensor.
    KeyLight(i32),
}

/// What the router decided for one input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Local(Local),
    Ui(UiKey),
    Forward(Event),
}

/// Where input currently goes. Set by the render loop from the link state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dest {
    /// The standby screen is showing.
    Standby,
    /// A stream is showing and it is a clone: drive the Mac.
    Clone,
    /// A stream is showing but it is an extended display.
    Extended,
}

const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(120);
/// A key held on a clone repeats on the Mac like on its own keyboard (roughly 25 per second).
const FORWARD_REPEAT_EVERY: Duration = Duration::from_millis(40);
/// Menu navigation on the standby screen.
const UI_REPEAT_EVERY: Duration = Duration::from_millis(70);

/// What a held key does when it repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    /// Brightness step (the HUD is up, or the standby screen).
    Brightness,
    /// Pointer speed step.
    Pointer,
    /// Volume step.
    Volume,
    /// Keyboard light step.
    KeyLight,
    /// The same key again to the Mac.
    Forward,
    /// The same key again to the standby UI.
    Ui,
}

/// F10 to F12, as printed on Apple's keyboards, and the volume keys of others.
fn volume(code: u16) -> Option<i32> {
    match code {
        0x43 | 0x7f => Some(0),
        0x44 | 0x81 => Some(-1),
        0x45 | 0x80 => Some(1),
        _ => None,
    }
}

/// Modifiers and Caps Lock do not repeat.
fn repeats(code: u16) -> bool {
    !(0xe0..=0xe7).contains(&code) && code != usage::CAPS_LOCK
}

#[derive(Default)]
pub struct Router {
    left_shift: bool,
    right_shift: bool,
    /// Control, Option and Command held, one bit per key.
    mods: u8,
    /// Volume and keyboard light keys pressed for us, whose release the Mac must not see.
    ours_down: u8,
    /// This keyboard has a light (`kbdlight::present`).
    pub light: bool,
    /// The last key pressed that repeats, what it does, and when it next repeats. wskbd does not
    /// autorepeat in event mode, so every repeat is made here.
    held: Option<(u16, Instant, Held)>,
}

impl Router {
    fn shift(&self) -> bool {
        self.left_shift || self.right_shift
    }

    fn brightness(&self, code: u16) -> Option<Local> {
        let dir = match code {
            usage::F1 | usage::F14 => -1,
            usage::F2 | usage::F15 => 1,
            _ => return None,
        };
        Some(if self.shift() { Local::Image(dir) } else { Local::Panel(dir) })
    }

    /// One wscons keyboard event. `hud_on` is whether the HUD (= caps) is active.
    pub fn key(&mut self, ty: u32, code: i32, dest: Dest, hud_on: bool, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        if ty == EV_ALL_KEYS_UP {
            *self = Router { light: self.light, ..Router::default() };
            return out;
        }
        if !(0..=0xffff).contains(&code) {
            return out;
        }
        let code = code as u16;
        let down = match ty {
            EV_KEY_DOWN => true,
            EV_KEY_UP => false,
            _ => return out,
        };
        match code {
            usage::LEFT_SHIFT => self.left_shift = down,
            usage::RIGHT_SHIFT => self.right_shift = down,
            0xe0 | 0xe2..=0xe4 | 0xe6 | 0xe7 => {
                let bit = 1 << (code - 0xe0);
                self.mods = if down { self.mods | bit } else { self.mods & !bit };
            }
            _ => {}
        }
        if !down && self.held.is_some_and(|(k, _, _)| k == code) {
            self.held = None;
        }

        let forwarding = dest != Dest::Standby;

        // CapsLock: local toggle, plus the key itself when forwarding.
        if code == usage::CAPS_LOCK {
            if down {
                out.push(Out::Local(Local::ToggleHud));
            }
            if forwarding {
                out.push(Out::Forward(Event::Key { usage: code, down }));
            }
            return out;
        }

        // F7 opens the HUD's detailed view while it is up; on standby it is a UI key.
        if code == usage::F7 && forwarding && hud_on {
            if down {
                out.push(Out::Local(Local::OpenHud));
            }
            return out;
        }

        // Pointer speed: F3 slower / F4 faster, ours on standby and while the HUD is up.
        if (code == usage::F3 || code == usage::F4) && (dest == Dest::Standby || hud_on) {
            if down {
                self.held = Some((code, now + REPEAT_DELAY, Held::Pointer));
                out.push(Out::Local(Local::Pointer(if code == usage::F4 { 1 } else { -1 })));
            }
            return out;
        }

        // The sound comes out here, so the volume keys are always ours, except in a shortcut.
        if let Some(d) = volume(code) {
            let bit = 1 << (d + 1);
            if down && self.mods == 0 {
                self.ours_down |= bit;
                self.held = (d != 0).then_some((code, now + REPEAT_DELAY, Held::Volume));
                out.push(Out::Local(Local::Volume(d)));
                return out;
            }
            if !down && self.ours_down & bit != 0 {
                self.ours_down &= !bit;
                return out;
            }
        }

        // So is the light under the keys.
        if self.light && (code == usage::F5 || code == usage::F6) {
            let (bit, d) = if code == usage::F6 { (0x10, 1) } else { (0x08, -1) };
            if down && self.mods == 0 {
                self.ours_down |= bit;
                let d = if self.shift() { 0 } else { d };
                self.held = (d != 0).then_some((code, now + REPEAT_DELAY, Held::KeyLight));
                out.push(Out::Local(Local::KeyLight(d)));
                return out;
            }
            if !down && self.ours_down & bit != 0 {
                self.ours_down &= !bit;
                return out;
            }
        }

        // Brightness keys are ours on standby, and while the HUD is up.
        if let Some(b) = self.brightness(code) {
            if dest == Dest::Standby || hud_on {
                if down {
                    self.held = Some((code, now + REPEAT_DELAY, Held::Brightness));
                    out.push(Out::Local(b));
                }
                return out;
            }
        }

        match dest {
            Dest::Standby => {
                if down {
                    if let Some(k) = ui_key(code, self.shift()) {
                        out.push(Out::Ui(k));
                        if repeats(code) {
                            self.held = Some((code, now + REPEAT_DELAY, Held::Ui));
                        }
                    }
                }
            }
            Dest::Clone | Dest::Extended => {
                out.push(Out::Forward(Event::Key { usage: code, down }));
                if down && repeats(code) {
                    self.held = Some((code, now + REPEAT_DELAY, Held::Forward));
                }
            }
        }
        out
    }

    /// How long the reader may sleep before `tick` has something to do.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.held.map(|(_, at, _)| at.saturating_duration_since(now))
    }

    /// Autorepeat for the held key.
    pub fn tick(&mut self, now: Instant) -> Option<Out> {
        let (code, at, kind) = self.held?;
        if now < at {
            return None;
        }
        let every = match kind {
            Held::Brightness | Held::Pointer | Held::Volume | Held::KeyLight => REPEAT_EVERY,
            Held::Forward => FORWARD_REPEAT_EVERY,
            Held::Ui => UI_REPEAT_EVERY,
        };
        self.held = Some((code, now + every, kind));
        match kind {
            Held::Brightness => self.brightness(code).map(Out::Local),
            Held::Pointer => Some(Out::Local(Local::Pointer(if code == usage::F4 { 1 } else { -1 }))),
            Held::Volume => volume(code).map(|d| Out::Local(Local::Volume(d))),
            Held::KeyLight => Some(Out::Local(Local::KeyLight(if code == usage::F6 { 1 } else { -1 }))),
            Held::Forward => Some(Out::Forward(Event::Key { usage: code, down: true })),
            Held::Ui => ui_key(code, self.shift()).map(Out::Ui),
        }
    }
}

/// wsmouse buttons from the Wellspring trackpad driver (`uwsp`) beyond left/middle/right: one-shot
/// gestures. Three- and four-finger swipes and the four-finger pinch/spread become the Mac's own
/// shortcuts: Mission Control, App Exposé, switch space, Launchpad, Show Desktop.
pub const GESTURE_FIRST: i32 = 8;
pub const GESTURE_LAST: i32 = 17;

/// Not a key: the Mac app opens Launchpad / Apps for it, which has no shortcut by default.
const APPS: u16 = 0xf4;

/// Modifier + key (HID usages) a gesture button presses on the Mac.
pub fn gesture_shortcut(button: i32) -> Option<(Option<u16>, u16)> {
    const LCTRL: u16 = 0xe0;
    const UP: u16 = 0x52;
    const DOWN: u16 = 0x51;
    const LEFT: u16 = 0x50;
    const RIGHT: u16 = 0x4f;
    const F11: u16 = 0x44; // Show Desktop
    Some(match button {
        // Fingers swiping left bring in the space on the right, like on the Mac itself.
        8 | 12 => (Some(LCTRL), RIGHT),
        9 | 13 => (Some(LCTRL), LEFT),
        10 | 14 => (Some(LCTRL), UP),    // Mission Control
        11 | 15 => (Some(LCTRL), DOWN),  // App Exposé
        16 => (None, APPS),              // pinch: Launchpad, or Apps since macOS 26
        17 => (None, F11),               // spread: Show Desktop
        _ => return None,
    })
}

/// -1 flips two-finger scrolling (`MRS_SCROLL_INVERT=1`), for a Mac whose scroll direction setting
/// makes the content follow the fingers the wrong way round.
fn scroll_sign() -> i32 {
    use std::sync::OnceLock;
    static SIGN: OnceLock<i32> = OnceLock::new();
    *SIGN.get_or_init(|| if std::env::var("MRS_SCROLL_INVERT").is_ok() { -1 } else { 1 })
}

/// One batch of wscons mouse events (one `read`) -> wire events. Motion and
/// scroll are summed so a batch is one `MouseRel`, not dozens.
///
/// Signs: wsmouse reports Y positive *up* and wheel Z positive *down*; the
/// wire uses screen convention (Y positive down) and macOS scroll (positive
/// up), so both are negated. wsmouse buttons are 0 left, 1 middle, 2 right;
/// the wire is 0 left, 1 right, 2 middle.
pub fn mouse_batch(events: &[(u32, i32)], dest: Dest) -> Vec<Event> {
    if dest == Dest::Standby {
        return Vec::new();
    }
    let (mut dx, mut dy, mut sx, mut sy) = (0i32, 0i32, 0i32, 0i32);
    let mut out = Vec::new();
    let flush = |out: &mut Vec<Event>, dx: &mut i32, dy: &mut i32, sx: &mut i32, sy: &mut i32| {
        let c = |v: i32| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        if *dx != 0 || *dy != 0 {
            out.push(Event::MouseRel { dx: c(*dx), dy: c(*dy) });
        }
        if *sx != 0 || *sy != 0 {
            out.push(Event::Scroll { dx: c(*sx), dy: c(*sy) });
        }
        *dx = 0;
        *dy = 0;
        *sx = 0;
        *sy = 0;
    };
    for &(ty, v) in events {
        match ty {
            EV_DELTA_X => dx += v,
            EV_DELTA_Y => dy -= v,
            EV_DELTA_Z | EV_VSCROLL => sy -= v * scroll_sign(),
            EV_DELTA_W | EV_HSCROLL => sx -= v * scroll_sign(),
            EV_MOUSE_DOWN | EV_MOUSE_UP if (GESTURE_FIRST..=GESTURE_LAST).contains(&v) => {
                // A gesture is a pulse: act on the press, ignore the release.
                if ty == EV_MOUSE_DOWN {
                    flush(&mut out, &mut dx, &mut dy, &mut sx, &mut sy);
                    if let Some((modifier, key)) = gesture_shortcut(v) {
                        if let Some(m) = modifier {
                            out.push(Event::Key { usage: m, down: true });
                        }
                        out.push(Event::Key { usage: key, down: true });
                        out.push(Event::Key { usage: key, down: false });
                        if let Some(m) = modifier {
                            out.push(Event::Key { usage: m, down: false });
                        }
                    }
                }
            }
            EV_MOUSE_DOWN | EV_MOUSE_UP => {
                // Motion before a click must land before it.
                flush(&mut out, &mut dx, &mut dy, &mut sx, &mut sy);
                let button = match v {
                    0 => 0,
                    1 => 2,
                    2 => 1,
                    n => n.clamp(0, 255) as u8,
                };
                out.push(Event::Button { button, down: ty == EV_MOUSE_DOWN });
            }
            _ => {}
        }
    }
    flush(&mut out, &mut dx, &mut dy, &mut sx, &mut sy);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_pointer_use_counts_as_activity() {
        let t = std::time::Instant::now();
        let ms = |n| t + std::time::Duration::from_millis(n);
        let mut a = PointerActivity::new();
        assert!(!a.feed(&[(EV_DELTA_X, 0), (EV_DELTA_Y, 0)], t), "an untouched pad's empty report");
        assert!(!a.feed(&[(EV_DELTA_Y, 1)], ms(10)), "a count of jitter");
        assert!(!a.feed(&[(EV_DELTA_X, 4), (EV_DELTA_Y, 3)], ms(900)), "a phantom burst");
        // ...and the next burst a second later starts over instead of adding up
        assert!(!a.feed(&[(EV_DELTA_X, 6), (EV_DELTA_Y, 5)], ms(2500)));
        assert!(!a.feed(&[(EV_DELTA_X, 9)], ms(4000)));
        // a swipe: lots of motion quickly
        let mut b = PointerActivity::new();
        assert!(!b.feed(&[(EV_DELTA_X, 10)], t));
        assert!(b.feed(&[(EV_DELTA_X, 9), (EV_DELTA_Y, 8)], ms(30)));
        assert!(PointerActivity::new().feed(&[(EV_MOUSE_DOWN, 0)], t), "a click");
        assert!(PointerActivity::new().feed(&[(EV_DELTA_Z, -1)], t), "a scroll");
    }

    fn k(r: &mut Router, ty: u32, code: u16, dest: Dest, hud: bool) -> Vec<Out> {
        r.key(ty, code as i32, dest, hud, Instant::now())
    }

    #[test]
    fn caps_toggles_the_hud_and_is_also_forwarded_in_a_clone() {
        let mut r = Router::default();
        let down = k(&mut r, EV_KEY_DOWN, usage::CAPS_LOCK, Dest::Clone, false);
        assert_eq!(down, vec![Out::Local(Local::ToggleHud), Out::Forward(Event::Key { usage: 0x39, down: true })]);
        let up = k(&mut r, EV_KEY_UP, usage::CAPS_LOCK, Dest::Clone, true);
        assert_eq!(up, vec![Out::Forward(Event::Key { usage: 0x39, down: false })]);
    }

    #[test]
    fn caps_is_only_local_on_standby() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::CAPS_LOCK, Dest::Standby, false), vec![Out::Local(Local::ToggleHud)]);
    }

    #[test]
    fn f1_f2_belong_to_the_mac_unless_the_hud_is_up() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F1, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0x3a, down: true })]);
        assert_eq!(k(&mut r, EV_KEY_UP, usage::F1, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0x3a, down: false })]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F1, Dest::Clone, true), vec![Out::Local(Local::Panel(-1))]);
        // Its release is swallowed too: the Mac never saw the press.
        assert_eq!(k(&mut r, EV_KEY_UP, usage::F1, Dest::Clone, true), vec![]);
    }

    #[test]
    fn volume_keys_are_ours_except_in_a_shortcut() {
        let mut r = Router::default();
        for (code, d) in [(0x43, 0), (0x44, -1), (0x45, 1), (0x80, 1)] {
            assert_eq!(k(&mut r, EV_KEY_DOWN, code, Dest::Clone, false), vec![Out::Local(Local::Volume(d))]);
            assert_eq!(r.held.is_some(), d != 0, "mute does not repeat");
            assert_eq!(k(&mut r, EV_KEY_UP, code, Dest::Clone, false), vec![]);
        }
        k(&mut r, EV_KEY_DOWN, 0xe3, Dest::Clone, false);
        assert_eq!(k(&mut r, EV_KEY_DOWN, 0x44, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0x44, down: true })]);
        k(&mut r, EV_KEY_UP, 0xe3, Dest::Clone, false);
        assert_eq!(k(&mut r, EV_KEY_UP, 0x44, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0x44, down: false })]);
    }

    #[test]
    fn the_keyboard_light_keys_are_ours_where_there_is_a_light() {
        let mut r = Router::default();
        let f5 = |down| vec![Out::Forward(Event::Key { usage: usage::F5, down })];
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F5, Dest::Clone, false), f5(true));
        assert_eq!(k(&mut r, EV_KEY_UP, usage::F5, Dest::Clone, false), f5(false));
        r.light = true;
        for d in [Dest::Clone, Dest::Extended, Dest::Standby] {
            assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F5, d, false), vec![Out::Local(Local::KeyLight(-1))]);
            assert_eq!(k(&mut r, EV_KEY_UP, usage::F5, d, false), vec![]);
            assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F6, d, true), vec![Out::Local(Local::KeyLight(1))]);
            assert_eq!(r.tick(Instant::now() + Duration::from_secs(1)), Some(Out::Local(Local::KeyLight(1))));
            assert_eq!(k(&mut r, EV_KEY_UP, usage::F6, d, true), vec![]);
        }
        k(&mut r, EV_KEY_DOWN, usage::LEFT_SHIFT, Dest::Clone, false);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F6, Dest::Clone, false), vec![Out::Local(Local::KeyLight(0))]);
        assert_eq!(r.tick(Instant::now() + Duration::from_secs(1)), None, "automatic does not repeat");
        k(&mut r, EV_ALL_KEYS_UP, 0, Dest::Clone, false);
        assert!(r.light);
        // With Control or Command it is the Mac's shortcut.
        k(&mut r, EV_KEY_DOWN, 0xe0, Dest::Clone, false);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F5, Dest::Clone, false), f5(true));
    }

    #[test]
    fn f5_opens_the_hud_only_while_it_is_up_over_a_stream() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F7, Dest::Clone, true), vec![Out::Local(Local::OpenHud)]);
        assert_eq!(k(&mut r, EV_KEY_UP, usage::F7, Dest::Clone, true), vec![]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F7, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: usage::F7, down: true })]);
        assert!(!k(&mut r, EV_KEY_DOWN, usage::F7, Dest::Standby, true).contains(&Out::Local(Local::OpenHud)));
    }

    #[test]
    fn shift_f2_moves_the_image_when_hud_is_up() {
        let mut r = Router::default();
        k(&mut r, EV_KEY_DOWN, usage::RIGHT_SHIFT, Dest::Clone, true);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F2, Dest::Clone, true), vec![Out::Local(Local::Image(1))]);
    }

    #[test]
    fn standby_always_takes_brightness_and_ui_keys() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F2, Dest::Standby, false), vec![Out::Local(Local::Panel(1))]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, 0x04, Dest::Standby, false), vec![Out::Ui(UiKey::Char('a'))]);
        assert_eq!(k(&mut r, EV_KEY_UP, 0x04, Dest::Standby, false), vec![]);
    }

    #[test]
    fn extended_displays_forward_like_a_clone() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, 0x04, Dest::Extended, false), vec![Out::Forward(Event::Key { usage: 0x04, down: true })]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::CAPS_LOCK, Dest::Extended, false),
                   vec![Out::Local(Local::ToggleHud), Out::Forward(Event::Key { usage: usage::CAPS_LOCK, down: true })]);
        assert_eq!(mouse_batch(&[(EV_DELTA_X, 5)], Dest::Extended), vec![Event::MouseRel { dx: 5, dy: 0 }]);
    }

    #[test]
    fn clone_forwards_modifiers_and_letters() {
        let mut r = Router::default();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::LEFT_SHIFT, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0xe1, down: true })]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, 0x04, Dest::Clone, false), vec![Out::Forward(Event::Key { usage: 0x04, down: true })]);
    }

    #[test]
    fn held_brightness_key_repeats_until_released() {
        let t = Instant::now();
        let mut r = Router::default();
        r.key(EV_KEY_DOWN, usage::F2 as i32, Dest::Standby, false, t);
        assert_eq!(r.tick(t + Duration::from_millis(100)), None);
        assert_eq!(r.tick(t + REPEAT_DELAY), Some(Out::Local(Local::Panel(1))));
        assert_eq!(r.tick(t + REPEAT_DELAY + REPEAT_EVERY), Some(Out::Local(Local::Panel(1))));
        r.key(EV_KEY_UP, usage::F2 as i32, Dest::Standby, false, t);
        assert_eq!(r.tick(t + Duration::from_secs(9)), None);
    }

    #[test]
    fn mouse_batches_sum_motion_and_flip_axes() {
        let ev = mouse_batch(&[(EV_DELTA_X, 3), (EV_DELTA_Y, 4), (EV_DELTA_X, 2), (EV_DELTA_Z, 1)], Dest::Clone);
        assert_eq!(ev, vec![Event::MouseRel { dx: 5, dy: -4 }, Event::Scroll { dx: 0, dy: -1 }]);
    }

    #[test]
    fn mouse_motion_lands_before_the_click_and_buttons_remap() {
        let ev = mouse_batch(&[(EV_DELTA_X, 1), (EV_MOUSE_DOWN, 2), (EV_MOUSE_UP, 2), (EV_MOUSE_DOWN, 1)], Dest::Clone);
        assert_eq!(
            ev,
            vec![
                Event::MouseRel { dx: 1, dy: 0 },
                Event::Button { button: 1, down: true },
                Event::Button { button: 1, down: false },
                Event::Button { button: 2, down: true },
            ]
        );
    }

    #[test]
    fn gesture_buttons_become_mac_shortcuts_and_the_release_is_ignored() {
        let down = mouse_batch(&[(EV_MOUSE_DOWN, 10)], Dest::Clone);
        assert_eq!(
            down,
            vec![
                Event::Key { usage: 0xe0, down: true },
                Event::Key { usage: 0x52, down: true },
                Event::Key { usage: 0x52, down: false },
                Event::Key { usage: 0xe0, down: false },
            ]
        );
        assert!(mouse_batch(&[(EV_MOUSE_UP, 10)], Dest::Clone).is_empty());
        // Pinch is a bare key; an extended display takes gestures as well.
        assert_eq!(
            mouse_batch(&[(EV_MOUSE_DOWN, 16)], Dest::Clone),
            vec![Event::Key { usage: APPS, down: true }, Event::Key { usage: APPS, down: false }]
        );
        assert_eq!(mouse_batch(&[(EV_MOUSE_DOWN, 10)], Dest::Extended), down);
        assert!(mouse_batch(&[(EV_MOUSE_DOWN, 10)], Dest::Standby).is_empty());
    }

    #[test]
    fn ordinary_buttons_are_untouched_by_the_gesture_range() {
        assert_eq!(mouse_batch(&[(EV_MOUSE_DOWN, 1)], Dest::Clone), vec![Event::Button { button: 2, down: true }]);
    }

    #[test]
    fn a_held_key_repeats_on_a_clone_until_released() {
        let mut r = Router::default();
        let t0 = Instant::now();
        let down = r.key(EV_KEY_DOWN, 0x04, Dest::Clone, false, t0);
        assert_eq!(down, vec![Out::Forward(Event::Key { usage: 4, down: true })]);
        assert_eq!(r.tick(t0 + Duration::from_millis(100)), None, "not before the initial delay");
        let first = r.tick(t0 + Duration::from_millis(450));
        assert_eq!(first, Some(Out::Forward(Event::Key { usage: 4, down: true })));
        assert_eq!(r.tick(t0 + Duration::from_millis(460)), None, "then at the repeat rate");
        assert!(r.tick(t0 + Duration::from_millis(500)).is_some());
        r.key(EV_KEY_UP, 0x04, Dest::Clone, false, t0 + Duration::from_millis(510));
        assert_eq!(r.tick(t0 + Duration::from_millis(900)), None, "released: no more repeats");
    }

    #[test]
    fn modifiers_do_not_repeat_and_the_last_key_wins() {
        let mut r = Router::default();
        let t0 = Instant::now();
        r.key(EV_KEY_DOWN, usage::LEFT_SHIFT as i32, Dest::Clone, false, t0);
        assert_eq!(r.tick(t0 + Duration::from_secs(2)), None);
        r.key(EV_KEY_DOWN, 0x04, Dest::Clone, false, t0);
        r.key(EV_KEY_DOWN, 0x05, Dest::Clone, false, t0);
        assert_eq!(
            r.tick(t0 + Duration::from_millis(500)),
            Some(Out::Forward(Event::Key { usage: 5, down: true }))
        );
        // Letting go of the first key does not stop the second's repeat.
        r.key(EV_KEY_UP, 0x04, Dest::Clone, false, t0 + Duration::from_millis(520));
        assert!(r.tick(t0 + Duration::from_millis(600)).is_some());
    }

    #[test]
    fn menu_keys_repeat_on_standby() {
        let mut r = Router::default();
        let t0 = Instant::now();
        let down = r.key(EV_KEY_DOWN, 0x51, Dest::Standby, false, t0); // Down arrow
        assert_eq!(down.len(), 1);
        assert!(matches!(r.tick(t0 + Duration::from_millis(500)), Some(Out::Ui(_))));
    }

    #[test]
    fn f3_f4_change_the_pointer_speed_on_standby_and_with_the_hud_up_only() {
        let mut r = Router::default();
        let t0 = Instant::now();
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F4, Dest::Standby, false), vec![Out::Local(Local::Pointer(1))]);
        assert_eq!(k(&mut r, EV_KEY_DOWN, usage::F3, Dest::Clone, true), vec![Out::Local(Local::Pointer(-1))]);
        // On a clone without the HUD they belong to the Mac.
        assert_eq!(
            k(&mut r, EV_KEY_DOWN, usage::F4, Dest::Clone, false),
            vec![Out::Forward(Event::Key { usage: usage::F4, down: true })]
        );
        let _ = t0;
    }
}

// ---------------------------------------------------------------------------
// wscons readers (NetBSD only).
// ---------------------------------------------------------------------------

#[cfg(target_os = "netbsd")]
pub use wsmouse::Mouse;

#[cfg(target_os = "netbsd")]
mod wsmouse {
    use crate::display::fb::libc_ioctl;
    use std::ffi::c_ulong;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::unix::io::AsRawFd;
    use std::time::Duration;

    const WSMOUSEIO_SETVERSION: c_ulong = 0x8004_5729; // _IOW('W', 41, int)
    const WSEVENT_VERSION: i32 = 1;
    const POLLIN: i16 = 0x0001;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WsEvent {
        ty: u32,
        value: i32,
        tv_sec: i64,
        tv_nsec: std::ffi::c_long,
    }

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
    }

    /// `/dev/wsmouse`: the mux of every pointing device (USB mice, touchpads).
    pub struct Mouse {
        file: File,
        buf: Vec<u8>,
    }

    impl Mouse {
        pub const PATH: &'static str = "/dev/wsmouse";

        pub fn open() -> io::Result<Self> {
            let file = std::fs::OpenOptions::new().read(true).open(Self::PATH)?;
            let mut version = WSEVENT_VERSION;
            // SAFETY: an int in, as the ioctl declares.
            if unsafe { libc_ioctl(file.as_raw_fd(), WSMOUSEIO_SETVERSION, &mut version as *mut i32) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Mouse { file, buf: vec![0u8; 64 * std::mem::size_of::<WsEvent>()] })
        }

        /// Wait up to `timeout` and return `(type, value)` pairs; empty on timeout.
        pub fn read(&mut self, timeout: Duration) -> io::Result<Vec<(u32, i32)>> {
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            let mut p = PollFd { fd: self.file.as_raw_fd(), events: POLLIN, revents: 0 };
            // SAFETY: one live pollfd.
            let n = unsafe { poll(&mut p, 1, ms) };
            if n < 0 {
                let e = io::Error::last_os_error();
                return if e.kind() == io::ErrorKind::Interrupted { Ok(Vec::new()) } else { Err(e) };
            }
            if n == 0 {
                return Ok(Vec::new());
            }
            let got = self.file.read(&mut self.buf)?;
            if got == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "mouse closed"));
            }
            let size = std::mem::size_of::<WsEvent>();
            Ok(self.buf[..got - got % size]
                .chunks_exact(size)
                .map(|c| {
                    // SAFETY: exactly one event's bytes; unaligned read.
                    let e: WsEvent = unsafe { std::ptr::read_unaligned(c.as_ptr().cast()) };
                    (e.ty, e.value)
                })
                .collect())
        }
    }
}
