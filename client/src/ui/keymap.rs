//! USB HID usage (page 0x07) -> the keys the standby screen cares about.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiKey {
    Char(char),
    Enter,
    Esc,
    Backspace,
    Tab,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    /// A Shift key went down (its release is not reported). Used for the
    /// boot-log toggle; text entry ignores it because the letters arrive
    /// already shifted.
    Shift,
    /// Rescan.
    F7,
}

pub fn ui_key(usage: u16, shift: bool) -> Option<UiKey> {
    let pick = |lo: char, hi: char| Some(UiKey::Char(if shift { hi } else { lo }));
    match usage {
        0x04..=0x1d => {
            let c = (b'a' + (usage - 0x04) as u8) as char;
            Some(UiKey::Char(if shift { c.to_ascii_uppercase() } else { c }))
        }
        0x1e..=0x26 => {
            let i = (usage - 0x1e) as usize;
            pick(b"123456789"[i] as char, b"!@#$%^&*("[i] as char)
        }
        0x27 => pick('0', ')'),
        0x28 | 0x58 => Some(UiKey::Enter),
        0x29 => Some(UiKey::Esc),
        0x2a | 0x4c => Some(UiKey::Backspace),
        0x2b => Some(UiKey::Tab),
        0x2c => Some(UiKey::Char(' ')),
        0x2d => pick('-', '_'),
        0x2e => pick('=', '+'),
        0x2f => pick('[', '{'),
        0x30 => pick(']', '}'),
        0x31 | 0x32 => pick('\\', '|'),
        0x33 => pick(';', ':'),
        0x34 => pick('\'', '"'),
        0x35 => pick('`', '~'),
        0x36 => pick(',', '<'),
        0x37 => pick('.', '>'),
        0x38 => pick('/', '?'),
        0x40 => Some(UiKey::F7),
        0x4b => Some(UiKey::PageUp),
        0x4e => Some(UiKey::PageDown),
        0xe1 | 0xe5 => Some(UiKey::Shift),
        0x4f => Some(UiKey::Right),
        0x50 => Some(UiKey::Left),
        0x51 => Some(UiKey::Down),
        0x52 => Some(UiKey::Up),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_shift() {
        assert_eq!(ui_key(0x04, false), Some(UiKey::Char('a')));
        assert_eq!(ui_key(0x1d, true), Some(UiKey::Char('Z')));
    }

    #[test]
    fn digits_and_their_shifted_symbols() {
        assert_eq!(ui_key(0x1e, false), Some(UiKey::Char('1')));
        assert_eq!(ui_key(0x1e, true), Some(UiKey::Char('!')));
        assert_eq!(ui_key(0x26, false), Some(UiKey::Char('9')));
        assert_eq!(ui_key(0x26, true), Some(UiKey::Char('(')));
        assert_eq!(ui_key(0x27, false), Some(UiKey::Char('0')));
        assert_eq!(ui_key(0x27, true), Some(UiKey::Char(')')));
    }

    #[test]
    fn controls_and_unknowns() {
        assert_eq!(ui_key(0x28, false), Some(UiKey::Enter));
        assert_eq!(ui_key(0x52, false), Some(UiKey::Up));
        assert_eq!(ui_key(0x39, false), None); // caps lock is not a UI key
        assert_eq!(ui_key(0x3a, false), None); // F1
    }
}
