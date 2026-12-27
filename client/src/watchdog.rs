//! Say why when the picture loop stops for good.
//!
//! A loop stuck inside the graphics driver cannot be killed, and the frozen picture says nothing.
//! The kernel's software watchdog is armed here and told every few seconds that all is well, but
//! only while the loop still turns. When it runs out, the kernel stops and puts on the screen where
//! this process hangs (kernel/mrs_bootwdog.c), for a photo. It is off again as soon as this process
//! is gone (an update, sleep, a crash: rc starts the next one).

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

static TURNS: AtomicU32 = AtomicU32::new(0);

/// The picture loop went round once more.
pub fn turn() {
    TURNS.fetch_add(1, Relaxed);
}

/// rc sets `MRS_WATCHDOG` (`watchdog=0` in /etc/mrs.conf: not).
#[cfg(target_os = "netbsd")]
pub fn start() {
    use std::os::fd::AsRawFd;
    use std::os::raw::c_ulong;

    const PERIOD_S: u32 = 60;
    const TICKLE_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
    /// `struct wdog_mode` from <sys/wdog.h>.
    #[repr(C)]
    struct Mode {
        name: [u8; 16],
        mode: i32,
        period: u32,
    }
    const UTICKLE: i32 = 2;
    const SMODE: c_ulong = 0x8018_7701; // _IOW('w', 1, struct wdog_mode)
    const TICKLE: c_ulong = 0x2000_7703; // _IO('w', 3)
    extern "C" {
        fn ioctl(fd: i32, req: c_ulong, ...) -> i32;
    }

    if std::env::var("MRS_WATCHDOG").as_deref() != Ok("1") {
        return;
    }
    let dev = match std::fs::OpenOptions::new().read(true).write(true).open("/dev/watchdog") {
        Ok(f) => f,
        Err(e) => return log::warn!("[MRS 35] no watchdog: /dev/watchdog: {e}"),
    };
    let mut m = Mode { name: [0; 16], mode: UTICKLE, period: PERIOD_S };
    m.name[..7].copy_from_slice(b"swwdog0");
    // SAFETY: the struct this request reads.
    if unsafe { ioctl(dev.as_raw_fd(), SMODE, &m as *const Mode) } != 0 {
        return log::warn!("[MRS 35] no watchdog: {}", std::io::Error::last_os_error());
    }
    log::info!("[MRS 35] watchdog on: a picture loop stuck for {PERIOD_S} s stops the machine and shows where");
    std::thread::spawn(move || {
        let mut seen = TURNS.load(Relaxed);
        loop {
            std::thread::sleep(TICKLE_EVERY);
            let turns = TURNS.load(Relaxed);
            if turns == seen {
                log::warn!("[MRS 35] the picture loop has not turned for {} s", TICKLE_EVERY.as_secs());
                continue;
            }
            seen = turns;
            // SAFETY: takes no argument.
            unsafe { ioctl(dev.as_raw_fd(), TICKLE) };
        }
    });
}

#[cfg(not(target_os = "netbsd"))]
pub fn start() {}
