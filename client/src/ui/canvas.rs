//! A tiny BGRA software canvas, enough for the standby screen.
//!
//! Pixels are `[B, G, R, A]`, which is what `display::fb` and the frame pool use. Text is
//! ChicagoFLF (Robin Casady's public-domain revival of the classic Mac font, client/fonts),
//! rasterised by fontdue at the panel's own resolution with anti-aliasing; `scale` sets the size so that capitals are `7 * scale`
//! pixels tall, the height the old 5x7 bitmap font had, so layouts did not have to change. But at scale 1 (panels
//! less than 768 rows tall) they are 9: that is the size the font was drawn for, and any smaller it smears.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Capital height at `scale`.
fn cap(scale: usize) -> f32 {
    if scale <= 1 { 9.0 } else { 7.0 * scale as f32 }
}

/// `n` layout units at `scale`: a unit is a seventh of the capitals.
pub fn units(n: i32, scale: usize) -> i32 {
    if scale <= 1 { (n * 9 + 3) / 7 } else { n * scale as i32 }
}

pub type Color = [u8; 4];

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    [b, g, r, 255]
}

static FONT: &[u8] = include_bytes!("../../fonts/ChicagoFLF.ttf");

struct Face {
    font: fontdue::Font,
    /// Capital height as a fraction of the pixel size.
    cap: f32,
    cache: Mutex<HashMap<(char, u32), Arc<(fontdue::Metrics, Vec<u8>)>>>,
}

fn face() -> &'static Face {
    static F: OnceLock<Face> = OnceLock::new();
    F.get_or_init(|| {
        let font = fontdue::Font::from_bytes(FONT, fontdue::FontSettings::default()).expect("embedded font");
        let (m, _) = font.rasterize('H', 100.0);
        Face { cap: m.height as f32 / 100.0, font, cache: Mutex::new(HashMap::new()) }
    })
}

fn glyph(ch: char, px: f32) -> Arc<(fontdue::Metrics, Vec<u8>)> {
    let f = face();
    let key = (ch, (px * 16.0) as u32);
    let mut cache = f.cache.lock().unwrap_or_else(|p| p.into_inner());
    cache.entry(key).or_insert_with(|| Arc::new(f.font.rasterize(ch, px))).clone()
}

/// Pen advance from `prev` to after `ch`, kerning included.
fn advance(prev: Option<char>, ch: char, px: f32) -> f32 {
    let f = face();
    let kern = prev.and_then(|p| f.font.horizontal_kern(p, ch, px)).unwrap_or(0.0);
    kern + f.font.metrics(ch, px).advance_width
}

pub const BLACK: Color = rgb(0, 0, 0);

/// Scale a colour toward black. `num/256` of full brightness.
pub fn dim(c: Color, num: u32) -> Color {
    let f = |v: u8| ((v as u32 * num) / 256) as u8;
    [f(c[0]), f(c[1]), f(c[2]), 255]
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Self {
        Canvas { w, h, px: vec![0; w * h * 4] }
    }

    pub fn clear(&mut self, c: Color) {
        for p in self.px.chunks_exact_mut(4) {
            p.copy_from_slice(&c);
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        let x0 = x.max(0) as usize;
        let y0 = y.max(0) as usize;
        let x1 = ((x + w).max(0) as usize).min(self.w);
        let y1 = ((y + h).max(0) as usize).min(self.h);
        if x0 >= x1 {
            return;
        }
        for yy in y0..y1 {
            let row = &mut self.px[(yy * self.w + x0) * 4..(yy * self.w + x1) * 4];
            for p in row.chunks_exact_mut(4) {
                p.copy_from_slice(&c);
            }
        }
    }

    pub fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, c: Color) {
        self.fill(x, y, w, t, c);
        self.fill(x, y + h - t, w, t, c);
        self.fill(x, y, t, h, c);
        self.fill(x + w - t, y, t, h, c);
    }

    /// Width in pixels of `s` at `scale`.
    pub fn text_width(s: &str, scale: usize) -> usize {
        Self::width_sized(s, cap(scale))
    }

    /// Width in pixels of `s` with capitals `cap` pixels tall.
    pub fn width_sized(s: &str, cap: f32) -> usize {
        let px = cap / face().cap;
        let mut prev = None;
        let w: f32 = s.chars().map(|ch| {
            let a = advance(prev, ch, px);
            prev = Some(ch);
            a
        }).sum();
        w.ceil() as usize
    }

    /// Draw `s` with the top of its capitals at `y`, starting at `x`.
    pub fn text(&mut self, x: i32, y: i32, s: &str, scale: usize, c: Color) {
        self.text_sized(x, y, s, cap(scale), 0.0, c);
    }

    /// `text` with capitals `cap` pixels tall, leaning right by `slant` pixels per pixel of height.
    pub fn text_sized(&mut self, x: i32, y: i32, s: &str, cap: f32, slant: f32, c: Color) {
        let px = cap / face().cap;
        let baseline = y + cap.round() as i32;
        let mut pen = x as f32;
        let mut prev = None;
        for ch in s.chars() {
            if let Some(p) = prev {
                pen += face().font.horizontal_kern(p, ch, px).unwrap_or(0.0);
            }
            let g = glyph(ch, px);
            let (m, cov) = (&g.0, &g.1);
            let gx = pen.round() as i32 + m.xmin;
            let gy = baseline - m.height as i32 - m.ymin;
            for row in 0..m.height {
                let lean = slant * (baseline - gy - row as i32) as f32;
                let (shift, part) = (lean.floor() as i32, lean - lean.floor());
                let line = &cov[row * m.width..(row + 1) * m.width];
                // A fraction of a pixel to the right: each one shares its coverage with the next.
                let mut left = 0.0;
                for col in 0..=m.width {
                    let here = line.get(col).copied().unwrap_or(0) as f32;
                    let a = (here * (1.0 - part) + left * part) as u8;
                    left = here;
                    if a != 0 {
                        self.blend(gx + shift + col as i32, gy + row as i32, c, a);
                    }
                }
            }
            pen += m.advance_width;
            prev = Some(ch);
        }
    }

    /// A BGRA picture `w` pixels wide, blended by its alpha.
    pub fn image(&mut self, x: i32, y: i32, w: usize, px: &[u8]) {
        for (i, p) in px.chunks_exact(4).enumerate() {
            if p[3] != 0 {
                self.blend(x + (i % w) as i32, y + (i / w) as i32, [p[0], p[1], p[2], 255], p[3]);
            }
        }
    }

    /// Scale a rectangle toward black: `f` 1.0 leaves it, 0.0 is black.
    pub fn fade(&mut self, x: i32, y: i32, w: i32, h: i32, f: f32) {
        let k = (f.clamp(0.0, 1.0) * 256.0) as u32;
        let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
        let (x1, y1) = (((x + w).max(0) as usize).min(self.w), ((y + h).max(0) as usize).min(self.h));
        for yy in y0..y1 {
            for p in self.px[(yy * self.w + x0) * 4..(yy * self.w + x1.max(x0)) * 4].chunks_exact_mut(4) {
                for c in &mut p[..3] {
                    *c = (*c as u32 * k / 256) as u8;
                }
            }
        }
    }

    /// A light sweep over whatever is already drawn in the rectangle ("chrome bevel light sweep"):
    /// a diagonal band at `progress` (0-1) across it, `band` px wide, that pushes lit pixels toward
    /// white by the square of its fall-off. Black stays black, so only the letters catch the light.
    pub fn sheen(&mut self, x: i32, y: i32, w: i32, h: i32, progress: f32, band: f32) {
        let sweep = -2.0 * band + progress * (w as f32 + 4.0 * band);
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.w as i32), (y + h).min(self.h as i32));
        for yy in y0..y1 {
            for xx in x0..x1 {
                let d = ((xx - x) as f32 + (yy - y) as f32 * 0.5 - sweep).abs();
                let hl = (1.0 - d / band).max(0.0);
                if hl <= 0.0 {
                    continue;
                }
                let i = (yy as usize * self.w + xx as usize) * 4;
                let p = &mut self.px[i..i + 3];
                if p.iter().all(|&c| c < 8) {
                    continue;
                }
                let k = hl * hl * 0.85;
                for c in p.iter_mut() {
                    *c = (*c as f32 + (255.0 - *c as f32) * k) as u8;
                }
            }
        }
    }

    /// Mix `c` into one pixel with coverage `a` (0-255).
    fn blend(&mut self, x: i32, y: i32, c: Color, a: u8) {
        if x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        let a = a as u32;
        for k in 0..3 {
            let d = self.px[i + k] as u32;
            self.px[i + k] = ((d * (255 - a) + c[k] as u32 * a) / 255) as u8;
        }
        self.px[i + 3] = 255;
    }

    pub fn text_centered(&mut self, cx: i32, y: i32, s: &str, scale: usize, c: Color) {
        let w = Self::text_width(s, scale) as i32;
        self.text(cx - w / 2, y, s, scale, c);
    }

    /// Largest scale in `1..=max` at which `s` fits in `width`.
    pub fn fit_scale(s: &str, width: usize, max: usize) -> usize {
        (1..=max).rev().find(|&k| Self::text_width(s, k) <= width).unwrap_or(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(c: &Canvas) -> Vec<(usize, usize)> {
        (0..c.h).flat_map(|y| (0..c.w).map(move |x| (x, y))).filter(|&(x, y)| c.px[(y * c.w + x) * 4 + 2] > 127).collect()
    }

    #[test]
    fn capitals_are_seven_times_the_scale_tall_from_y() {
        let mut c = Canvas::new(80, 60);
        c.text(10, 10, "H", 2, rgb(255, 255, 255));
        let lit = lit(&c);
        let (top, bottom) = (lit.iter().map(|p| p.1).min().unwrap(), lit.iter().map(|p| p.1).max().unwrap());
        assert!((9..=11).contains(&top) && (22..=24).contains(&bottom), "rows {top}..{bottom}");
        let w = Canvas::text_width("H", 2) as usize;
        assert!(lit.iter().all(|&(x, _)| x >= 9 && x <= 10 + w));
    }

    #[test]
    fn text_is_anti_aliased_and_widths_add_up() {
        let mut c = Canvas::new(200, 40);
        c.text(5, 5, "Pink Lynx", 2, rgb(255, 255, 255));
        assert!(c.px.chunks_exact(4).any(|p| p[2] > 20 && p[2] < 235), "edge pixels are partial");
        assert!(Canvas::text_width("Pink Lynx", 2) > Canvas::text_width("Pink", 2));
        assert_eq!(Canvas::text_width("", 3), 0);
    }

    #[test]
    fn fill_clips_to_the_canvas() {
        let mut c = Canvas::new(8, 8);
        c.fill(-5, -5, 100, 100, rgb(1, 2, 3));
        assert!(c.px.chunks_exact(4).all(|p| p == [3, 2, 1, 255]));
        c.fill(100, 100, 5, 5, rgb(9, 9, 9)); // fully off-canvas: no panic
    }

    #[test]
    fn fit_scale_picks_the_largest_that_fits() {
        assert_eq!(Canvas::fit_scale("Green Leopard", 13 * 6 * 3, 10), 3);
        assert_eq!(Canvas::fit_scale("x", 1000, 4), 4);
    }
}
