//! The help screen's backdrop, after the 8-bit demos: a dithered plasma, a starfield, copper bars
//! and a sine scroller. All in big pixels and few, dark shades, so text on top stays readable and
//! an old CPU can keep up: the plasma is one table lookup per cell, not per pixel.

use super::canvas::{Canvas, Color};

const STARS: u32 = 90;
/// Shades in the plasma, black included.
const SHADES: usize = 7;
/// 4x4 ordered dither.
const BAYER: [i32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

pub struct Demo {
    sin: [i32; 256],
    /// The scroll text as a bitmap, one byte a pixel, `text_h` rows.
    text: Vec<u8>,
    text_w: usize,
    text_h: usize,
}

fn hash(n: u32) -> u32 {
    let n = (n ^ 0x9e37_79b9).wrapping_mul(0x85eb_ca6b);
    let n = (n ^ (n >> 13)).wrapping_mul(0xc2b2_ae35);
    n ^ (n >> 16)
}

fn mix(c: Color, bright: f32) -> Color {
    let f = |v: u8| (v as f32 * bright).min(255.0) as u8;
    [f(c[0]), f(c[1]), f(c[2]), 255]
}

/// `c` with its channels turned by `by` (0 to 3) thirds of the colour wheel.
fn turn(c: Color, by: f32) -> Color {
    let by = by.rem_euclid(3.0);
    let (i, f) = (by as usize, by.fract());
    let ch = |k: usize| (c[(k + i) % 3] as f32 * (1.0 - f) + c[(k + i + 1) % 3] as f32 * f) as u8;
    [ch(0), ch(1), ch(2), 255]
}

impl Demo {
    pub fn new(message: &str) -> Demo {
        let mut sin = [0; 256];
        for (i, s) in sin.iter_mut().enumerate() {
            *s = ((i as f32 * std::f32::consts::TAU / 256.0).sin() * 127.0) as i32;
        }
        let (w, h) = (Canvas::text_width(message, 2) + 2, 20);
        let mut cv = Canvas::new(w, h);
        cv.text(1, 1, message, 2, [255; 4]);
        let text = cv.px.chunks_exact(4).map(|p| (p[0] > 100) as u8).collect();
        Demo { sin, text, text_w: w, text_h: h }
    }

    /// Paint the whole canvas for `t` seconds in, in shades of `c`. The scroller runs around `sy`.
    pub fn draw(&self, cv: &mut Canvas, u: usize, t: f32, c: Color, sy: i32) {
        let up = (t / 0.8).min(1.0); // fades in
        self.plasma(cv, u, t, c, up);
        self.stars(cv, u, t, up);
        self.bars(cv, u, t, c, sy, up);
        self.scroller(cv, u, t, c, sy);
    }

    /// For a CPU that cannot repaint the screen at speed: the backdrop, standing still.
    pub fn draw_still(&self, cv: &mut Canvas, u: usize, c: Color) {
        self.plasma(cv, u, 5.0, c, 1.0);
        self.stars(cv, u, 5.0, 1.0);
    }

    /// And what moves over it, all within `strip_rows`.
    pub fn draw_strip(&self, cv: &mut Canvas, u: usize, t: f32, c: Color, sy: i32) {
        self.bars(cv, u, t, c, sy, (t / 0.8).min(1.0));
        self.scroller(cv, u, t, c, sy);
    }

    pub fn strip_rows(u: usize, sy: i32, h: usize) -> std::ops::Range<usize> {
        let reach = 36 * u as i32;
        (sy - reach).max(0) as usize..((sy + reach) as usize).min(h)
    }

    fn plasma(&self, cv: &mut Canvas, u: usize, t: f32, c: Color, up: f32) {
        let cell = 4 * u;
        let s = |v: i32| self.sin[(v & 255) as usize];
        let shades: [Color; SHADES] = std::array::from_fn(|i| {
            let k = i as f32 / (SHADES - 1) as f32;
            mix(turn(c, k * 0.9 + t * 0.05), k * k * 0.26 * up)
        });
        let (a, b, d) = ((t * 23.0) as i32, (t * 31.0) as i32, (t * 17.0) as i32);
        let mut row = vec![0u8; cv.w * 4];
        for (cy, rows) in cv.px.chunks_mut(cv.w * 4 * cell).enumerate() {
            let y = cy as i32;
            let (sy1, sy2) = (s(y * 3 - b), s(y * 2 + d));
            for (cx, px) in row.chunks_mut(cell * 4).enumerate() {
                let x = cx as i32;
                let v = s(x * 2 + a + sy2 / 4) + sy1 + s((x + y) * 2 - d) + s(x * 3 - y + s(y + a) / 3);
                // 0..=1016, to shades with the remainder dithered.
                let v = (v + 508) * (SHADES as i32 - 1) * 16 / 1017 + BAYER[(cy % 4) * 4 + cx % 4];
                let shade = shades[(v / 16).clamp(0, SHADES as i32 - 1) as usize];
                px.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&shade));
            }
            rows.chunks_exact_mut(row.len()).for_each(|r| r.copy_from_slice(&row));
        }
    }

    fn stars(&self, cv: &mut Canvas, u: usize, t: f32, up: f32) {
        let (w, h) = (cv.w as f32, cv.h as f32);
        for i in 0..STARS {
            let r = hash(i);
            let depth = 1.0 - ((r & 0xffff) as f32 / 65536.0 + t * 0.12).fract(); // 1 far, 0 here
            let way = ((r >> 16) as f32 / 65536.0) * std::f32::consts::TAU;
            let far = 0.05 + (hash(i + 1000) & 0xff) as f32 / 255.0 * 0.3;
            let reach = far / depth.max(0.05) * w * 0.5;
            let (x, y) = (w / 2.0 + way.cos() * reach, h / 2.0 + way.sin() * reach);
            let size = if depth < 0.35 { 2 * u } else { u } as i32;
            let l = ((1.0 - depth) * 120.0 * up) as u8;
            cv.fill(x as i32, y as i32, size, size, [l, l, l, 255]);
        }
    }

    fn bars(&self, cv: &mut Canvas, u: usize, t: f32, c: Color, sy: i32, up: f32) {
        let uu = u as i32;
        for i in 0..3 {
            let y = sy + ((t * 1.3 + i as f32 * 0.8).sin() * 26.0 * uu as f32) as i32;
            let c = turn(c, i as f32 * 0.6 + t * 0.1);
            for line in -4..=4i32 {
                let k = 1.0 - line.abs() as f32 / 5.0;
                cv.fill(0, y + line * uu, cv.w as i32, uu, mix(c, k * k * 0.42 * up));
            }
        }
    }

    fn scroller(&self, cv: &mut Canvas, u: usize, t: f32, c: Color, sy: i32) {
        let dot = (3 * u as i32 + 1) / 2;
        let run = self.text_w as i32 * dot + cv.w as i32;
        let left = cv.w as i32 - (t * 75.0 * u as f32) as i32 % run;
        let first = (-left / dot).max(0);
        for col in first..self.text_w as i32 {
            let x = left + col * dot;
            if x >= cv.w as i32 {
                break;
            }
            let wave = ((x as f32 / (46.0 * u as f32)) + t * 2.6).sin() * 12.0 * u as f32;
            for row in 0..self.text_h as i32 {
                if self.text[row as usize * self.text_w + col as usize] == 0 {
                    continue;
                }
                let y = sy + (row - self.text_h as i32 / 2) * dot + wave as i32;
                let c = turn(c, row as f32 * 0.045 + t * 0.2);
                cv.fill(x + u as i32, y + u as i32, dot, dot, mix(c, 0.12)); // shadow
                cv.fill(x, y, dot, dot, mix(c, 0.45 + 0.02 * row as f32));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_stays_in_its_rows() {
        let d = Demo::new("The quick brown fox jumps over the lazy dog");
        for (w, h, u) in [(1024, 768, 2), (640, 480, 1), (2560, 1600, 4)] {
            let sy = h as i32 * 77 / 100;
            let rows = Demo::strip_rows(u, sy, h);
            let mut inside = false;
            for t in 0..200 {
                let mut cv = Canvas::new(w, h);
                d.draw_strip(&mut cv, u, 1.0 + t as f32 * 0.23, [60, 220, 250, 255], sy);
                for (y, r) in cv.px.chunks(w * 4).enumerate() {
                    let lit = r.chunks(4).any(|p| p[..3] != [0; 3]);
                    assert!(!lit || rows.contains(&y), "row {y} of {w}x{h}, strip {rows:?}");
                    inside |= lit;
                }
            }
            assert!(inside);
        }
    }

    #[test]
    fn moves_and_stays_dark_where_the_text_is() {
        let d = Demo::new("hello");
        for (w, h, u) in [(1366, 768, 2), (1023, 767, 1), (2560, 1600, 4)] {
            let mut cv = Canvas::new(w, h);
            let mut last = vec![];
            for t in [0.0, 1.0, 7.5, 60.0, 4000.0] {
                d.draw(&mut cv, u, t, [60, 220, 250, 255], h as i32 * 3 / 4);
                assert_ne!(cv.px, last, "t={t}");
                last.clone_from(&cv.px);
                let top = &cv.px[..w * (h / 2) * 4];
                let bright = top.chunks(4).filter(|p| p[..3].iter().any(|&c| c > 80)).count();
                assert!(bright * 200 < w * h / 2, "{bright} bright pixels behind the text, t={t}");
            }
        }
    }
}
