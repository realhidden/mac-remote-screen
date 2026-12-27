//! Machine names: a colour and an animal, derived from the machine's identity (its SMBIOS
//! UUID, or the IP where there is none) and its type, so "Green Leopard" is something you
//! can say across the room.
//!
//! Deterministic: the same (key, model) always gives the same name. 32 x 32 =
//! 1024 combinations, which is plenty for one LAN.

use super::canvas::{rgb, Color};

const COLORS: [(&str, Color); 32] = [
    ("Red", rgb(235, 64, 52)),
    ("Orange", rgb(255, 140, 26)),
    ("Amber", rgb(255, 191, 0)),
    ("Yellow", rgb(240, 230, 60)),
    ("Lime", rgb(164, 222, 40)),
    ("Green", rgb(60, 200, 80)),
    ("Emerald", rgb(24, 179, 120)),
    ("Teal", rgb(0, 160, 160)),
    ("Cyan", rgb(40, 210, 230)),
    ("Sky", rgb(110, 190, 255)),
    ("Blue", rgb(60, 120, 255)),
    ("Indigo", rgb(92, 80, 220)),
    ("Violet", rgb(150, 90, 240)),
    ("Purple", rgb(170, 60, 200)),
    ("Magenta", rgb(230, 50, 200)),
    ("Pink", rgb(255, 130, 190)),
    ("Rose", rgb(245, 90, 130)),
    ("Coral", rgb(255, 120, 100)),
    ("Crimson", rgb(200, 30, 60)),
    ("Gold", rgb(230, 180, 40)),
    ("Olive", rgb(150, 160, 50)),
    ("Mint", rgb(140, 235, 190)),
    ("Azure", rgb(30, 150, 240)),
    ("Navy", rgb(70, 90, 200)),
    ("Maroon", rgb(170, 50, 70)),
    ("Brown", rgb(180, 120, 70)),
    ("Silver", rgb(190, 195, 205)),
    ("Ivory", rgb(240, 235, 210)),
    ("Lavender", rgb(190, 170, 240)),
    ("Peach", rgb(255, 180, 140)),
    ("Scarlet", rgb(255, 60, 40)),
    ("Turquoise", rgb(64, 224, 200)),
];

pub(crate) const ANIMALS: [&str; 32] = [
    "Leopard", "Tiger", "Lion", "Panda", "Falcon", "Eagle", "Otter", "Fox", "Wolf", "Bear",
    "Lynx", "Heron", "Raven", "Orca", "Dolphin", "Gecko", "Badger", "Bison", "Cobra", "Crane",
    "Moose", "Puma", "Koala", "Lemur", "Marmot", "Osprey", "Panther", "Penguin", "Rhino",
    "Shark", "Turtle", "Walrus",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineName {
    pub color: &'static str,
    pub animal: &'static str,
    pub rgb: Color,
}

impl MachineName {
    pub fn text(&self) -> String {
        format!("{} {}", self.color, self.animal)
    }
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // One extra mix so near-identical IPs (…0.2 vs …0.3) do not land on
    // neighbouring table entries.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 29)
}

/// `key` is the machine id, or the IP (empty before the machine has an address).
pub fn name_for(key: &str, model: &str) -> MachineName {
    let h = fnv1a(format!("{key}|{model}").as_bytes());
    let (color, rgb) = COLORS[(h % 32) as usize];
    let animal = ANIMALS[((h >> 20) % 32) as usize];
    MachineName { color, animal, rgb }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn stable_for_the_same_input() {
        assert_eq!(name_for("192.168.1.42", "MacBookAir6,2"), name_for("192.168.1.42", "MacBookAir6,2"));
    }

    #[test]
    fn changes_with_the_ip_and_the_model() {
        let a = name_for("192.168.1.42", "MacBookAir6,2");
        assert_ne!(a, name_for("192.168.1.43", "MacBookAir6,2"));
        assert_ne!(a, name_for("192.168.1.42", "MacBookPro9,2"));
    }

    #[test]
    fn a_lan_of_addresses_mostly_gets_distinct_names() {
        let names: HashSet<String> =
            (1..=50).map(|i| name_for(&format!("192.168.1.{i}"), "Mac").text()).collect();
        // 50 draws from 1024: expect ~1-2 collisions by chance; fail only if clumped.
        assert!(names.len() >= 44, "{} distinct of 50", names.len());
    }

    #[test]
    fn reads_like_a_name() {
        let n = name_for("10.0.0.2", "x");
        assert!(n.text().contains(' '));
        assert!(n.text().starts_with(n.color));
    }
}
