//! Input events travelling client -> server inside a `FLAG_INPUT` control record.
//!
//! Wire format of one event: a type byte, then big-endian fields.
//!
//! | type | event    | fields                          | bytes |
//! |------|----------|---------------------------------|-------|
//! | 0x01 | MouseRel | dx i16, dy i16                  | 5     |
//! | 0x02 | Button   | button u8 (0 L, 1 R, 2 M), down u8 | 3  |
//! | 0x03 | Scroll   | dx i16, dy i16 (lines, +up/left)| 5     |
//! | 0x04 | Key      | down u8, USB HID usage u16 (page 0x07) | 4 |
//!
//! Keys are HID usages, not characters: the client has no idea what layout the
//! Mac is using, and the Mac maps usage -> its own virtual keycode.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    MouseRel { dx: i16, dy: i16 },
    Button { button: u8, down: bool },
    Scroll { dx: i16, dy: i16 },
    Key { usage: u16, down: bool },
}

/// A control record carries at most this many payload bytes (server limit).
pub const MAX_PAYLOAD: usize = 4096;

impl Event {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match *self {
            Event::MouseRel { dx, dy } => {
                out.push(0x01);
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
            }
            Event::Button { button, down } => out.extend_from_slice(&[0x02, button, down as u8]),
            Event::Scroll { dx, dy } => {
                out.push(0x03);
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
            }
            Event::Key { usage, down } => {
                out.extend_from_slice(&[0x04, down as u8]);
                out.extend_from_slice(&usage.to_be_bytes());
            }
        }
    }
}

/// Decode a payload into events, stopping at the first malformed record.
pub fn decode(mut buf: &[u8]) -> Vec<Event> {
    let mut v = Vec::new();
    let i16_at = |b: &[u8], o: usize| i16::from_be_bytes([b[o], b[o + 1]]);
    while let Some(&ty) = buf.first() {
        let (ev, n) = match ty {
            0x01 if buf.len() >= 5 => (Event::MouseRel { dx: i16_at(buf, 1), dy: i16_at(buf, 3) }, 5),
            0x02 if buf.len() >= 3 => (Event::Button { button: buf[1], down: buf[2] != 0 }, 3),
            0x03 if buf.len() >= 5 => (Event::Scroll { dx: i16_at(buf, 1), dy: i16_at(buf, 3) }, 5),
            0x04 if buf.len() >= 4 => {
                (Event::Key { usage: u16::from_be_bytes([buf[2], buf[3]]), down: buf[1] != 0 }, 4)
            }
            _ => break,
        };
        v.push(ev);
        buf = &buf[n..];
    }
    v
}

/// Build a whole control record (header + payload) for the events.
pub fn record(events: &[Event]) -> Vec<u8> {
    let mut payload = Vec::new();
    for e in events {
        if payload.len() + 5 > MAX_PAYLOAD {
            break;
        }
        e.encode(&mut payload);
    }
    let mut r = vec![super::CONTROL_MAGIC, super::FLAG_INPUT];
    r.extend_from_slice(&0u32.to_be_bytes());
    r.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    r.extend_from_slice(&payload);
    r
}

/// USB HID usage <-> Mac virtual key code (ANSI layout).
///
/// The server maps HID -> Mac (`InputInjector.swift`); the client needs the
/// reverse for ADB keyboards (old PowerPC Macs), whose key codes *are* Mac
/// virtual key codes.
pub mod keymap {
    /// (HID usage, Mac virtual key code)
    pub const HID_MAC: &[(u16, u8)] = &[
        // letters a..z
        (0x04, 0), (0x05, 11), (0x06, 8), (0x07, 2), (0x08, 14), (0x09, 3), (0x0a, 5), (0x0b, 4),
        (0x0c, 34), (0x0d, 38), (0x0e, 40), (0x0f, 37), (0x10, 46), (0x11, 45), (0x12, 31), (0x13, 35),
        (0x14, 12), (0x15, 15), (0x16, 1), (0x17, 17), (0x18, 32), (0x19, 9), (0x1a, 13), (0x1b, 7),
        (0x1c, 16), (0x1d, 6),
        // digits 1..9, 0
        (0x1e, 18), (0x1f, 19), (0x20, 20), (0x21, 21), (0x22, 23), (0x23, 22), (0x24, 26), (0x25, 28),
        (0x26, 25), (0x27, 29),
        (0x28, 36), (0x29, 53), (0x2a, 51), (0x2b, 48), (0x2c, 49), (0x2d, 27), (0x2e, 24), (0x2f, 33),
        (0x30, 30), (0x31, 42), (0x33, 41), (0x34, 39), (0x35, 50), (0x36, 43), (0x37, 47), (0x38, 44),
        (0x39, 57),
        // F1..F12
        (0x3a, 122), (0x3b, 120), (0x3c, 99), (0x3d, 118), (0x3e, 96), (0x3f, 97), (0x40, 98), (0x41, 100),
        (0x42, 101), (0x43, 109), (0x44, 103), (0x45, 111),
        (0x49, 114), (0x4a, 115), (0x4b, 116), (0x4c, 117), (0x4d, 119), (0x4e, 121),
        (0x4f, 124), (0x50, 123), (0x51, 125), (0x52, 126),
        // modifiers: lctrl lshift lalt lgui rctrl rshift ralt rgui
        (0xe0, 59), (0xe1, 56), (0xe2, 58), (0xe3, 55), (0xe4, 62), (0xe5, 60), (0xe6, 61), (0xe7, 54),
    ];

    pub fn hid_to_mac(usage: u16) -> Option<u8> {
        HID_MAC.iter().find(|&&(h, _)| h == usage).map(|&(_, m)| m)
    }

    pub fn mac_to_hid(code: u8) -> Option<u16> {
        HID_MAC.iter().find(|&&(_, m)| m == code).map(|&(h, _)| h)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn is_a_bijection() {
            for &(h, m) in HID_MAC {
                assert_eq!(hid_to_mac(h), Some(m));
                assert_eq!(mac_to_hid(m), Some(h));
            }
            let mut macs: Vec<u8> = HID_MAC.iter().map(|&(_, m)| m).collect();
            macs.sort();
            macs.dedup();
            assert_eq!(macs.len(), HID_MAC.len(), "duplicate Mac key code");
        }

        #[test]
        fn spot_checks_against_known_codes() {
            assert_eq!(mac_to_hid(0), Some(0x04)); // a
            assert_eq!(mac_to_hid(36), Some(0x28)); // return
            assert_eq!(mac_to_hid(56), Some(0xe1)); // left shift
            assert_eq!(mac_to_hid(126), Some(0x52)); // up arrow
            assert_eq!(mac_to_hid(200), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let evs = [
            Event::MouseRel { dx: -5, dy: 300 },
            Event::Button { button: 1, down: true },
            Event::Scroll { dx: 0, dy: -2 },
            Event::Key { usage: 0x04, down: false },
        ];
        let r = record(&evs);
        assert_eq!(r[0], crate::CONTROL_MAGIC);
        assert_eq!(r[1], crate::FLAG_INPUT);
        let len = u32::from_be_bytes(r[6..10].try_into().unwrap()) as usize;
        assert_eq!(len, r.len() - 10);
        assert_eq!(decode(&r[10..]), evs);
    }

    #[test]
    fn truncated_tail_is_dropped() {
        let mut p = Vec::new();
        Event::Key { usage: 0x28, down: true }.encode(&mut p);
        p.extend_from_slice(&[0x01, 0, 1]); // half a MouseRel
        assert_eq!(decode(&p), [Event::Key { usage: 0x28, down: true }]);
    }
}
