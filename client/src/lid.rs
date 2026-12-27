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

/// How long the lid stays closed in the soft sleep (stream dropped, advert withdrawn, panel off)
/// before the machine goes into ACPI S3.
pub const SUSPEND_AFTER: Duration = Duration::from_secs(3);

/// Exit status asking rc to suspend: it runs /etc/mrs-sleep (S3, then the USB bring-back) and
/// starts a fresh mrsd after the wake. mrsd does not stay through S3 itself: on the
/// MacBookAir7,2 an S3 with the framebuffer mapped never came back (2026-11-01, k94), the same
/// cycle from the text console did.
pub const EXIT_SUSPEND: i32 = 4;

/// `suspend=0` in /etc/mrs.conf (MRS_SUSPEND=0) keeps the soft sleep only.
pub fn suspend_enabled() -> bool {
    std::env::var("MRS_SUSPEND").as_deref() != Ok("0")
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_the_script_output() {
        assert!(super::parse("closed\n"));
        assert!(!super::parse("open\n"));
        assert!(!super::parse(""));
    }
}
