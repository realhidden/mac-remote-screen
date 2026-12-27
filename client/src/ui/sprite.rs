//! Pixel-art animals for the standby screen, recoloured for each machine's colour name.
//!
//! Sprites come from client/assets/animals (see prep.py there): palette-indexed, with each
//! palette entry either a fixed colour (outline, spots, eyes, the ground tile) or a "tint"
//! brightness - the fur - which is drawn as the machine's colour scaled by that brightness.
//! Drawn with whole-pixel scaling, so the pixel art stays crisp.

use super::canvas::{Canvas, Color};
use std::sync::OnceLock;

pub struct Sprite {
    pub w: usize,
    pub h: usize,
    /// (tint?, b, g, r) - for a tint entry `r` is the brightness 0-255.
    pal: Vec<(bool, [u8; 3])>,
    idx: &'static [u8],
}

/// Every animal in names.rs, each drawn once with grey fur (assets/animals/animals.txt).
const SPRITES: [(&str, &[u8]); 32] = [
    ("Leopard", include_bytes!("../../assets/animals/leopard.spr")),
    ("Tiger", include_bytes!("../../assets/animals/tiger.spr")),
    ("Lion", include_bytes!("../../assets/animals/lion.spr")),
    ("Panda", include_bytes!("../../assets/animals/panda.spr")),
    ("Falcon", include_bytes!("../../assets/animals/falcon.spr")),
    ("Eagle", include_bytes!("../../assets/animals/eagle.spr")),
    ("Otter", include_bytes!("../../assets/animals/otter.spr")),
    ("Fox", include_bytes!("../../assets/animals/fox.spr")),
    ("Wolf", include_bytes!("../../assets/animals/wolf.spr")),
    ("Bear", include_bytes!("../../assets/animals/bear.spr")),
    ("Lynx", include_bytes!("../../assets/animals/lynx.spr")),
    ("Heron", include_bytes!("../../assets/animals/heron.spr")),
    ("Raven", include_bytes!("../../assets/animals/raven.spr")),
    ("Orca", include_bytes!("../../assets/animals/orca.spr")),
    ("Dolphin", include_bytes!("../../assets/animals/dolphin.spr")),
    ("Gecko", include_bytes!("../../assets/animals/gecko.spr")),
    ("Badger", include_bytes!("../../assets/animals/badger.spr")),
    ("Bison", include_bytes!("../../assets/animals/bison.spr")),
    ("Cobra", include_bytes!("../../assets/animals/cobra.spr")),
    ("Crane", include_bytes!("../../assets/animals/crane.spr")),
    ("Moose", include_bytes!("../../assets/animals/moose.spr")),
    ("Puma", include_bytes!("../../assets/animals/puma.spr")),
    ("Koala", include_bytes!("../../assets/animals/koala.spr")),
    ("Lemur", include_bytes!("../../assets/animals/lemur.spr")),
    ("Marmot", include_bytes!("../../assets/animals/marmot.spr")),
    ("Osprey", include_bytes!("../../assets/animals/osprey.spr")),
    ("Panther", include_bytes!("../../assets/animals/panther.spr")),
    ("Penguin", include_bytes!("../../assets/animals/penguin.spr")),
    ("Rhino", include_bytes!("../../assets/animals/rhino.spr")),
    ("Shark", include_bytes!("../../assets/animals/shark.spr")),
    ("Turtle", include_bytes!("../../assets/animals/turtle.spr")),
    ("Walrus", include_bytes!("../../assets/animals/walrus.spr")),
];

fn parse(d: &'static [u8]) -> Option<Sprite> {
    if d.len() < 9 || &d[..4] != b"SPR1" {
        return None;
    }
    let w = u16::from_le_bytes([d[4], d[5]]) as usize;
    let h = u16::from_le_bytes([d[6], d[7]]) as usize;
    let n = d[8] as usize;
    let pal_end = 9 + 4 * n;
    if d.len() < pal_end + w * h {
        return None;
    }
    let pal = d[9..pal_end].chunks_exact(4).map(|e| (e[0] == 1, [e[3], e[2], e[1]])).collect();
    Some(Sprite { w, h, pal, idx: &d[pal_end..pal_end + w * h] })
}

/// The sprite for an animal name ("Leopard"), parsed on first use.
pub fn for_animal(animal: &str) -> Option<&'static Sprite> {
    static PARSED: OnceLock<Vec<Option<Sprite>>> = OnceLock::new();
    let all = PARSED.get_or_init(|| SPRITES.iter().map(|(_, d)| parse(d)).collect());
    SPRITES.iter().position(|(n, _)| *n == animal).and_then(|i| all[i].as_ref())
}

impl Sprite {
    /// Top-left at (x, y), each sprite pixel `s` x `s` screen pixels, fur in `tint`.
    pub fn draw(&self, cv: &mut Canvas, x: i32, y: i32, s: i32, tint: Color) {
        for j in 0..self.h {
            for i in 0..self.w {
                let p = self.idx[j * self.w + i];
                let Some(&(is_tint, c)) = self.pal.get(p as usize) else { continue };
                let col: Color = if is_tint {
                    // brightness 200 = the colour itself; the lightest fur goes a little past it
                    let v = c[2] as u32;
                    let f = |k: usize| (tint[k] as u32 * v / 200).min(255) as u8;
                    [f(0), f(1), f(2), 255]
                } else {
                    [c[0], c[1], c[2], 255]
                };
                cv.fill(x + i as i32 * s, y + j as i32 * s, s, s, col);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_leopard_parses_and_recolours_its_fur_only() {
        let s = for_animal("Leopard").expect("leopard sprite");
        assert!(s.w > 40 && s.h > 40);
        assert!(s.pal.iter().any(|e| e.0) && s.pal.iter().any(|e| !e.0));
        let mut red = Canvas::new(s.w, s.h);
        let mut blue = Canvas::new(s.w, s.h);
        s.draw(&mut red, 0, 0, 1, super::super::canvas::rgb(220, 30, 30));
        s.draw(&mut blue, 0, 0, 1, super::super::canvas::rgb(30, 30, 220));
        assert_ne!(red.px, blue.px, "the fur follows the colour");
        assert!(for_animal("Unicorn").is_none());
    }

    #[test]
    fn every_animal_in_the_name_list_has_a_sprite() {
        for animal in super::super::names::ANIMALS {
            assert!(for_animal(animal).is_some(), "{animal}");
        }
    }
}
