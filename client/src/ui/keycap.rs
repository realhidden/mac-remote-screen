//! Key hints drawn as little key caps: `[Enter] join`. One look for every screen.

use super::canvas::{rgb, units, Canvas, Color, BLACK};

const FACE: Color = rgb(30, 30, 36);
const EDGE: Color = rgb(96, 96, 108);
const LETTER: Color = rgb(225, 225, 232);
const LABEL: Color = rgb(150, 150, 162);

/// Height of a cap, and from one line of hints to the next, in units of the text scale.
pub const CAP: i32 = 13;
pub const LINE: i32 = 18;

/// The keys, then what they do. "up", "down", "left" and "right" are drawn as arrows.
pub struct Hint {
    pub keys: &'static [&'static str],
    pub label: &'static str,
}

pub const fn hint(keys: &'static [&'static str], label: &'static str) -> Hint {
    Hint { keys, label }
}

fn arrow(key: &str) -> Option<(i32, i32)> {
    match key {
        "up" => Some((0, -1)),
        "down" => Some((0, 1)),
        "left" => Some((-1, 0)),
        "right" => Some((1, 0)),
        _ => None,
    }
}

fn cap_width(key: &str, u: usize) -> i32 {
    let text = if arrow(key).is_some() { 0 } else { Canvas::text_width(key, u) as i32 + units(8, u) };
    text.max(units(CAP, u))
}

pub fn keys_width(keys: &[&str], u: usize) -> i32 {
    keys.iter().map(|k| cap_width(k, u) + units(2, u)).sum::<i32>() - units(2, u)
}

fn width(h: &Hint, u: usize) -> i32 {
    keys_width(h.keys, u) + units(5, u) + Canvas::text_width(h.label, u) as i32
}

/// The caps alone, from `x`, tops at `y`.
pub fn draw_keys(cv: &mut Canvas, mut x: i32, y: i32, u: usize, keys: &[&str], accent: Option<Color>) {
    let uu = u as i32;
    let (edge, letter) = (accent.unwrap_or(EDGE), accent.unwrap_or(LETTER));
    for key in keys {
        let (w, h) = (cap_width(key, u), units(CAP, u));
        cv.fill(x, y, w, h, FACE);
        cv.outline(x, y, w, h, (uu / 2).max(1), edge);
        cv.fill(x, y + h - uu, w, uu, edge); // the front of the key
        let r = (uu / 2).max(1);
        for (cx, cy) in [(x, y), (x + w - r, y), (x, y + h - r), (x + w - r, y + h - r)] {
            cv.fill(cx, cy, r, r, BLACK);
        }
        if let Some((dx, dy)) = arrow(key) {
            let (mx, my) = (x + w / 2, y + h / 2 - uu / 2);
            let n = units(3, u); // a triangle, row by row from its tip
            for i in 0..n {
                let at = i - n / 2;
                if dx == 0 {
                    cv.fill(mx - i, my - dy * at, 2 * i + 1, 1, letter);
                } else {
                    cv.fill(mx - dx * at, my - i, 1, 2 * i + 1, letter);
                }
            }
        } else {
            cv.text_centered(x + w / 2, y + units(3, u) - uu / 2, key, u, letter);
        }
        x += w + units(2, u);
    }
}

/// A line of hints ending at `right`, the caps ending at `bottom`.
pub fn draw(cv: &mut Canvas, right: i32, bottom: i32, u: usize, hints: &[Hint]) {
    let uu = u as i32;
    let gap = units(9, u);
    let mut x = right + gap - hints.iter().map(|h| width(h, u) + gap).sum::<i32>();
    let y = bottom - units(CAP, u);
    for h in hints {
        draw_keys(cv, x, y, u, h.keys, None);
        cv.text(x + keys_width(h.keys, u) + units(5, u), y + units(3, u) - uu / 2, h.label, u, LABEL);
        x += width(h, u) + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_at_its_corner() {
        for u in [1, 2, 3] {
            let mut cv = Canvas::new(200 * u, 30 * u);
            let (right, bottom) = (190 * u, 25 * u);
            draw(&mut cv, right as i32, bottom as i32, u, &[hint(&["Enter"], "join"), hint(&["up", "down"], "select")]);
            let lit = |x: usize, y: usize| cv.px[(y * cv.w + x) * 4] != 0;
            assert!((0..cv.h).all(|y| (right + u..cv.w).all(|x| !lit(x, y))), "past the right edge, u={u}");
            assert!((bottom..cv.h).all(|y| (0..cv.w).all(|x| !lit(x, y))), "below the bottom, u={u}");
            assert!((0..cv.w).any(|x| lit(x, bottom - 1)));
        }
    }
}
