//! Pointer speed: one multiplier applied to every pointer delta (touchpad and mice alike) before
//! it goes to the Mac. Twelve steps from 0.2x to 3x, remembered on the stick.
//!
//! Adjusted from the standby screen (Left/Right) and, with the HUD up, with F3/F4. The raw
//! devices differ a lot (a MacBook pad reports far more counts than a USB mouse), hence a setting
//! rather than a constant. Fractions are carried over between events, so slow movement at a low
//! speed is not rounded away.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

pub const LEVELS: [u32; 12] = [200, 300, 400, 500, 600, 800, 1000, 1250, 1500, 2000, 2500, 3000]; // permille
/// A bit below 1x: the pads report a lot of counts, and 1x was reported as too sensitive.
pub const DEFAULT_LEVEL: usize = 4;
const FILE: &str = "/etc/mrs-pointer";

static LEVEL: AtomicUsize = AtomicUsize::new(DEFAULT_LEVEL);
static REMAINDER: Mutex<(i64, i64)> = Mutex::new((0, 0));

fn path() -> String {
    std::env::var("MRS_POINTER_FILE").unwrap_or_else(|_| FILE.to_string())
}

/// Load the saved level (once, at start). `MRS_POINTER_SPEED` (a multiplier like 0.8) overrides.
pub fn load() {
    if let Some(v) = std::env::var("MRS_POINTER_SPEED").ok().and_then(|v| v.parse::<f64>().ok()) {
        LEVEL.store(nearest((v * 1000.0) as u32), Ordering::Relaxed);
        return;
    }
    if let Ok(s) = std::fs::read_to_string(path()) {
        if let Ok(l) = s.trim().parse::<usize>() {
            LEVEL.store(l.min(LEVELS.len() - 1), Ordering::Relaxed);
        }
    }
}

fn nearest(permille: u32) -> usize {
    (0..LEVELS.len()).min_by_key(|&i| (LEVELS[i] as i64 - permille as i64).abs()).unwrap_or(DEFAULT_LEVEL)
}

pub fn level() -> usize {
    LEVEL.load(Ordering::Relaxed).min(LEVELS.len() - 1)
}

pub fn permille() -> u32 {
    LEVELS[level()]
}

/// "0.6x"
pub fn label() -> String {
    let v = permille() as f64 / 1000.0;
    if permille() % 100 == 0 { format!("{v:.1}x") } else { format!("{v:.2}x") }
}

/// Move one step (+1 faster, -1 slower), save it, and say where it ended up.
pub fn step(dir: i32) -> usize {
    let l = (level() as i32 + dir).clamp(0, LEVELS.len() as i32 - 1) as usize;
    LEVEL.store(l, Ordering::Relaxed);
    let _ = std::fs::write(path(), format!("{l}\n"));
    log::info!("[MRS 29] pointer speed {}x", LEVELS[l] as f64 / 1000.0);
    l
}

/// Set from the Mac app (its per-screen setting, sent in the handshake as `pointer=<permille>`):
/// the nearest step, saved like a local change so both places show the same speed.
pub fn set_permille(p: u32) {
    let l = nearest(p);
    if l != level() {
        LEVEL.store(l, Ordering::Relaxed);
        let _ = std::fs::write(path(), format!("{l}\n"));
        log::info!("[MRS 29] pointer speed {}x (set by the Mac)", LEVELS[l] as f64 / 1000.0);
    }
}

/// A bar for the settings row: `[####------]`.
pub fn bar() -> String {
    let n = LEVELS.len();
    format!("[{}{}]", "#".repeat(level() + 1), "-".repeat(n - level() - 1))
}

/// Scale a delta pair, keeping the fractional parts for the next call.
pub fn scale(dx: i32, dy: i32) -> (i32, i32) {
    scale_with(dx, dy, permille())
}

pub fn scale_with(dx: i32, dy: i32, permille: u32) -> (i32, i32) {
    if permille == 1000 {
        return (dx, dy);
    }
    let mut r = REMAINDER.lock().unwrap_or_else(|p| p.into_inner());
    let vx = dx as i64 * permille as i64 + r.0;
    let vy = dy as i64 * permille as i64 + r.1;
    let (ox, oy) = (vx / 1000, vy / 1000);
    r.0 = vx - ox * 1000;
    r.1 = vy - oy * 1000;
    (ox as i32, oy as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_movement_is_not_lost_to_rounding() {
        // At 0.5x, ten single-count moves still make five counts.
        let mut total = 0;
        for _ in 0..10 {
            total += scale_with(1, 0, 500).0;
        }
        assert!((4..=5).contains(&total), "{total}");
    }

    #[test]
    fn faster_scales_up_and_one_is_untouched() {
        assert_eq!(scale_with(7, -3, 1000), (7, -3));
        assert_eq!(scale_with(10, 0, 2000).0, 20);
    }

    #[test]
    fn levels_are_ordered_and_the_default_is_below_one() {
        assert!(LEVELS.windows(2).all(|w| w[0] < w[1]));
        assert!(LEVELS[DEFAULT_LEVEL] < 1000);
        assert_eq!(nearest(1000), 6);
        assert_eq!(nearest(10), 0);
    }

    #[test]
    fn the_bar_shows_the_level() {
        assert_eq!(bar().len(), LEVELS.len() + 2);
        assert!(bar().starts_with("[#"));
    }
}
