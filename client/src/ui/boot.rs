//! The boot screen and the boot-log view.
//!
//! The kernel boots quiet and the console is never shown; `mrsd` is the first
//! thing on screen. Until the machine has an address (or a few seconds have
//! passed) it shows this: the name of the project, a bar that sweeps, and one
//! line saying what it is waiting for. Pressing Shift swaps it for the log the
//! console would have shown (dmesg and the appliance's own log), scrollable.

use std::time::{Duration, Instant};

use super::canvas::{dim, rgb, units, Canvas, Color, BLACK};
use super::keymap::UiKey;

const FG: Color = rgb(225, 225, 235);
const DIM: Color = rgb(120, 120, 132);
const FAINT: Color = rgb(50, 50, 60);
const ACCENT: Color = rgb(90, 150, 255);

/// Minimum time on the boot screen, so a fast network does not make it flash.
pub const MIN_BOOT: Duration = Duration::from_millis(1500);
/// Give up waiting for an address after this long and show the standby screen.
pub const MAX_BOOT: Duration = Duration::from_secs(12);

/// Bar position in `0.0..=1.0` at `t` seconds: a triangle wave, so the sweep
/// reverses smoothly rather than jumping back.
pub fn sweep(t: f64) -> f64 {
    let p = (t / 1.6).fract();
    let tri = if p < 0.5 { p * 2.0 } else { (1.0 - p) * 2.0 };
    // ease in/out
    tri * tri * (3.0 - 2.0 * tri)
}

pub fn render(cv: &mut Canvas, elapsed: Duration, status: &str) {
    cv.clear(BLACK);
    let (w, h) = (cv.w as i32, cv.h as i32);
    let u = (cv.h / 384).max(1);
    let cx = w / 2;

    let title = "macRemoteScreen";
    let s = Canvas::fit_scale(title, cv.w * 6 / 10, 12);
    let ty = h * 36 / 100;
    cv.text_centered(cx, ty, title, s, FG);

    // The sweeping bar.
    let bw = (w * 28 / 100).max(40);
    let bh = (3 * u) as i32;
    let by = ty + units(7, s) + units(26, u);
    let bx = cx - bw / 2;
    cv.fill(bx, by, bw, bh, FAINT);
    let seg = bw / 5;
    let t = elapsed.as_secs_f64();
    let x = bx + ((bw - seg) as f64 * sweep(t)) as i32;
    cv.fill(x, by, seg, bh, ACCENT);

    cv.text_centered(cx, by + units(18, u), status, 2 * u, DIM);
    cv.text_centered(cx, h - units(24, u), "Shift: boot log", u, dim(DIM, 140));
}

/// dmesg plus the appliance log, wrapped to `cols` and scrollable.
pub struct LogView {
    lines: Vec<String>,
    /// How many lines up from the bottom the view is scrolled.
    up: usize,
    loaded: Option<Instant>,
}

impl LogView {
    pub fn new() -> Self {
        LogView { lines: Vec::new(), up: 0, loaded: None }
    }

    /// (Re)read the logs; at most once a second.
    pub fn refresh(&mut self, now: Instant) {
        if self.loaded.map_or(false, |t| now.duration_since(t) < Duration::from_secs(1)) {
            return;
        }
        self.loaded = Some(now);
        let mut v = Vec::new();
        if let Ok(o) = std::process::Command::new("dmesg").stderr(std::process::Stdio::null()).output() {
            v.extend(String::from_utf8_lossy(&o.stdout).lines().map(str::to_string));
        }
        for (what, path) in [("appliance", "/var/log/mrs.log"), ("sshd", "/var/log/sshd.log")] {
            if let Some(t) = std::fs::read_to_string(path).ok().filter(|t| !t.is_empty()) {
                v.push(format!("--- {what} log ---"));
                v.extend(t.lines().map(str::to_string));
            }
        }
        if v.is_empty() {
            v.push("(no log available)".into());
        }
        let keep = v.len().saturating_sub(3000);
        self.lines = v.split_off(keep);
    }

    pub fn set_lines(&mut self, lines: Vec<String>) {
        self.lines = lines;
        self.loaded = Some(Instant::now());
    }

    pub fn key(&mut self, k: UiKey, page: usize) {
        match k {
            UiKey::Up => self.up = (self.up + 1).min(self.lines.len()),
            UiKey::Down => self.up = self.up.saturating_sub(1),
            UiKey::PageUp => self.up = (self.up + page).min(self.lines.len()),
            UiKey::PageDown => self.up = self.up.saturating_sub(page),
            _ => {}
        }
    }

    /// Wrap to `cols`, keeping order.
    fn wrapped(&self, cols: usize) -> Vec<&str> {
        let mut out = Vec::new();
        for l in &self.lines {
            if l.is_empty() {
                out.push("");
                continue;
            }
            let mut rest = l.as_str();
            while !rest.is_empty() {
                let cut = rest.char_indices().nth(cols).map_or(rest.len(), |(i, _)| i);
                out.push(&rest[..cut]);
                rest = &rest[cut..];
            }
        }
        out
    }

    pub fn page_rows(cv: &Canvas) -> usize {
        let s = Self::scale(cv);
        (cv.h / units(9, s) as usize).saturating_sub(2).max(1)
    }

    fn scale(cv: &Canvas) -> usize {
        if cv.w >= 1280 && cv.h >= 720 { 2 } else { 1 }
    }

    pub fn render(&self, cv: &mut Canvas) {
        cv.clear(BLACK);
        let s = Self::scale(cv);
        let lh = units(9, s) as usize;
        let cols = (cv.w.saturating_sub(16)) / units(6, s) as usize;
        let rows = Self::page_rows(cv);
        let all = self.wrapped(cols.max(10));
        let end = all.len().saturating_sub(self.up.min(all.len().saturating_sub(1)));
        let start = end.saturating_sub(rows);
        for (i, l) in all[start..end].iter().enumerate() {
            let c = if l.contains("rror") || l.contains("fail") || l.contains("WARN") { rgb(255, 176, 0) } else { rgb(170, 175, 185) };
            cv.text(8, 8 + (i * lh) as i32, l, s, c);
        }
        let foot = format!("boot log  {}-{} of {}   Up/Down PgUp/PgDn scroll   Shift or Esc closes", start + 1, end, all.len());
        cv.fill(0, (cv.h - lh - 6) as i32, cv.w as i32, 1, FAINT);
        cv.text(8, (cv.h - lh - 2) as i32, &foot, s, DIM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_stays_in_range_and_reverses() {
        let mut seen_max = 0.0f64;
        for i in 0..=160 {
            let v = sweep(i as f64 / 50.0);
            assert!((0.0..=1.0).contains(&v), "{v}");
            seen_max = seen_max.max(v);
        }
        assert!(seen_max > 0.99);
        assert!(sweep(0.0) < 0.01);
        assert!(sweep(0.8) > 0.99, "halfway through the period is the far end");
        assert!(sweep(1.6) < 0.01, "and it returns");
    }

    #[test]
    fn log_view_wraps_scrolls_and_clamps() {
        let mut lv = LogView::new();
        lv.set_lines((0..200).map(|i| format!("line {i} {}", "x".repeat(300))).collect());
        let mut cv = Canvas::new(1366, 768);
        lv.render(&mut cv);
        assert!(cv.px.iter().any(|&b| b != 0));
        for _ in 0..10_000 {
            lv.key(UiKey::PageUp, 30);
        }
        lv.render(&mut cv); // fully scrolled up: no panic
        for _ in 0..10_000 {
            lv.key(UiKey::PageDown, 30);
        }
        assert_eq!(lv.up, 0);
    }

    #[test]
    fn empty_log_renders() {
        let mut lv = LogView::new();
        lv.set_lines(vec![]);
        let mut cv = Canvas::new(320, 200);
        lv.render(&mut cv);
    }

    #[test]
    fn boot_screen_draws_at_several_sizes() {
        for (w, h) in [(1366, 768), (1024, 768), (640, 480)] {
            let mut cv = Canvas::new(w, h);
            render(&mut cv, Duration::from_millis(900), "Waiting for network...");
            assert!(cv.px.iter().any(|&b| b != 0));
        }
    }
}
