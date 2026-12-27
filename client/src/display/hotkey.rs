//! CapsLock as a HUD toggle, read from the keyboard's own lock LED over
//! `uhid(4)` - and absent, quietly, when there is nothing to read it from.
//!
//! ## Why the LED and not the key
//!
//! The appliance is headless: no X, no Wayland, no console session running
//! programs, so there is no display-server shortcut mechanism to bind to. What
//! is left is raw HID, and raw HID has two things to say about CapsLock: the
//! key's own make/break events on the interrupt pipe, and the lock LED state.
//!
//! The LED is the right signal, and the difference is not cosmetic. CapsLock is
//! a *lock*: the LED is a level that stays put between presses. Polling it gives
//! one edge per press, which is what a toggle wants. Polling the key gives a
//! make and a break per press, so a naive poll sees two edges and toggles twice
//! - on, then straight back off, which looks exactly like a broken hotkey.
//!
//! `/dev/kbd` is deliberately not used. That is the console keyboard's scancode
//! stream: it carries keystrokes, not LEDs, and reading it steals input from
//! whatever console is using it. There is no console session here to steal from,
//! but there is also nothing there to read.
//!
//! ## What is actually on the appliance
//!
//! Measured on the box this was written for (NetBSD 11, i5-4570R, 4 cores).
//! `dmesg`:
//!
//! ```text
//! uhidev2: Apple Inc. (0x05ac) Apple Internal Keyboard / Trackpad (0x024a),
//!          rev 2.00/2.19, addr 8, iclass 3/1
//! uhidev2: 9 report ids
//! ukbd1 at uhidev2 reportid 1
//! uhid0 at uhidev2 reportid 9: input=0, output=0, feature=3
//! ```
//!
//! `/dev/uhid0` is that keyboard's LED report, and its report descriptor really
//! does declare the lock LEDs on the LED page (0x08): Num Lock (0x01) and
//! Caps Lock (0x02). The three bytes of a feature report, 3 per the `feature=3`
//! above, are the LEDs.
//!
//! And then the read fails. Issuing `USB_GET_REPORT` with `UHID_FEATURE_REPORT`
//! against `/dev/uhid0` returns `errno=EIO`, which is `uhid(4)` reporting that
//! the underlying `GET_REPORT` control transfer was rejected by the device.
//! The same call for input and output reports fails the same way, and
//! `dmesg` already said those sizes are zero. This keyboard accepts
//! `SET_REPORT` for the LEDs but not `GET_REPORT`, so the state has to be
//! remembered by whoever wrote it - and that is NetBSD's `ukbd(4)`/`wskbd(4)`
//! pair, which owns this keyboard.
//!
//! A note on a claim this file used to make, because it was wrong and the
//! wrongness is instructive: it said there is no `GETLEDS` in NetBSD's
//! `wsconsio.h`, listing that header's wskbd ioctls as "bell, keyrepeat, map
//! and scroll". There is one, at `wsconsio.h:156`:
//! `WSKBDIO_GETLEDS _IOR('W', 12, int)`, right below `SETLEDS`. It was added
//! upstream and the header on this box has it. So the conclusion drawn from its
//! absence - that no route to the CapsLock LED existed - was wrong, and the
//! `WskbdLock` fallback further down is the fix. The lesson worth keeping is
//! narrower than "read the header": an absence you have not grepped for is not
//! evidence, and `wsconsio.h` on the appliance's own sysroot is right there to
//! be read.
//!
//! So: **the CapsLock LED state is not readable over `uhid(4)`.** Not through
//! `GET_REPORT`, and not through `/dev/kbd`. The wscons route below is a
//! different mechanism and it does work - see the note on `WskbdLock`.
//!
//! This is why every layer here is non-fatal and logs exactly once. The code
//! is correct against the interface, and it will start working the day the
//! keyboard is replaced with one that answers `GET_REPORT` - many USB keyboards
//! do; plenty do not, and this one does not. It is not going to be the reason
//! the client cannot stream a screen.
//!
//! What *is* verified today: discovery, descriptor parsing, the ioctl
//! encoding, the debounce, and the non-fatal degradation. The one thing that
//! cannot be verified on this hardware is a successful `GET_REPORT`, because
//! the hardware answers `EIO`.
//!
//! ## What this file can and cannot be used for
//!
//! Worth being blunt, because it decides what a "brightness key" can be here.
//! Everything above is about a *lock LED*, and `LockState` is the only trait
//! this file exposes. There is no brightness signal on either route:
//!
//! * `uhid`: the Apple keyboard's descriptor declares the LEDs and nothing that
//!   reports a brightness level. A backlight is not a HID report.
//! * `WSKBDIO_GETLEDS`: an `int` of exactly four bits -
//!   `WSKBD_LED_CAPS|NUM|SCROLL|COMPOSE`, 0x01..0x08 (wsconsio.h:150-153).
//!   There is no brightness field to read, and no spare bits.
//!
//! So a brightness *key* cannot be implemented by extending this trait. NetBSD
//! does have `KS_Cmd_BrightnessUp`/`Down`/`Rotate` keysyms
//! (wsksymdef.h:573-575), so the capability exists in the console layer - but
//! those arrive on the wscons *input* stream as keystrokes, which means
//! reading `/dev/wskbd` for events, which is the input-injection work that
//! PLAN.md Phase 2 has not started. Until then the reachable brightness
//! controls are `--brightness` (the image, over the wire) and
//! `--panel-brightness` (this machine's own backlight).

use std::io;
use std::time::{Duration, Instant};

/// A source of the CapsLock lock-LED level.
///
/// A trait, not a struct, so the debounce can be tested against a scripted
/// sequence of levels with no hardware and no sleeping - which matters, because
/// the real thing is the one part of this file that cannot be exercised here.
pub trait LockState {
    /// The current level: `true` when the Caps Lock LED is lit.
    fn caps_lock(&mut self) -> Result<bool, LockError>;
}

/// Why a read failed. Deliberately small: every variant ends the same way for
/// the caller, which is "carry the last known level and keep going".
#[derive(Debug)]
pub enum LockError {
    /// The device went away, or was never there.
    Io(io::Error),
    /// The device answered, but does not implement this read.
    Unsupported(&'static str),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Io(e) => write!(f, "{e}"),
            LockError::Unsupported(s) => write!(f, "{s}"),
        }
    }
}

/// Turns a sampled level into at most one edge per real change.
///
/// Two things stand between a poll and a toggle, and both are here.
///
/// *Dwell.* A new level has to hold for `dwell_ms` before it counts. A
/// keystroke's make and break are a few milliseconds apart, so a source that
/// reports the key rather than the LED produces a blip that never survives the
/// dwell - the correct outcome, which is no toggle. A real lock-LED change
/// holds indefinitely and survives easily. The cost of a wrong call here is a
/// toggle that fires on nothing; the cost of a long dwell is a hotkey that feels
/// laggy, so 150ms against a 120ms poll is one poll of slack, not several.
///
/// *Monotonic acknowledgement.* The last level is only moved once an edge has
/// been emitted for it. A poll that reads a different level twice in a row is
/// therefore one change observed twice, not two changes, and a read that fails
/// between them does not manufacture one.
///
/// The clock is passed in rather than read, so the tests are deterministic and
/// do not sleep.
#[derive(Debug, Clone)]
pub struct EdgeDetector {
    /// The level we last emitted an edge for.
    settled: Option<bool>,
    /// A level seen but not yet held long enough to count.
    candidate: Option<bool>,
    /// When `candidate` was first seen.
    since: Option<Instant>,
    dwell: Duration,
}

impl EdgeDetector {
    pub fn new(dwell: Duration) -> Self {
        EdgeDetector {
            settled: None,
            candidate: None,
            since: None,
            dwell,
        }
    }

    /// Feed one sample. `true` means "this was a real change, toggle now".
    ///
    /// The first sample of all only establishes the baseline and never toggles:
    /// a hotkey that fires on startup because the LED happened to be lit is a
    /// hotkey nobody will press twice.
    pub fn update(&mut self, level: bool, now: Instant) -> bool {
        // The very first sample establishes the baseline and is not itself a
        // change. Two things have to be set here rather than only a candidate:
        // if `settled` were left unset, the next poll that saw the same level
        // would find the dwell elapsed and emit an edge for a level that had
        // never moved - so the client would toggle once, on its own, shortly
        // after start.
        if self.settled.is_none() && self.candidate.is_none() {
            self.settled = Some(level);
            self.candidate = Some(level);
            self.since = Some(now);
            return false;
        }
        // Same level as the candidate: restart nothing, the dwell is still
        // running on the sample that started it. Using `since` rather than
        // `now` is what makes the dwell measure "held continuously" instead of
        // "the last two polls agreed", which two different flicker levels
        // could.
        if self.candidate != Some(level) {
            self.candidate = Some(level);
            self.since = Some(now);
            return false;
        }
        // Already settled on this level: nothing changed.
        if self.settled == Some(level) {
            return false;
        }
        let since = self.since.unwrap_or(now);
        if now.duration_since(since) < self.dwell {
            return false;
        }
        self.settled = Some(level);
        self.since = None;
        self.candidate = None;
        true
    }

    /// The last level an edge was emitted for, if any.
    pub fn settled(&self) -> Option<bool> {
        self.settled
    }
}

/// How often the toggle thread samples. Cheap: one `ioctl` on a character
/// device, and only while a keyboard was found.
pub const POLL_MS: u64 = 120;
/// Long enough to swallow a make/break pair, short enough not to be felt.
pub const DWELL_MS: u64 = 150;

/// Polls a source and reports a toggle when the level really changed.
///
/// `on_toggle` is a closure rather than a return value so the caller can wire
/// it to whatever the visibility flag ends up being, and so this type stays
/// testable with a plain counter.
pub struct Hotkey<S: LockState> {
    src: S,
    edges: EdgeDetector,
    next: Instant,
    interval: Duration,
    /// Read failures already reported, so a keyboard that was unplugged
    /// produces one line rather than five a second for the rest of the day.
    reported: bool,
}

impl<S: LockState> Hotkey<S> {
    pub fn new(src: S, start: Instant) -> Self {
        Hotkey {
            src: src,
            edges: EdgeDetector::new(Duration::from_millis(DWELL_MS)),
            next: start,
            interval: Duration::from_millis(POLL_MS),
            reported: false,
        }
    }

    /// Whether a poll is due. Lets a caller sleep on a timer rather than spin.
    pub fn due(&self, now: Instant) -> bool {
        now >= self.next
    }

    /// Time until the next poll.
    pub fn wait(&self, now: Instant) -> Duration {
        self.next.saturating_duration_since(now)
    }

    /// One poll. Returns whether a toggle fired. Never propagates an error:
    /// a failed read is reported once and otherwise ignored, because the
    /// alternative is a HUD toggle that takes the stream down when a USB cable
    /// gets knocked loose.
    ///
    /// A failed read deliberately does *not* feed the detector anything. The
    /// detector is level-triggered, so a read that returns nothing is simply a
    /// poll that observed nothing - and the last level it settled on is still
    /// the right baseline for the next good read. Trying to "replay" the last
    /// level across the gap would have to guess at a timestamp for it, and a
    /// guess here is how a spurious edge gets manufactured out of an error.
    pub fn poll(&mut self, now: Instant, on_toggle: &mut dyn FnMut()) -> bool {
        self.next = now + self.interval;
        match self.src.caps_lock() {
            Ok(level) => {
                if self.edges.update(level, now) {
                    on_toggle();
                    return true;
                }
                false
            }
            Err(e) => {
                if !self.reported {
                    self.reported = true;
                    log::info!("[MRS 12c] CapsLock hotkey unavailable ({e}); HUD stays as configured");
                }
                false
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The NetBSD implementation.
//
// Kept behind `#[cfg]` so the rest of this file - the debounce, and the
// descriptor scanner - still builds and is still tested on a workstation.
// ---------------------------------------------------------------------------

#[cfg(target_os = "netbsd")]
mod uhid {
    use super::LockError;
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;

    // NetBSD's generic ioctl encoding (sys/ioctl.h):
    //
    //   _IOC(inout, group, num, len) = inout | (len << 16) | (group << 8) | num
    //
    // with IOC_VOID 0x20000000, IOC_OUT 0x40000000, IOC_IN 0x80000000, and a
    // 13-bit length mask. Computed rather than pasted in, so the constants
    // cannot silently disagree with the struct layouts below; `ioctl_numbers`
    // pins the results against the values the target's own headers produce.
    const IOC_OUT: u64 = 0x4000_0000;
    const IOC_INOUT: u64 = 0xc000_0000;
    const IOCPARM_MASK: u64 = 0x1fff;
    const fn ioc(inout: u64, group: u8, num: u8, len: u64) -> u64 {
        inout | ((len & IOCPARM_MASK) << 16) | ((group as u64) << 8) | num as u64
    }

    // struct usb_ctl_report_desc { int ucrd_size; u_char ucrd_data[1024]; }
    const REPORT_DESC_LEN: u64 = 4 + 1024;
    // struct usb_ctl_report { int ucr_report; u_char ucr_data[1024]; }
    const REPORT_LEN: u64 = 4 + 1024;

    /// `USB_GET_REPORT_DESC _IOR ('U', 21, struct usb_ctl_report_desc)`
    pub const USB_GET_REPORT_DESC: u64 = ioc(IOC_OUT, b'U', 21, REPORT_DESC_LEN);
    /// `USB_GET_REPORT _IOWR('U', 23, struct usb_ctl_report)`
    pub const USB_GET_REPORT: u64 = ioc(IOC_INOUT, b'U', 23, REPORT_LEN);
    /// `USB_GET_REPORT_ID _IOR ('U', 25, int)`
    pub const USB_GET_REPORT_ID: u64 = ioc(IOC_OUT, b'U', 25, 4);

    /// `UHID_INPUT_REPORT` / `UHID_OUTPUT_REPORT` / `UHID_FEATURE_REPORT` from
    /// dev/usb/usbhid.h.
    const UHID_OUTPUT_REPORT: i32 = 0x02;
    const UHID_FEATURE_REPORT: i32 = 0x03;
    /// HID usage page 0x08: LED.
    const USAGE_PAGE_LED: u8 = 0x08;
    /// LED usage 0x02: Caps Lock.
    const LED_CAPS_LOCK: u8 = 0x02;

    // `ioctl` itself comes from `display::fb`, which already declares it for
    // the framebuffer. One declaration of a C symbol per binary, please.
    use crate::display::fb::libc_ioctl;

    /// A `USB_GET_REPORT_DESC` request, laid out exactly as the C struct.
    /// `#[repr(C)]` and a 1028-byte payload, so the offset of `data` is 4 on
    /// every target - which the ioctl number above already assumes.
    #[repr(C)]
    struct ReportDescReq {
        size: i32,
        data: [u8; 1024],
    }

    /// A `USB_GET_REPORT` request, same layout.
    #[repr(C)]
    struct ReportReq {
        report: i32,
        data: [u8; 1024],
    }

    /// What a `GET_REPORT` failure means, split by errno.
    fn report_error(e: io::Error) -> LockError {
        // uhid(4) maps any failed control transfer to EIO, so EIO is the
        // device declining the request, not a broken file descriptor. Matched
        // by errno: std reports EIO as `Uncategorized`, never `Other`.
        const EIO: i32 = 5;
        match e.raw_os_error() {
            Some(EIO) => LockError::Unsupported("device does not implement GET_REPORT"),
            _ => LockError::Io(e),
        }
    }

    /// HID short-item encoding: byte 0 is `(bTag << 4) | (bType << 2) | bSize`.
    ///
    /// The type classes are `Main = 0`, `Global = 1`, `Local = 2` - the order is
    /// the opposite of what reading the spec's tables top-to-bottom suggests,
    /// and getting it wrong makes every item in a real descriptor decode as
    /// something else. Anchored by `0xa1 0x01` = "Collection (Application)",
    /// which is Main, and `0x09 0x06` = "Usage (Keyboard)", which is Local.
    const B_MAIN: u8 = 0;
    const B_GLOBAL: u8 = 1;
    const B_LOCAL: u8 = 2;

    /// `bSize` 3 is the one value that is not its own length.
    fn item_size(head: u8) -> usize {
        match head & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        }
    }

    /// Where a report descriptor declares the lock LEDs.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LedDecl {
        /// The `Report ID` the declaration sits under, or 0 if the descriptor
        /// does not use report IDs.
        pub report_id: u8,
        /// `UHID_OUTPUT_REPORT` or `UHID_FEATURE_REPORT` - which one the LEDs are
        /// carried in, and therefore which read has to be issued.
        pub report_type: i32,
    }

    /// Find the report that carries the lock LEDs, or `None` if there is none.
    ///
    /// The rule is "an Output or Feature item whose current usage page is the
    /// LED page (0x08)", and it is deliberately not "there is a Usage item of
    /// 0x02 on the LED page". Most keyboards, including the Apple one on the
    /// appliance, declare the LEDs as a *range* - Logical Minimum 1, Logical
    /// Maximum 5 - and never name Caps Lock in a Usage item at all. Looking for
    /// the Usage item finds nothing on the very keyboard this was written for.
    ///
    /// Getting the report *id* right matters just as much. A descriptor covers
    /// every report of an interface, so finding "the LED report" in it does not
    /// mean a given `/dev/uhidN` carries it: a `uhid` node is bound to one
    /// report id. On the appliance the LED report is id 1 while the only
    /// `uhid` node is bound to id 9, a vendor feature report with nothing to do
    /// with the LEDs - and a scanner that did not check would have reported a
    /// working hotkey over a device that cannot answer the question.
    pub fn find_led_report(desc: &[u8]) -> Option<LedDecl> {
        let mut page: u16 = 0;
        let mut report_id: u8 = 0;
        let mut i = 0usize;
        while i < desc.len() {
            let head = desc[i];
            if head == 0xfe {
                // Long item: 0xfe, data size, tag, then the data.
                if i + 2 >= desc.len() {
                    break;
                }
                i += 3 + desc[i + 1] as usize;
                continue;
            }
            let size = item_size(head);
            let btype = (head >> 2) & 0x03;
            let btag = (head >> 4) & 0x0f;
            // `i + size < len`, not `<=`: the data occupies desc[i+1 ..= i+size],
            // so the last data byte has to exist.
            let have_data = size >= 1 && i + size < desc.len();
            match (btype, btag) {
                // Usage Page: Global, tag 0. Its data can be 1, 2 or 4 bytes;
                // the LED page fits in one, and only the low two matter.
                (B_GLOBAL, 0) if have_data => {
                    let mut p = 0u16;
                    for j in 0..size.min(2) {
                        p |= (desc[i + 1 + j] as u16) << (8 * j);
                    }
                    page = p;
                }
                // Report ID: **Global** tag 8, not Main - which is the trap.
                // Everything after it belongs to this report until the next.
                (B_GLOBAL, 0x8) if size == 1 && have_data => report_id = desc[i + 1],
                // Output: Main tag 9. Feature: Main tag 0xb. An Input (Main tag
                // 8) on the LED page is not one of these and cannot be read.
                (B_MAIN, 0x9) if page == USAGE_PAGE_LED as u16 => {
                    return Some(LedDecl {
                        report_id,
                        report_type: UHID_OUTPUT_REPORT,
                    })
                }
                (B_MAIN, 0xb) if page == USAGE_PAGE_LED as u16 => {
                    return Some(LedDecl {
                        report_id,
                        report_type: UHID_FEATURE_REPORT,
                    })
                }
                _ => {}
            }
            let _ = B_LOCAL;
            i += 1 + size;
        }
        None
    }

    /// An open `/dev/uhidN` whose descriptor declares a Caps Lock LED, read
    /// through its feature report.
    pub struct UhidLock {
        file: File,
        /// Which report type carries the LEDs on this device. Apple keyboards
        /// expose it as a feature report; others use an output report. Discovered
        /// rather than assumed, because getting it wrong is a guaranteed EIO.
        report_type: i32,
        label: String,
    }

    impl UhidLock {
        /// Find and open a keyboard whose lock LEDs we can address.
        ///
        /// Scans `/dev/uhid0` upward because there is no `udevd` on the
        /// appliance to hand out a path by vendor/product - `udevd` is not
        /// installed and `usbconfig` is not either, so `/dev/uhidN` numbered in
        /// attach order is the only handle there is. On this box `uhid0` is
        /// bound to the keyboard's report 9 and `uhid1` to the trackpad
        /// interface; the other fourteen nodes exist but have no device behind
        /// them and fail to open.
        ///
        /// A node only counts if the report the descriptor says carries the
        /// LEDs is *the report this node is bound to*. On the appliance that
        /// comparison is what fails: the LEDs are report 1 and the only node is
        /// report 9. Reporting "no uhid node carries the CapsLock LED report"
        /// is the useful answer; reporting a working hotkey over a device that
        /// cannot answer the question would not be.
        pub fn discover(max: u32) -> Result<Self, String> {
            let mut opened = 0usize;
            // Every reason, not just the last one. A single device node's
            // complaint is not the answer when there are two of them, and the
            // keyboard's node - the one that matters - is usually not the last
            // to be visited.
            let mut details: Vec<String> = Vec::new();
            for n in 0..max {
                let path = format!("/dev/uhid{n}");
                let Ok(file) = File::open(&path) else {
                    // ENXIO is the normal answer for an unused uhid unit, and is
                    // not worth reporting.
                    continue;
                };
                opened += 1;
                let desc = match read_report_desc(&file) {
                    Ok(d) => d,
                    Err(e) => {
                        details.push(format!("{path}: no report descriptor ({e})"));
                        continue;
                    }
                };
                let Some(decl) = find_led_report(&desc) else {
                    details.push(format!("{path}: no lock-LED report in its descriptor"));
                    continue;
                };
                let bound = report_id(&file).unwrap_or(0);
                if bound != decl.report_id {
                    details.push(format!(
                        "{path}: LEDs are report {} but this node is bound to report {bound}",
                        decl.report_id
                    ));
                    continue;
                }
                return Ok(UhidLock {
                    file,
                    report_type: decl.report_type,
                    label: format!(
                        "{path} CapsLock LED (report {bound}, {})",
                        match decl.report_type {
                            UHID_OUTPUT_REPORT => "output report",
                            _ => "feature report",
                        }
                    ),
                });
            }
            if opened == 0 {
                let why = details.join("; ");
                return Err(if why.is_empty() {
                    "no /dev/uhid* node could be opened".into()
                } else {
                    format!("{why}; no /dev/uhid* node could be opened")
                });
            }
            Err(format!(
                "{opened} uhid node(s) present, none carries a readable CapsLock LED: {}",
                details.join("; ")
            ))
        }

        pub fn label(&self) -> &str {
            &self.label
        }

        /// One read of the LED report.
        pub fn read(&mut self) -> Result<bool, LockError> {
            let mut req = ReportReq {
                report: self.report_type,
                data: [0u8; 1024],
            };
            // SAFETY: `req` is a live, correctly aligned, correctly sized
            // `struct usb_ctl_report`; the kernel writes at most 1024 bytes into
            // `data` and returns the actual length through the request.
            let rc = unsafe { libc_ioctl(self.file.as_raw_fd(), USB_GET_REPORT as _, &mut req as *mut _ as *mut _) };
            if rc < 0 {
                return Err(report_error(io::Error::last_os_error()));
            }
            // The LED bits are the low byte: bit 0 Num Lock, bit 1 Caps Lock
            // on the LED page, which is the order the usages are declared in
            // and the order every keyboard that implements this uses.
            Ok(req.data.first().is_some_and(|b| b & 0x02 != 0))
        }
    }

    /// Which report this `uhid` node is bound to.
    fn report_id(file: &File) -> Option<u8> {
        let mut id: i32 = 0;
        // SAFETY: `id` is a live `int`, which is exactly what
        // `USB_GET_REPORT_ID _IOR('U', 25, int)` writes.
        let rc = unsafe { libc_ioctl(file.as_raw_fd(), USB_GET_REPORT_ID as _, &mut id as *mut _ as *mut _) };
        (rc == 0).then_some(id as u8)
    }

    fn read_report_desc(file: &File) -> Result<Vec<u8>, io::Error> {
        let mut req = ReportDescReq {
            size: 0,
            data: [0u8; 1024],
        };
        // SAFETY: as above.
        let rc = unsafe { libc_ioctl(file.as_raw_fd(), USB_GET_REPORT_DESC as _, &mut req as *mut _ as *mut _) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = (req.size as usize).min(req.data.len());
        Ok(req.data[..n].to_vec())
    }

    impl super::LockState for UhidLock {
        fn caps_lock(&mut self) -> Result<bool, LockError> {
            self.read()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The numbers the NetBSD headers produce for these three requests,
        /// read off the appliance with a C program compiled against its own
        /// sysroot. Pinned so a struct layout or mask change cannot quietly
        /// turn every ioctl into a harmless-looking ENOTTY.
        #[test]
        fn ioctl_numbers_match_the_target_headers() {
            assert_eq!(USB_GET_REPORT_DESC, 0x4404_5515);
            assert_eq!(USB_GET_REPORT, 0xc404_5517);
            assert_eq!(USB_GET_REPORT_ID, 0x4004_5519);
            assert_eq!(std::mem::size_of::<ReportDescReq>(), 1028);
            assert_eq!(std::mem::size_of::<ReportReq>(), 1028);
        }

        /// All 156 bytes of the report descriptor read out of `/dev/uhid0` on
        /// the appliance: Apple Internal Keyboard / Trackpad, 0x024a, rev 2.19.
        /// Captured verbatim, because the whole point of the scanner is to
        /// agree with this document and a hand-written paraphrase would only
        /// prove it agrees with itself.
        ///
        /// Decoded, the part that matters:
        ///
        /// ```text
        /// 0x85 0x01        Report ID (1)                    <- boot keyboard
        /// ...
        /// 0x05 0x08        Usage Page (LED)
        /// 0x19 0x01        Logical Minimum (1)              <- Num Lock
        /// 0x29 0x05        Logical Maximum (5)
        /// 0x91 0x02        Output (Data,Var,Abs)            <- 8 one-bit LEDs
        /// 0x95 0x01        Report Count (1)
        /// 0x75 0x03        Report Size (3)
        /// 0x91 0x01        Output (Data,Ary,Abs)            <- Num/Caps/Scroll
        /// 0x95 0x06        Report Count (6)
        /// ...
        /// 0x85 0x09        Report ID (9)                    <- vendor feature
        /// 0x06 0x01 0xff   Usage Page (FF00h)
        /// 0x09 0x0b        Usage (0Bh)
        /// 0xb1 0x02        Feature (Data,Var,Abs)           <- what uhid0 is
        /// ```
        ///
        /// So the lock LEDs are **report 1**, carried in an Output report, and
        /// they are declared as a range rather than by naming Caps Lock in a
        /// Usage item at all. `/dev/uhid0` is bound to **report 9**, a vendor
        /// feature report that has nothing to do with them - which is exactly
        /// why `discover` has to compare the two.
        const APPLE_LED_DESC: &[u8] = &[
            0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xe0,
            0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
            0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01, 0x05, 0x08,
            0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01,
            0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x26, 0xff, 0x00, 0x05, 0x07, 0x19,
            0x00, 0x29, 0xff, 0x81, 0x00, 0x05, 0x0c, 0x75, 0x01, 0x95, 0x01, 0x09,
            0xb8, 0x15, 0x00, 0x25, 0x01, 0x81, 0x02, 0x05, 0xff, 0x09, 0x03, 0x75,
            0x07, 0x95, 0x01, 0x81, 0x02, 0xc0, 0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01,
            0x85, 0x52, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, 0x09, 0xcd,
            0x81, 0x02, 0x09, 0xb3, 0x81, 0x02, 0x09, 0xb4, 0x81, 0x02, 0x09, 0xb5,
            0x81, 0x02, 0x09, 0xb6, 0x81, 0x02, 0x81, 0x01, 0x81, 0x01, 0x81, 0x01,
            0x85, 0x09, 0x15, 0x00, 0x25, 0x01, 0x75, 0x08, 0x95, 0x01, 0x06, 0x01,
            0xff, 0x09, 0x0b, 0xb1, 0x02, 0x75, 0x08, 0x95, 0x02, 0xb1, 0x01, 0xc0,
        ];

        #[test]
        fn finds_the_lock_leds_in_the_apples_own_descriptor() {
            let d = find_led_report(APPLE_LED_DESC).expect("the LEDs are declared");
            // Report 1, and in an Output report - the declaration is
            // `0x91 0x02` with the usage page still set to LED 0x08.
            assert_eq!(
                d,
                LedDecl {
                    report_id: 1,
                    report_type: UHID_OUTPUT_REPORT
                }
            );
        }

        /// The bug this is here to prevent: a descriptor mentioning the LEDs is
        /// not the same as the `uhid` node carrying them. `/dev/uhid0` is bound
        /// to report 9, and report 9 is a vendor feature report on usage page
        /// 0xff00 - no LEDs at all. A scanner that ignored the report id would
        /// have handed back a hotkey wired to a device that cannot answer.
        #[test]
        fn the_descriptor_declares_leds_the_uhid_node_does_not_carry() {
            let d = find_led_report(APPLE_LED_DESC).unwrap();
            let bound_to_uhid0 = 9u8;
            assert_ne!(
                d.report_id, bound_to_uhid0,
                "this is the mismatch that makes the hotkey unavailable here"
            );
        }

        /// A keyboard that puts the LEDs in a Feature report, which is the other
        /// common shape and the one a future replacement keyboard is likely to
        /// use.
        #[test]
        fn a_feature_report_led_declaration_is_found_too() {
            let desc = [
                0x05, 0x01, // Usage Page (Generic Desktop)
                0x09, 0x06, // Usage (Keyboard)
                0xa1, 0x01, // Collection (Application)
                0x85, 0x05, // Report ID (5)
                0x05, 0x08, // Usage Page (LED)
                0x19, 0x01, // Logical Minimum (1)
                0x29, 0x03, // Logical Maximum (3)
                0xb1, 0x02, // Feature (Data,Var,Abs)
                0xc0, // Collection End
            ];
            assert_eq!(
                find_led_report(&desc),
                Some(LedDecl {
                    report_id: 5,
                    report_type: UHID_FEATURE_REPORT
                })
            );
        }

        /// A descriptor with no LED report at all - a mouse, a camera, a
        /// trackpad's consumer-control interface. Must not be mistaken for a
        /// keyboard.
        #[test]
        fn a_descriptor_with_no_led_report_reports_none() {
            let desc = [
                0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0xc0, 0xc0,
            ];
            assert_eq!(find_led_report(&desc), None);
            // The trackpad interface on this box, report 68: a long run of
            // consumer-control bits and no LED page.
            assert_eq!(find_led_report(&[0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0xc0]), None);
        }

        /// An Input report on the LED page is not a lock-LED report. Nothing can
        /// be read back from it, and treating it as one would produce a hotkey
        /// wired to the wrong direction.
        #[test]
        fn an_input_report_is_not_a_led_report() {
            let desc = [
                0x05, 0x08, // Usage Page (LED)
                0x81, 0x02, // Input (Data,Var,Abs)
            ];
            assert_eq!(find_led_report(&desc), None);
        }

        #[test]
        fn long_items_are_skipped_not_misread() {
            // A long item whose payload happens to contain 0x09 0x02 - bytes
            // that would read as a Usage item if the walker did not skip the
            // whole thing.
            let desc = [
                0xfe, 0x02, 0x00, 0x09, 0x02, // long item, data 09 02
                0x05, 0x08, // Usage Page (LED)
                0x91, 0x02, // Output
            ];
            assert_eq!(
                find_led_report(&desc),
                Some(LedDecl {
                    report_id: 0,
                    report_type: UHID_OUTPUT_REPORT
                })
            );
        }

        /// A descriptor that stops mid-item must return, not index past the end.
        /// A `uhid` node can hand back a short buffer and there is no reason to
        /// trust it to be well formed.
        #[test]
        fn truncated_descriptor_is_not_a_panic() {
            for n in 0..APPLE_LED_DESC.len() {
                let _ = find_led_report(&APPLE_LED_DESC[..n]);
            }
            assert_eq!(find_led_report(&[]), None);
            assert_eq!(find_led_report(&[0xfe, 0x02, 0x00]), None);
            assert_eq!(find_led_report(&[0x05]), None);
            assert_eq!(find_led_report(&[0x91]), None);
        }

        /// Runs the real discovery against the real `/dev/uhid*` and prints what
        /// it says. Asserts nothing about the outcome, because the outcome is a
        /// property of the hardware rather than of this code: on the appliance
        /// it is expected to be the "report id does not match" diagnosis, and on
        /// a box with a keyboard that answers `GET_REPORT` it is expected to
        /// succeed. Both are correct.
        ///
        /// What it does assert is that discovery is total - it returns, and it
        /// never panics, with whatever `/dev/uhid*` happens to contain. The one
        /// thing this module must never do is take the client down.
        #[test]
        fn discovery_on_this_machine_reports_a_reason() {
            match UhidLock::discover(16) {
                Ok(dev) => println!("hotkey: available on {}", dev.label()),
                Err(e) => println!("hotkey: unavailable - {e}"),
            }
            // And if it did find something, the read must be an ordinary
            // recoverable result rather than a panic.
            if let Ok(mut dev) = UhidLock::discover(16) {
                match dev.read() {
                    Ok(on) => println!("hotkey: CapsLock LED reads as {}", on),
                    Err(e) => println!("hotkey: read failed: {e}"),
                }
            }
        }
    }
}

/// Re-exported so `main` does not need the `cfg` gate on the import.
#[cfg(target_os = "netbsd")]
pub use uhid::UhidLock;

impl LockState for Box<dyn LockState + Send> {
    fn caps_lock(&mut self) -> Result<bool, LockError> {
        (**self).caps_lock()
    }
}

// ---------------------------------------------------------------------------
// The wscons fallback.
//
// wskbd(4) keeps the lock LEDs it drives for the console, and hands them out
// through `WSKBDIO_GETLEDS`. That is the answer the Apple keyboard will not give
// over uhid: CapsLock on the console keyboard toggles the wskbd modifier state
// and its LED, and the ioctl reads that state back.
//
// Opened write-only on purpose. wskbdopen() treats a write-only open as
// "ioctl only" and does not attach an event queue, so the keyboard keeps
// feeding the console instead of being grabbed by this process. Verified on
// the appliance: GETLEDS reads 0x0, SETLEDS of WSKBD_LED_CAPS reads back 0x1, on
// /dev/wskbd (the mux) and on each wskbdN.
//
// ## What it can answer, exactly
//
// The ioctl writes one `int`, and NetBSD defines exactly four bits in it -
// `WSKBD_LED_CAPS 0x01`, `_NUM 0x02`, `_SCROLL 0x04`, `_COMPOSE 0x08`
// (wsconsio.h:150-153). So this route is a *four-bit lock-LED mask* and nothing
// more: it is a real, working answer to "is CapsLock lit", and it is
// structurally incapable of answering anything about brightness. Verified by
// reading the header rather than by probing the device, which is why it can be
// stated without the appliance: the absence of a field is visible in the source
// even when the hardware is unreachable.
//
// That is the whole finding on the "does wscons carry brightness" question, and
// it settles it. NetBSD's brightness *keys* are a different thing entirely -
// `KS_Cmd_BrightnessUp/Down/Rotate` (wsksymdef.h:573-575) - and they arrive on
// the wscons input stream as keystrokes. Reading those means attaching to
// `/dev/wskbd`'s event queue, which is the input path PLAN.md Phase 2 has not
// built, and which would take the keyboard away from the console.
// ---------------------------------------------------------------------------

#[cfg(target_os = "netbsd")]
mod wskbd {
    use super::LockError;
    use crate::display::fb::libc_ioctl;
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;

    /// `WSKBDIO_GETLEDS _IOR('W', 12, int)`, as the target's headers print it.
    pub const WSKBDIO_GETLEDS: std::ffi::c_ulong = 0x4004_570c;
    /// `WSKBD_LED_CAPS` from dev/wscons/wsconsio.h.
    const WSKBD_LED_CAPS: i32 = 0x01;
    /// Every bit the header defines in the `int` this ioctl reads.
    ///
    /// Named so the "there is no brightness here" claim in the module note is
    /// checkable rather than rhetorical: this is the complete set, and a fifth
    /// bit would be a change worth reading about.
    const WSKBD_LEDS_ALL: i32 = 0x01 | 0x02 | 0x04 | 0x08;

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The ioctl number, computed from NetBSD's own encoding rules rather
        /// than trusted from the header text.
        ///
        /// `sys/ioccom.h` in this target's sysroot: `_IOC(inout, group, num, len)
        /// = inout | (len << 16) | (group << 8) | num`, with `IOC_OUT 0x40000000`
        /// (which is `_IOR`, not `_IOW`, on NetBSD - the two are the other way
        /// round from Linux) and a 13-bit length mask. `sizeof(int)` is 4.
        #[test]
        fn getleds_ioctl_number_matches_the_target_encoding() {
            const IOC_OUT: u64 = 0x4000_0000;
            const IOCPARM_MASK: u64 = 0x1fff;
            let computed = IOC_OUT
                | (((4u64 & IOCPARM_MASK) << 16))
                | ((b'W' as u64) << 8)
                | 12u64;
            assert_eq!(computed, 0x4004_570c);
            assert_eq!(WSKBDIO_GETLEDS as u64, computed);
        }

        /// The four bits, and the completeness of them.
        ///
        /// This is the evidence for the claim that `WSKBDIO_GETLEDS` cannot
        /// report a brightness level: the header defines CAPS, NUM, SCROLL and
        /// COMPOSE and nothing else. If upstream ever adds a brightness bit this
        /// fails, which is the point - it would mean the answer to "can wscons
        /// carry brightness" had changed.
        #[test]
        fn the_led_mask_is_exactly_four_lock_indicators() {
            assert_eq!(WSKBD_LED_CAPS, 0x01);
            assert_eq!(WSKBD_LEDS_ALL, 0x0f);
            // CapsLock is the low bit, which is the one bit this file reads.
            assert_eq!(WSKBD_LED_CAPS & WSKBD_LEDS_ALL, WSKBD_LED_CAPS);
            // Nothing above bit 3 is defined, so there is nowhere a brightness
            // level could be hiding in this int.
            assert_eq!(WSKBD_LEDS_ALL & !0x0f, 0);
        }
    }

    pub struct WskbdLock {
        file: File,
        label: String,
    }

    impl WskbdLock {
        /// The keyboard mux first, since it is the console's keyboard whatever
        /// its unit number; then the units, for a box with no mux node.
        pub fn discover() -> Result<Self, String> {
            let mut why = Vec::new();
            for path in ["/dev/wskbd", "/dev/wskbd0", "/dev/wskbd1"] {
                let file = match std::fs::OpenOptions::new().write(true).open(path) {
                    Ok(f) => f,
                    Err(e) => {
                        why.push(format!("{path}: {e}"));
                        continue;
                    }
                };
                let mut lock = WskbdLock { file, label: format!("{path} CapsLock LED (wscons)") };
                match lock.read() {
                    Ok(_) => return Ok(lock),
                    Err(e) => why.push(format!("{path}: GETLEDS {e}")),
                }
            }
            Err(why.join("; "))
        }

        pub fn label(&self) -> &str {
            &self.label
        }

        fn read(&mut self) -> Result<bool, LockError> {
            let mut leds: i32 = 0;
            // SAFETY: `leds` is a live `int`, which is exactly what
            // `WSKBDIO_GETLEDS _IOR('W', 12, int)` writes.
            let rc = unsafe {
                libc_ioctl(self.file.as_raw_fd(), WSKBDIO_GETLEDS as _, &mut leds as *mut _ as *mut _)
            };
            if rc < 0 {
                return Err(LockError::Io(io::Error::last_os_error()));
            }
            Ok(leds & WSKBD_LED_CAPS != 0)
        }
    }

    impl super::LockState for WskbdLock {
        fn caps_lock(&mut self) -> Result<bool, LockError> {
            self.read()
        }
    }
}

#[cfg(target_os = "netbsd")]
pub use wskbd::WskbdLock;

#[cfg(test)]
struct Scripted {
    steps: Vec<Result<bool, LockError>>,
    /// The last level that was *observed successfully*. Errors are failed
    /// observations, not levels, so they are not remembered as one - a source
    /// that fell back to a stale error would keep reporting the same failure
    /// forever and could never recover.
    last: Option<bool>,
}

#[cfg(test)]
impl LockState for Scripted {
    fn caps_lock(&mut self) -> Result<bool, LockError> {
        match self.steps.is_empty() {
            true => Ok(self.last.unwrap_or(false)),
            false => {
                let step = self.steps.remove(0);
                if let Ok(level) = &step {
                    self.last = Some(*level);
                }
                step
            }
        }
    }
}

/// `Scripted::new`, so tests do not have to name the `last` field.
#[cfg(test)]
impl Scripted {
    fn new(steps: Vec<Result<bool, LockError>>) -> Self {
        Scripted { steps, last: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn first_sample_only_establishes_a_baseline() {
        let mut e = EdgeDetector::new(Duration::from_millis(150));
        // A hotkey that fires at startup because the LED was already lit is a
        // hotkey nobody presses twice.
        assert!(!e.update(true, t(0)));
        assert_eq!(e.settled(), Some(true), "baseline established, not toggled");
        // And the baseline is a real baseline: holding still must not fire.
        assert!(!e.update(true, t(200)));
        assert!(!e.update(true, t(400)));
    }

    #[test]
    fn one_press_is_one_edge() {
        let mut e = EdgeDetector::new(Duration::from_millis(150));
        assert!(!e.update(false, t(0)));
        assert!(!e.update(true, t(120)));
        // Held past the dwell: this is the press.
        assert!(e.update(true, t(300)));
        // And then nothing more, however many polls see the lit LED.
        assert!(!e.update(true, t(500)));
        assert!(!e.update(true, t(700)));
    }

    #[test]
    fn make_and_break_burst_is_not_a_toggle() {
        // The failure this exists to prevent: a source reporting the key rather
        // than the LED produces a short blip per press. Two edges would toggle
        // on and straight back off, which looks like a broken hotkey.
        let mut e = EdgeDetector::new(Duration::from_millis(150));
        assert!(!e.update(false, t(0)));
        assert!(!e.update(true, t(120))); // make
        assert!(!e.update(false, t(240))); // break, well inside the dwell
        assert!(!e.update(false, t(360)));
        // The blip left the baseline exactly where it was.
        assert_eq!(e.settled(), Some(false), "a blip must not settle anything");
    }

    #[test]
    fn a_change_is_observed_twice_is_still_one_change() {
        let mut e = EdgeDetector::new(Duration::from_millis(150));
        assert!(!e.update(false, t(0)));
        assert!(!e.update(true, t(120)));
        assert!(!e.update(true, t(200))); // still inside the dwell
        assert!(e.update(true, t(300))); // held: one edge
        assert!(!e.update(true, t(400)));
    }

    #[test]
    fn toggling_off_again_is_also_one_edge() {
        let mut e = EdgeDetector::new(Duration::from_millis(150));
        // Baseline lit, then a press takes it dark: one edge, not two.
        assert!(!e.update(true, t(0)));
        assert!(!e.update(false, t(300)));
        assert!(e.update(false, t(500)));
        // And back on again, same thing.
        assert!(!e.update(true, t(600)));
        assert!(e.update(true, t(800)));
    }

    #[test]
    fn poll_reports_a_toggle_once_per_press() {
        let mut h = Hotkey::new(
            Scripted::new(vec![
                Ok(true),
                Ok(true),
                Ok(false), // the press
                Ok(false),
                Ok(false),
            ]),
            t(0),
        );
        let mut fired = 0;
        // Poll every 120ms for far longer than the script, which then holds its
        // last level. One press, one toggle - a second edge would mean the
        // level kept moving when it should have been still.
        for i in 0..8 {
            h.poll(t(i * 120), &mut || fired += 1);
        }
        assert_eq!(fired, 1, "one press, one toggle");
    }

    #[test]
    fn a_failing_read_does_not_toggle_and_does_not_stop_the_loop() {
        let mut h = Hotkey::new(
            // baseline dark, a failed read, dark again, then a press that stays
            Scripted::new(vec![
                Ok(false),
                Err(LockError::Unsupported("no GET_REPORT")),
                Ok(false),
                Ok(false),
                Ok(true),
                Ok(true),
                Ok(true),
            ]),
            t(0),
        );
        let mut fired = 0;
        for i in 0..20 {
            h.poll(t(i * 120), &mut || fired += 1);
        }
        assert_eq!(fired, 1, "an unreadable poll must not look like a change");
    }

    #[test]
    fn schedule_is_reported_not_spun() {
        let mut h = Hotkey::new(Scripted::new(vec![]), t(0));
        // Due immediately on the first poll, then not again until the interval
        // has passed. A caller can sleep on `wait` rather than spin.
        assert!(h.due(t(0)));
        h.poll(t(0), &mut || {});
        assert!(!h.due(t(100)));
        // Sub-millisecond slack: `Instant` arithmetic keeps nanoseconds but
        // `Duration::from_millis(120)` is not exactly representable once it has
        // been through a clock read, and this is a scheduling property, not a
        // bit-exact one.
        let w = h.wait(t(0)).as_millis();
        assert!((119..=120).contains(&w), "wait was {w}ms");
        let w = h.wait(t(100)).as_millis();
        assert!((19..=20).contains(&w), "wait was {w}ms");
        assert!(h.due(t(1120)));
        assert_eq!(h.wait(t(1300)), Duration::ZERO);
    }
}
