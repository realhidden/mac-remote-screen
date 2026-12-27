//! The keyboard's own light on MacBooks, by hand or by the light sensor next to the camera.
//!
//! Both hang off Apple's SMC, which NetBSD's driver cannot talk to on every Mac (its handshake
//! times out on the MacBookAir7,2) and which keeps the machine from suspending, so the kernel
//! leaves it alone and this thread is its only user. The handshake is the one of Linux' applesmc.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};

pub const MAX: usize = 20;
const FILE: &str = "/etc/mrs-kbdlight";

static PRESENT: AtomicBool = AtomicBool::new(false);
static AUTO: AtomicBool = AtomicBool::new(true);
/// The level set by hand.
static LEVEL: AtomicUsize = AtomicUsize::new(6);
/// The level it shines at, whoever chose it.
static SHOWN: AtomicUsize = AtomicUsize::new(0);
/// The screen is off, so the keys are dark too.
static DARK: AtomicBool = AtomicBool::new(false);
/// Counts the changes, for the thread to act on at once.
static CHANGES: AtomicU32 = AtomicU32::new(0);

/// Whether this machine has a keyboard light we can set.
pub fn present() -> bool {
    PRESENT.load(Relaxed)
}

fn parse(s: &str) -> Option<Option<usize>> {
    match s.trim() {
        "auto" => Some(None),
        s => s.strip_suffix('%')?.parse::<usize>().ok().map(|p| Some(p.min(100) * MAX / 100)),
    }
}

fn save() {
    let s = if AUTO.load(Relaxed) { "auto\n".into() } else { format!("{}%\n", LEVEL.load(Relaxed) * 100 / MAX) };
    let _ = std::fs::write(FILE, s);
    CHANGES.fetch_add(1, Relaxed);
    log::info!("[MRS 63] keyboard light {}", label());
}

/// One step brighter (+1) or darker (-1) than it is now, and by hand from here on.
pub fn step(dir: i32) {
    let was = if AUTO.load(Relaxed) { SHOWN.load(Relaxed) } else { LEVEL.load(Relaxed) };
    LEVEL.store((was as i32 + dir).clamp(0, MAX as i32) as usize, Relaxed);
    AUTO.store(false, Relaxed);
    save();
}

/// Back to the light sensor.
pub fn auto() {
    AUTO.store(true, Relaxed);
    save();
}

/// The screen went off (or came back).
pub fn dark(on: bool) {
    DARK.store(on, Relaxed);
    CHANGES.fetch_add(1, Relaxed);
}

/// "30%", or "auto, 30%".
pub fn label() -> String {
    if AUTO.load(Relaxed) {
        format!("auto, {}%", SHOWN.load(Relaxed) * 100 / MAX)
    } else {
        format!("{}%", LEVEL.load(Relaxed) * 100 / MAX)
    }
}

/// 0 to 1, for a bar.
pub fn share() -> f64 {
    let l = if AUTO.load(Relaxed) { SHOWN.load(Relaxed) } else { LEVEL.load(Relaxed) };
    l as f64 / MAX as f64
}

/// What the room asks for: a little in the dark, more in dim light, none where the keys can be
/// read anyway. It goes out above 60 lux and comes back below 40, so that it does not flicker.
fn level_for(lux: f32, lit: bool) -> usize {
    if lux > if lit { 60.0 } else { 40.0 } {
        0
    } else {
        5 + (lux.min(30.0) / 30.0 * 5.0).round() as usize
    }
}

/// The duty for a level. The eye sees ratios, so the low levels are close together.
fn duty(level: usize) -> u8 {
    (level * level * 255).div_ceil(MAX * MAX) as u8
}

/// The sensor's answer in lux. Newer Macs do the sum themselves (18.14 fixed point); older ones
/// give the two raw channels only, of which the first is roughly four counts a lux.
fn lux(alv: &[u8]) -> Option<f32> {
    match *alv {
        [0, ..] => None,
        [_, _, _, _, _, _, a, b, c, d] => Some(u32::from_be_bytes([a, b, c, d]) as f32 / 16384.0),
        [_, _, a, b, ..] => Some(u16::from_be_bytes([a, b]) as f32 / 4.0),
        _ => None,
    }
}

/// Look for the light, and look after it from a thread of its own.
pub fn start() {
    match std::fs::read_to_string(FILE).ok().and_then(|s| parse(&s)) {
        Some(Some(l)) => {
            LEVEL.store(l, Relaxed);
            AUTO.store(false, Relaxed);
        }
        _ => AUTO.store(true, Relaxed),
    }
    #[cfg(all(target_os = "netbsd", any(target_arch = "x86", target_arch = "x86_64")))]
    let _ = std::thread::Builder::new().name("kbdlight".into()).spawn(run);
}

#[cfg(all(target_os = "netbsd", any(target_arch = "x86", target_arch = "x86_64")))]
fn run() {
    use std::time::Duration;
    // The ports are Apple's; elsewhere something else may live there.
    if !crate::ui::sysinfo::sysctl("machdep.dmi.system-vendor").is_some_and(|v| v.starts_with("Apple")) {
        return;
    }
    let smc = match smc::Smc::open() {
        Ok(s) => s,
        Err(e) => return log::info!("[MRS 63] no SMC: {e}"),
    };
    if smc.len(b"LKSB") != Some(2) {
        return log::info!("[MRS 63] no keyboard light");
    }
    let sensor = smc.len(b"ALV0").filter(|&n| n == 6 || n == 10);
    PRESENT.store(true, Relaxed);
    log::info!("[MRS 63] keyboard light: {}, light sensor {}", label(), if sensor.is_some() { "found" } else { "missing" });
    let read = || {
        let mut b = [0u8; 10];
        let b = &mut b[..sensor?];
        smc.read(b"ALV0", b).then(|| lux(b)).flatten()
    };
    let (mut light, mut now, mut logged, mut failed) = (None::<f32>, None::<u8>, usize::MAX, false);
    loop {
        let seen = CHANGES.load(Relaxed);
        let level = if DARK.load(Relaxed) {
            0
        } else if AUTO.load(Relaxed) {
            if let Some(l) = read() {
                // A hand over the sensor or a passing car is not the room.
                light = Some(light.map_or(l, |was| was + (l - was) * 0.3));
            }
            let l = level_for(light.unwrap_or(0.0), SHOWN.load(Relaxed) > 0);
            if l != logged {
                logged = l;
                log::info!("[MRS 63] room at {:.1} lux: keyboard light {}%", light.unwrap_or(-1.0), l * 100 / MAX);
            }
            l
        } else {
            LEVEL.load(Relaxed)
        };
        SHOWN.store(level, Relaxed);
        let to = duty(level);
        while now != Some(to) && seen == CHANGES.load(Relaxed) {
            let from = now.unwrap_or(0) as i32;
            let d = to as i32 - from;
            let next = (from + if d.abs() <= 6 { d } else { d / 4 + d.signum() }) as u8;
            if !smc.write(b"LKSB", &[next, 0]) {
                if !failed {
                    log::warn!("[MRS 63] setting the keyboard light failed");
                }
                failed = true;
                break;
            }
            failed = false;
            now = Some(next);
        }
        for _ in 0..if AUTO.load(Relaxed) && !DARK.load(Relaxed) { 10 } else { 50 } {
            if seen != CHANGES.load(Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(all(target_os = "netbsd", any(target_arch = "x86", target_arch = "x86_64")))]
mod smc {
    use std::arch::asm;
    use std::time::{Duration, Instant};

    const DATA: u16 = 0x300;
    const CMD: u16 = 0x304;
    const READY: u8 = 1; // a byte waits to be read
    const CLOSED: u8 = 2; // takes nothing right now
    const BUSY: u8 = 4; // in the middle of a command
    const READ: u8 = 0x10;
    const WRITE: u8 = 0x11;
    const DESCRIBE: u8 = 0x13;

    /// Only for the thread that opened it: the right to use the ports is the thread's.
    pub struct Smc(std::marker::PhantomData<*const ()>);

    impl Smc {
        pub fn open() -> std::io::Result<Smc> {
            extern "C" {
                fn sysarch(op: i32, args: *mut std::ffi::c_void) -> i32;
            }
            const X86_IOPL: i32 = 2;
            let mut level = 3i32;
            // SAFETY: X86_IOPL takes a struct of one int.
            if unsafe { sysarch(X86_IOPL, (&mut level as *mut i32).cast()) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Smc(std::marker::PhantomData))
        }

        fn get(&self, port: u16) -> u8 {
            let v: u8;
            // SAFETY: `open` got this thread the right to; reading these two has no other effect.
            unsafe { asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
            v
        }

        fn put(&self, port: u16, v: u8) {
            // SAFETY: as above; the callers keep to the SMC's handshake.
            unsafe { asm!("out dx, al", in("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
        }

        /// Wait for the status bits in `mask` to be `want`. Some answers take 10 ms: not worth spinning for.
        fn wait(&self, want: u8, mask: u8) -> Option<()> {
            let start = Instant::now();
            loop {
                if self.get(CMD) & mask == want {
                    return Some(());
                }
                let t = start.elapsed();
                if t > Duration::from_millis(150) {
                    return None;
                }
                if t > Duration::from_micros(100) {
                    std::thread::sleep(Duration::from_micros(500));
                }
            }
        }

        fn command(&self, c: u8) -> Option<()> {
            self.wait(0, CLOSED)?;
            self.put(CMD, c);
            Some(())
        }

        fn send(&self, b: u8) -> Option<()> {
            self.wait(0, CLOSED)?;
            self.wait(BUSY, BUSY)?;
            self.put(DATA, b);
            Some(())
        }

        fn begin(&self, c: u8, key: &[u8; 4], len: usize) -> Option<()> {
            if self.wait(0, BUSY).is_none() {
                self.command(READ)?; // ends whatever it was at
                self.wait(0, BUSY)?;
            }
            self.command(c)?;
            for &b in key {
                self.send(b)?;
            }
            self.send(len as u8)
        }

        fn ask(&self, c: u8, key: &[u8; 4], into: &mut [u8]) -> Option<()> {
            self.begin(c, key, into.len())?;
            for b in into {
                self.wait(READY | BUSY, READY | BUSY)?;
                *b = self.get(DATA);
            }
            for _ in 0..16 {
                std::thread::sleep(Duration::from_micros(10));
                if self.get(CMD) & READY == 0 {
                    break;
                }
                self.get(DATA);
            }
            self.wait(0, BUSY)
        }

        /// How many bytes a key holds; None if there is no such key.
        pub fn len(&self, key: &[u8; 4]) -> Option<usize> {
            let mut d = [0; 6];
            self.ask(DESCRIBE, key, &mut d).map(|_| d[0] as usize)
        }

        pub fn read(&self, key: &[u8; 4], into: &mut [u8]) -> bool {
            self.ask(READ, key, into).is_some()
        }

        pub fn write(&self, key: &[u8; 4], v: &[u8]) -> bool {
            (|| {
                self.begin(WRITE, key, v.len())?;
                for &b in v {
                    self.send(b)?;
                }
                self.wait(0, BUSY)
            })()
            .is_some()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_decides() {
        assert_eq!(level_for(0.0, false), 5);
        assert_eq!(level_for(30.0, true), 10);
        assert!((0..60).all(|l| level_for(l as f32, true) >= level_for(l as f32 - 1.0, true)));
        assert_eq!((level_for(50.0, true), level_for(50.0, false)), (10, 0), "no flicker at the edge");
        assert_eq!(level_for(500.0, true), 0);
    }

    #[test]
    fn every_level_is_brighter_than_the_last() {
        assert_eq!((duty(0), duty(MAX)), (0, 255));
        assert!((1..=MAX).all(|l| duty(l) > duty(l - 1)));
    }

    #[test]
    fn reads_the_sensor() {
        assert_eq!(lux(&[1, 1, 0, 3, 0, 0, 0, 0, 0, 0]), Some(0.0));
        assert_eq!(lux(&[1, 1, 2, 0, 0, 9, 0, 0x0a, 0x80, 0]), Some(42.0));
        assert_eq!(lux(&[1, 0, 0, 80, 0, 0]), Some(20.0));
        assert_eq!(lux(&[0, 1, 0, 3, 0, 0, 0, 0, 0, 0]), None, "not valid yet");
    }

    #[test]
    fn reads_the_saved_setting() {
        assert_eq!(parse("auto\n"), Some(None));
        assert_eq!(parse("35%\n"), Some(Some(7)));
        assert_eq!(parse("x"), None);
    }
}
