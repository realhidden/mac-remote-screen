//! The laptop lid. powerd(8) runs `/etc/powerd/scripts/lid_switch` on every lid event and
//! that script writes "closed" or "open" here; nothing else in the image talks to
//! /dev/power, and a file is something a test can write by hand.

use std::time::{Duration, Instant};

pub const PATH: &str = "/var/run/mrs-lid";
const EVERY: Duration = Duration::from_millis(500);

pub fn parse(s: &str) -> bool {
    s.trim() == "closed"
}

/// Polls the lid file at most every 500 ms (the render loop runs per frame).
#[derive(Default)]
pub struct Watch {
    checked: Option<Instant>,
    closed: bool,
}

impl Watch {
    pub fn closed(&self) -> bool {
        self.closed
    }

    /// The new state when it changed since the last poll.
    pub fn poll(&mut self, now: Instant) -> Option<bool> {
        if self.checked.is_some_and(|t| now.duration_since(t) < EVERY) {
            return None;
        }
        self.checked = Some(now);
        let closed = std::fs::read_to_string(PATH).map(|s| parse(&s)).unwrap_or(false);
        if closed == self.closed {
            return None;
        }
        self.closed = closed;
        Some(closed)
    }
}

/// Exit status asking rc to suspend: it runs /etc/mrs-sleep (S3, then the USB bring-back) and
/// starts a fresh mrsd after the wake. mrsd does not stay through S3 itself: on the
/// MacBookAir7,2 an S3 with the framebuffer mapped never came back (2026-11-01, k94), the same
/// cycle from the text console did.
pub const EXIT_SUSPEND: i32 = 4;
/// Exit status asking rc to switch the machine off.
pub const EXIT_OFF: i32 = 5;

/// What follows the soft sleep (stream dropped, advert withdrawn, panel off) when the lid stays
/// closed: how long after closing, and the exit status that asks rc for it. `suspend=` in
/// /etc/mrs.conf (MRS_SUSPEND): `0` nothing, `off` switches the machine off after a minute (it
/// keeps nothing worth a sleep, and an open within the minute is instant), else S3.
pub fn after_close(setting: Option<&str>) -> Option<(Duration, i32)> {
    match setting {
        Some("0") => None,
        Some("off") => Some((Duration::from_secs(60), EXIT_OFF)),
        _ => Some((Duration::from_secs(3), EXIT_SUSPEND)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_the_script_output() {
        assert!(super::parse("closed\n"));
        assert!(!super::parse("open\n"));
        assert!(!super::parse(""));
    }

    #[test]
    fn the_setting_picks_what_follows() {
        let status = |s| super::after_close(s).map(|(_, status)| status);
        assert_eq!(status(Some("0")), None);
        assert_eq!(status(Some("off")), Some(super::EXIT_OFF));
        assert_eq!(status(Some("1")), Some(super::EXIT_SUSPEND));
        assert_eq!(status(None), Some(super::EXIT_SUSPEND));
        assert!(super::after_close(Some("off")).unwrap().0.as_secs() == 60);
    }
}
