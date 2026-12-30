//! The overlay: a card in the corner that says how the stream is doing.
//!
//! CapsLock shows it: frames per second, bandwidth, the last minute of both as a chart, and the
//! lows that a mean hides. F7 opens it: what holds the stream back, if anything does, then every
//! reading of the `metrics` registry with a bar where it has a natural full scale.
//!
//! It is drawn into the decoded frame before `present` sees it, not onto the framebuffer: the
//! backends write only the rows that changed, and a box painted behind their back would have to be
//! repainted for ever. The card is painted at most every `min_interval` and kept; every frame gets
//! the same copy of it. It must be every frame, or the box blinks at the repaint cadence.
//!
//! Hidden, it costs nothing. The pixels it covers are kept by `compose`, so the last frame can be
//! shown again with the card redrawn or gone when no new frame comes (a still screen, a stall).
//!
//! Honesty: nothing here invents a number. A value nobody has measured yet is `--`, in the dim
//! colour, because a zero looks like a measurement.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::metrics::Field;
use crate::ui::canvas::{rgb, Canvas, Color};

/// Which decoder this build is using.
pub const BACKEND: &str = if cfg!(has_avcodec) {
    "libavcodec"
} else if cfg!(all(feature = "edge264", has_edge264)) {
    "edge264"
} else {
    "openh264"
};

/// No new frame for this long is not a slow frame any more: a still picture, or a stall.
const STILL_MS: u64 = 1500;
/// Sample windows without a picture before it is an alert: three seconds. One window is empty half
/// the time at 2 fps.
const EMPTY_WINDOWS_FOR_ALERT: u8 = 6;
/// Points of the chart: a minute of samples.
pub const HISTORY: usize = 120;

// Sizes in units; a unit is a pixel, two on a panel of 1400 rows and more.
const W: i32 = 300;
const PAD: i32 = 14;
const MARGIN: usize = 12;
const COMPACT_H: i32 = 236;
const VERDICT_H: i32 = 46;
/// The line that stands there instead when all is well.
const RULE_H: i32 = 6;
const ROW: i32 = 18;
/// How much of each of the first and last rows the rounded corners leave to the picture.
const CORNER: [usize; 6] = [6, 4, 3, 2, 1, 1];

const BG: Color = rgb(24, 25, 28);
const BAND: Color = rgb(36, 37, 41);
const FG: Color = rgb(244, 244, 240);
const DIM: Color = rgb(156, 156, 152);
const TRACK: Color = rgb(66, 64, 62);
const ORANGE: Color = rgb(240, 138, 60);
const FILL: Color = rgb(68, 37, 17);
/// The happy Mac's screen.
const CYAN: Color = rgb(155, 224, 232);
const ALERT: Color = rgb(255, 176, 0);

static LOGO: &[u8] = include_bytes!("../../assets/logo-31x40.bgra");
static LOGO_2X: &[u8] = include_bytes!("../../assets/logo-61x80.bgra");

/// One sample of everything the card shows, published by the sampler thread.
#[derive(Default)]
pub struct Card {
    /// At least one sample window has been taken.
    pub valid: bool,
    pub fps: f64,
    pub mbps: f64,
    /// Consecutive sample windows in which no picture came out of the decoder.
    pub empty_windows: u8,
    /// Since the last frame reached the panel; `None` if none ever did.
    pub age_ms: Option<u64>,
    /// Something, if only a keepalive, arrived in the last few seconds.
    pub link_alive: bool,
    /// Mirroring one of the Mac's own displays rather than extending it.
    pub clone: bool,
    pub version: String,
    /// Of the last minute: fps of the slowest 1% and 0.1% of frames, and the longest gap in ms.
    pub lows: Option<(f64, f64, f64)>,
    /// Decoding, over the last seconds: mean and p95, ms.
    pub decode: Option<(f64, f64)>,
    /// Share of the frames of the last seconds that arrived late, against the quickest ones.
    pub late: f64,
    /// (fps, Mbit/s), oldest first, at most `HISTORY`.
    pub history: Vec<(f32, f32)>,
    pub rows: Vec<(&'static str, Field)>,
}

impl Card {
    fn still(&self) -> bool {
        self.age_ms.is_some_and(|a| a > STILL_MS)
    }

    /// What holds the stream back, and what to do about it. The flag: it needs attention.
    pub fn verdict(&self) -> (bool, String, String) {
        let say = |alert, title: &str, text: String| (alert, title.to_string(), text);
        if !self.valid || self.age_ms.is_none() {
            return say(false, "Waiting for the first picture", String::new());
        }
        let age = self.age_ms.unwrap_or(0) as f64 / 1000.0;
        if self.still() && !self.link_alive {
            return say(true, "Nothing arrives from the Mac", format!("Last picture {age:.0} s ago. Check the network."));
        }
        if self.still() {
            return say(false, "Still picture", "Nothing changes on the Mac, so nothing is sent.".into());
        }
        if self.empty_windows >= EMPTY_WINDOWS_FOR_ALERT {
            return say(true, "No picture decoded", "Data arrives, but no picture comes out of it.".into());
        }
        // What a frame has at 60 a second.
        const BUDGET: f64 = 1000.0 / 60.0;
        let (mean, p95) = self.decode.unwrap_or((0.0, 0.0));
        if mean > BUDGET * 0.8 {
            return say(true, "This computer is the limit", format!("Decoding takes {mean:.0} ms a frame. Try a lower bitrate."));
        }
        if self.late > 0.1 {
            return if p95 > BUDGET {
                say(true, "This computer is the limit", format!("Some frames take {p95:.0} ms to decode."))
            } else {
                say(true, "The network is the limit", format!("{:.0}% of the frames arrive late.", self.late * 100.0))
            };
        }
        say(false, "Running smoothly", format!("Decoding takes {mean:.1} of the {BUDGET:.1} ms a frame has."))
    }
}

/// The smallest round number that `v` fits under.
fn round_up(v: f32) -> f32 {
    let mut unit = 1.0;
    loop {
        for k in [1.0, 2.0, 5.0] {
            if v <= k * unit {
                return k * unit;
            }
        }
        unit *= 10.0;
    }
}

pub struct Hud {
    card: Canvas,
    /// Frame size `card` was laid out for.
    geom: (usize, usize),
    painted: bool,
    open: bool,
    last_draw: Option<Instant>,
    min_interval: Duration,
    /// The picture under the card, and where: width of the frame, bytes per row, rows. Zero rows
    /// when the frame it was cut from no longer carries the card.
    under: Vec<u8>,
    under_at: (usize, usize, usize),
}

impl Hud {
    pub fn new() -> Self {
        Hud {
            card: Canvas::new(0, 0), geom: (0, 0), painted: false, open: false, last_draw: None,
            min_interval: Duration::from_millis(250), under: Vec::new(), under_at: (0, 0, 0),
        }
    }

    pub fn with_min_interval(mut self, d: Duration) -> Self {
        self.min_interval = d;
        self
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open or close the detailed view; the next `compose` paints it.
    pub fn set_open(&mut self, open: bool) {
        if open != self.open {
            self.open = open;
            self.last_draw = None;
        }
    }

    /// Whether a repaint is due.
    pub fn wants_redraw(&self) -> bool {
        self.last_draw.map_or(true, |t| t.elapsed() >= self.min_interval)
    }

    /// Put back what the last `compose` covered in `frame`. Once: after it there is nothing to undo.
    pub fn restore_under(&mut self, frame: &mut [u8], w: usize, h: usize) {
        let (uw, row, rows) = std::mem::take(&mut self.under_at);
        if uw != w || rows == 0 || frame.len() < w * h * 4 || MARGIN + rows > h {
            return;
        }
        for (y, src) in self.under[..row * rows].chunks_exact(row).enumerate() {
            let o = ((MARGIN + y) * w + MARGIN) * 4;
            frame[o..o + row].copy_from_slice(src);
        }
    }

    /// Rows from the top of the frame that the card reaches into.
    pub fn rows(&self) -> usize {
        MARGIN + self.under_at.2
    }

    /// The frame that carried the card is gone.
    pub fn forget_under(&mut self) {
        self.under_at = (0, 0, 0);
    }

    /// Draw the card into `frame`, `w * h` BGRA pixels that do not carry it yet. Whether it did: a
    /// frame too small for the card is left alone.
    pub fn compose(&mut self, frame: &mut [u8], w: usize, h: usize, card: &Arc<Card>) -> bool {
        if self.geom != (w, h) {
            self.geom = (w, h);
            self.painted = false;
        }
        let u = if h >= 1400 { 2 } else { 1 };
        let room = (h.saturating_sub(2 * MARGIN) / u) as i32;
        if w < W as usize * u + 2 * MARGIN || room < COMPACT_H || frame.len() < w * h * 4 {
            return false;
        }
        if !self.painted || self.wants_redraw() {
            self.last_draw = Some(Instant::now());
            self.painted = true;
            self.paint(card, u as i32, room);
        }
        let (row, rows) = (self.card.w * 4, self.card.h);
        self.under.resize(row * rows, 0);
        self.under_at = (w, row, rows);
        for y in 0..rows {
            let o = ((MARGIN + y) * w + MARGIN) * 4;
            let dst = &mut frame[o..o + row];
            self.under[y * row..(y + 1) * row].copy_from_slice(dst);
            let cut = CORNER.get(y.min(rows - 1 - y) / u).copied().unwrap_or(0) * u * 4;
            dst[cut..row - cut].copy_from_slice(&self.card.px[y * row + cut..(y + 1) * row - cut]);
        }
        true
    }

    fn paint(&mut self, c: &Card, u: i32, room: i32) {
        // The verdict is there only when something is wrong.
        let problem = Some(c.verdict()).filter(|v| self.open && v.0);
        let above = if problem.is_some() { VERDICT_H } else { RULE_H };
        // Rows that do not fit a small panel are left out from the end.
        let rows = if self.open { ((room - COMPACT_H - above) / ROW).clamp(0, c.rows.len() as i32) } else { 0 };
        let h = COMPACT_H + if self.open { above + rows * ROW } else { 0 };
        let (pw, ph) = ((W * u) as usize, (h * u) as usize);
        if (self.card.w, self.card.h) != (pw, ph) {
            self.card = Canvas::new(pw, ph);
        }
        let mut p = Pen { cv: &mut self.card, u };
        p.cv.clear(BG);
        head(&mut p, c);
        chart(&mut p, c, 108, 66);

        for (x, label, value) in [
            (PAD, "1% low", c.lows.map(|l| format!("{:.0}", l.0))),
            (82, "0.1% low", c.lows.map(|l| format!("{:.0}", l.1))),
            (162, "Longest, last minute", c.lows.map(|l| format!("{:.1} ms", l.2))),
        ] {
            p.text(x, 186, label, 7.0, DIM);
            let dim = value.is_none();
            p.text(x, 199, value.as_deref().unwrap_or("--"), 9.0, if dim { DIM } else { FG });
        }

        let mut y = 216;
        if self.open {
            if let Some((_, title, text)) = &problem {
                p.fill(0, y, W, VERDICT_H - 4, BAND);
                p.text(PAD, y + 8, title, 9.0, ALERT);
                p.text(PAD, y + 25, text, 7.0, DIM);
            } else {
                p.fill(0, y, W, 1, BAND);
            }
            y += above + 2;
            for (label, f) in &c.rows[..rows as usize] {
                reading(&mut p, y, label, f);
                y += ROW;
            }
        }
        // The keys that work while the card is up, and nowhere else.
        p.text(PAD, h - 15, if self.open { "F7 close" } else { "F7 open" }, 6.0, DIM);
        p.right(W - PAD, h - 15, if crate::kbdlight::present() {
            "F1-2 screen  F3-4 pointer  F5-6 keys  F10-12 sound"
        } else {
            "F1 F2 brightness   F3 F4 pointer   F10-F12 sound"
        }, 6.0, DIM);
    }
}

impl Default for Hud {
    fn default() -> Self {
        Self::new()
    }
}

/// Draws in units.
struct Pen<'a> {
    cv: &'a mut Canvas,
    u: i32,
}

impl Pen<'_> {
    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        let u = self.u;
        self.cv.fill(x * u, y * u, w * u, h * u, c);
    }
    /// `cap`: height of the capitals.
    fn text(&mut self, x: i32, y: i32, s: &str, cap: f32, c: Color) -> i32 {
        self.slanted(x, y, s, cap, 0.0, c)
    }
    /// Returns where the text ends.
    fn slanted(&mut self, x: i32, y: i32, s: &str, cap: f32, slant: f32, c: Color) -> i32 {
        let (u, cap) = (self.u, cap * self.u as f32);
        self.cv.text_sized(x * u, y * u, s, cap, slant, c);
        x + (Canvas::width_sized(s, cap) + (slant * cap) as usize) as i32 / u
    }
    fn width(&self, s: &str, cap: f32) -> i32 {
        Canvas::width_sized(s, cap * self.u as f32) as i32 / self.u
    }
    fn right(&mut self, x: i32, y: i32, s: &str, cap: f32, c: Color) {
        let w = self.width(s, cap);
        self.text(x - w, y, s, cap, c);
    }
}

fn head(p: &mut Pen, c: &Card) {
    let (logo, lw) = if p.u == 1 { (LOGO, 31) } else { (LOGO_2X, 61) };
    p.cv.image(PAD * p.u, 14 * p.u, lw, logo);
    let fps = if c.valid { format!("{:.0}", c.fps) } else { "--".into() };
    let x = 10 + p.slanted(56, 16, &fps, 36.0, 0.18, if c.valid { FG } else { DIM });
    p.slanted(x, 17, "FPS", 11.0, 0.18, ORANGE);
    let rate = if c.valid { format!("{:.1}", c.mbps) } else { "--".into() };
    let after = p.text(x - 4, 38, &rate, 13.0, FG);
    p.text(after + 5, 43, "Mbit/s", 8.0, CYAN);
    p.right(W - PAD, 17, &c.version, 7.0, DIM);

    p.text(PAD, 66, if c.clone { "Mirroring the Mac" } else { "Extending the Mac" }, 8.0, FG);
    p.right(W - PAD, 66, &format!("H.264, {BACKEND}"), 7.0, DIM);
    p.fill(0, 82, W, 1, BAND);
    let x = p.text(PAD, 91, "FPS", 7.0, ORANGE);
    p.text(x + 10, 91, "Mbit/s", 7.0, CYAN);
    p.right(W - PAD, 91, "last minute", 7.0, DIM);
}

/// Frames per second as a filled area on the left scale, bandwidth as a line on the right one.
fn chart(p: &mut Pen, c: &Card, y: i32, h: i32) {
    let (x0, x1) = (40, W - 34);
    let peak = |f: fn(&(f32, f32)) -> f32| c.history.iter().map(f).fold(0.0, f32::max);
    let fps_top = if peak(|v| v.0) <= 66.0 { 60.0 } else { round_up(peak(|v| v.0)) };
    let rate_top = round_up(peak(|v| v.1).max(1.0));
    for (yy, k) in [(y, 1.0), (y + h / 2, 0.5)] {
        p.fill(x0, yy, x1 - x0, 1, BAND);
        p.right(x0 - 7, yy - 3, &format!("{}", fps_top * k), 7.0, DIM);
        p.text(x1 + 6, yy - 3, &format!("{}", rate_top * k), 7.0, DIM);
    }
    p.fill(x0, y + h, x1 - x0, 1, TRACK);
    if c.history.len() < 2 {
        return;
    }
    // In pixels from here on. The newest sample is at the right edge, whatever there is of the rest.
    let u = p.u;
    let (left, right, top, height) = (x0 * u, x1 * u, y * u, (h * u) as f32);
    let step = (right - left - 1) as f32 / (HISTORY - 1) as f32;
    let n = c.history.len();
    let at = |x: i32| {
        let back = (right - 1 - x) as f32 / step;
        let (i, t) = (back as usize, back.fract());
        let new = c.history.get((n - 1).checked_sub(i)?)?;
        let old = if t > 0.0 { c.history.get((n - 1).checked_sub(i + 1)?)? } else { new };
        Some((new.0 + (old.0 - new.0) * t, new.1 + (old.1 - new.1) * t))
    };
    let row = |v: f32, max: f32| top + (height * (1.0 - (v / max).clamp(0.0, 1.0))) as i32;
    let bottom = top + height as i32;
    let mut last: Option<(i32, i32)> = None;
    for pass in 0..2 {
        for x in left..right {
            let Some((fps, rate)) = at(x) else { continue };
            let (a, b) = (row(fps, fps_top), row(rate, rate_top));
            let (now, color) = if pass == 0 { (a, ORANGE) } else { (b, CYAN) };
            if pass == 0 {
                p.cv.fill(x, a, 1, bottom - a, FILL);
            }
            // Joined to the column before, so a jump stays a line.
            let from = last.map_or(now, |l| if pass == 0 { l.0 } else { l.1 });
            p.cv.fill(x, now.min(from), 1, (now - from).abs() + u, color);
            last = Some((a, b));
        }
        last = None;
    }
}

/// Label, bar where there is one, value at the right edge.
fn reading(p: &mut Pen, y: i32, label: &str, f: &Field) {
    let end = p.text(PAD, y, label, 7.0, DIM);
    p.right(W - PAD, y, &f.text, 7.0, if f.dim { DIM } else { FG });
    let (x, w) = (118, 76);
    // A long value has the place of the bar.
    if let Some(v) = f.bar.filter(|_| end < x && W - PAD - p.width(&f.text, 7.0) > x + w + 6) {
        p.fill(x, y + 2, w, 4, TRACK);
        let (u, v) = (p.u, v.clamp(0.0, 1.0));
        p.cv.fill(x * u, (y + 2) * u, ((w * u) as f32 * v) as i32, 4 * u, if f.load && v > 0.9 { ALERT } else { FG });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Card {
        Card {
            valid: true, fps: 59.8, mbps: 6.2, age_ms: Some(10), link_alive: true, version: "2026-12-22".into(),
            lows: Some((31.0, 14.0, 71.4)), decode: Some((5.2, 8.4)),
            history: (0..HISTORY).map(|i| {
                let t = i as f32;
                (58.0 + (t * 1.7).sin() * 2.0 - if i % 37 == 5 { 22.0 } else { 0.0 }, 4.0 + (t / 9.0).sin() * 3.0)
            }).collect(),
            rows: vec![
                ("CPU", Field::load("14%".into(), 0.14)), ("Busiest core", Field::load("96%".into(), 0.96)),
                ("Clock", Field::bar("1701 MHz".into(), 0.95)), ("Battery", Field::bar("63% charging".into(), 0.63)),
                ("Power", Field::new("11.2 W, 2h05m left".into())), ("Decode", Field::load("5.2 ms, p95 8.4".into(), 0.31)),
                ("Image brightness", Field::bar("80%".into(), 0.8)), ("Waiting to decode", Field::placeholder("--")),
            ],
            ..Default::default()
        }
    }

    fn picture(w: usize, h: usize) -> Vec<u8> {
        (0..w * h * 4).map(|i| if i % 4 == 3 { 255 } else { (i / 7) as u8 }).collect()
    }

    #[test]
    fn covers_its_box_and_puts_the_picture_back() {
        for (w, h) in [(1366usize, 768usize), (1024, 600), (640, 480), (2560, 1600)] {
            let clean = picture(w, h);
            let mut f = clean.clone();
            let mut hud = Hud::new();
            for open in [false, true, false] {
                hud.set_open(open);
                assert!(hud.compose(&mut f, w, h, &Arc::new(card())));
                let (cw, ch) = (hud.card.w, hud.card.h);
                assert!(MARGIN + ch <= h && MARGIN + cw <= w);
                for y in 0..h {
                    for x in 0..w {
                        let inside = (MARGIN..MARGIN + cw).contains(&x) && (MARGIN..MARGIN + ch).contains(&y);
                        let o = (y * w + x) * 4;
                        assert!(inside || f[o..o + 4] == clean[o..o + 4], "{x},{y} outside the card changed");
                    }
                }
                let corner = (MARGIN * w + MARGIN) * 4;
                assert_eq!(f[corner..corner + 4], clean[corner..corner + 4], "the corner is round");
                hud.restore_under(&mut f, w, h);
                assert!(f == clean, "restored at {w}x{h}");
            }
            // Nothing to undo: a second restore must not paste old pixels into another frame.
            let mut other = vec![9u8; w * h * 4];
            hud.restore_under(&mut other, w, h);
            assert!(other.iter().all(|&b| b == 9));
        }
    }

    #[test]
    fn every_frame_carries_the_same_card_between_repaints() {
        let mut hud = Hud::new().with_min_interval(Duration::from_secs(60));
        let (mut a, mut b) = (picture(800, 600), picture(800, 600));
        assert!(hud.compose(&mut a, 800, 600, &Arc::new(card())));
        hud.forget_under();
        assert!(!hud.wants_redraw());
        assert!(hud.compose(&mut b, 800, 600, &Arc::new(Card::default())), "not due, but still drawn");
        assert!(a == b);
        hud.set_open(true);
        assert!(hud.wants_redraw(), "opening does not wait for the cadence");
    }

    #[test]
    fn a_small_or_short_frame_is_left_alone() {
        let mut hud = Hud::new();
        let mut f = vec![7u8; 200 * 100 * 4];
        assert!(!hud.compose(&mut f, 200, 100, &Arc::new(card())));
        assert!(!hud.compose(&mut f, 1366, 768, &Arc::new(card())));
        assert!(f.iter().all(|&b| b == 7));
    }

    #[test]
    fn says_what_the_limit_is() {
        let title = |c: Card| { let v = c.verdict(); (v.0, v.1) };
        assert_eq!(title(card()), (false, "Running smoothly".into()));
        assert_eq!(title(Card::default()), (false, "Waiting for the first picture".into()));
        assert_eq!(title(Card { age_ms: Some(4000), ..card() }), (false, "Still picture".into()));
        assert_eq!(title(Card { age_ms: Some(4000), link_alive: false, ..card() }), (true, "Nothing arrives from the Mac".into()));
        assert_eq!(title(Card { empty_windows: 6, ..card() }), (true, "No picture decoded".into()));
        assert_eq!(title(Card { decode: Some((15.0, 22.0)), ..card() }), (true, "This computer is the limit".into()));
        assert_eq!(title(Card { late: 0.3, ..card() }), (true, "The network is the limit".into()));
    }

    #[test]
    fn verdicts_and_readings_fit_the_card() {
        let w = |s: &str, cap| Canvas::width_sized(s, cap) as i32;
        for c in [card(), Card { age_ms: Some(120_000), link_alive: false, ..card() }, Card { age_ms: Some(4000), ..card() },
                  Card { empty_windows: 6, ..card() }, Card { decode: Some((45.0, 80.0)), ..card() },
                  Card { late: 0.3, ..card() }, Card { late: 0.3, decode: Some((9.0, 80.0)), ..card() }] {
            let (_, title, text) = c.verdict();
            assert!(w(&title, 9.0) <= W - 2 * PAD && w(&text, 7.0) <= W - 2 * PAD, "{title:?} {text:?}");
        }
    }

    #[test]
    fn chart_scales_are_round() {
        assert_eq!([0.3, 1.0, 1.2, 4.9, 5.1, 12.0, 70.0].map(round_up), [1.0, 1.0, 2.0, 5.0, 10.0, 20.0, 100.0]);
    }

    /// `HUD_SHOT=dir cargo test hud_shot` writes the card as PPM pictures, to look at.
    #[test]
    fn hud_shot() {
        let Ok(dir) = std::env::var("HUD_SHOT") else { return };
        for (name, w, h, open) in [("compact", 1366, 768, false), ("open", 1366, 768, true), ("open2x", 2560, 1600, true)] {
            let mut f = picture(w, h);
            let mut hud = Hud::new();
            hud.set_open(open);
            hud.compose(&mut f, w, h, &Arc::new(card()));
            let (cw, ch) = (hud.card.w + 2 * MARGIN, hud.card.h + 2 * MARGIN);
            let mut out = format!("P6 {cw} {ch} 255\n").into_bytes();
            for y in 0..ch {
                for x in 0..cw {
                    let o = (y * w + x) * 4;
                    out.extend([f[o + 2], f[o + 1], f[o]]);
                }
            }
            std::fs::write(format!("{dir}/{name}.ppm"), out).unwrap();
        }
    }
}
