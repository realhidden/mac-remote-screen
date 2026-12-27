//! Refuse to start a second client on a display device.
//!
//! This exists because of a specific, observed failure. Two `mrsd` processes
//! were running against `/dev/ttyE0` on the appliance - a stale one that the
//! `pkill -x mrsd` used to clean them up had failed to kill, and a new one. Each
//! keeps its own `prev` frame for dirty-row elision, and each writes rows the
//! other considers changed, so they overwrite one another continuously. On the
//! panel this presented as the HUD overlay blinking, and the desktop flickering
//! behind it. Neither process was wrong on its own; the pair is a state
//! neither was designed for.
//!
//! Note what went wrong there, because it is the reason this module exists and
//! the reason nobody should reach for a pattern-based kill again. NetBSD's
//! `ps -o comm` prints the *full path* of the executable, not the basename as
//! Linux does, so the name `pkill -x` matches against is `/usr/local/bin/mrsd`
//! and `-x mrsd` matches nothing at all. `pkill -x` exited 0 having killed
//! nothing, which looks exactly like success. On NetBSD use `pkill mrsd`
//! (substring), or better the flock below, which needs no name matching and
//! cannot be defeated by a rename.
//!
//! The root cause was not that the framebuffer can be opened twice - it is a
//! character device, and that is expected. It was that nothing established
//! *ownership*. `open(O_RDWR)` succeeding says only that the device exists.
//!
//! So the claim is made explicitly, with `flock`, on a small lock file rather
//! than on the device: locking `/dev/ttyE0` itself would be wrong, since a
//! console or getty may legitimately hold it, and the failure we care about is
//! a second *client*, not a second opener of the device.
//!
//! `flock` is used rather than a bare pidfile because the kernel releases it
//! when the process dies for any reason - crash, `SIGKILL`, power loss. A
//! pidfile read races with process exit and needs stale-pid heuristics; this
//! needs none.

use std::path::{Path, PathBuf};

/// Where the claim is recorded. `/var/run` is the conventional place for
/// runtime state that must not survive a reboot, and it exists on both NetBSD
/// and Linux, which are the only platforms this serves.
const LOCK_PATH: &str = "/var/run/mrsd-display.lock";

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;
const SEEK_SET: i32 = 0;

// BSD value (NetBSD, and macOS so the module compiles on the development host,
// where `claim_display` never claims anything: only the `fb` display exists on NetBSD).
const O_CREAT: i32 = 0x0200;
const O_RDWR: i32 = 2;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

extern "C" {
    #[link_name = "open"]
    fn libc_open(path: *const std::os::raw::c_char, flags: i32, ...) -> i32;
    #[link_name = "close"]
    fn libc_close(fd: i32) -> i32;
    #[link_name = "read"]
    fn libc_read(fd: i32, buf: *mut std::os::raw::c_void, count: usize) -> isize;
    #[link_name = "write"]
    fn libc_write(fd: i32, buf: *const std::os::raw::c_void, count: usize) -> isize;
    #[link_name = "ftruncate"]
    fn libc_ftruncate(fd: i32, length: i64) -> i32;
    #[link_name = "lseek"]
    fn libc_lseek(fd: i32, offset: i64, whence: i32) -> i64;
    #[link_name = "fcntl"]
    fn libc_fcntl(fd: i32, cmd: i32, ...) -> i32;
    #[link_name = "flock"]
    fn libc_flock(fd: i32, operation: i32) -> i32;
    fn getpid() -> i32;
}

/// An exclusive claim on the display, held for as long as this value lives.
pub struct DisplayLock {
    path: PathBuf,
    fd: i32,
}

impl DisplayLock {
    /// Take exclusive ownership, or explain who already has it.
    ///
    /// The error names the holding pid deliberately. "Already running" is
    /// useless to somebody holding a keyboard, not a terminal, against a
    /// headless machine: they need to know *which* process to go and look at.
    pub fn acquire(path: &str) -> Result<Self, String> {
        let path = PathBuf::from(path);
        let c = std::ffi::CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| format!("lock path {} contains a NUL", path.display()))?;

        // Not O_TRUNC: truncating before taking the lock would let a losing
        // racer erase the winner's pid before reading it back, turning a
        // precise error into a bare "busy".
        let fd = unsafe { libc_open(c.as_ptr(), O_RDWR | O_CREAT, 0o644) };
        if fd < 0 {
            return Err(format!(
                "cannot open {} ({}) - continuing without a uniqueness guarantee",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }

        // Close-on-exec: a flock belongs to the open file *description*, so a child that inherits
        // this fd (the dns-sd advertiser) keeps the lock alive after we are gone, and a restarted
        // mrsd then refuses to start because "someone" holds the display.
        unsafe { libc_fcntl(fd, F_SETFD, FD_CLOEXEC) };

        if unsafe { libc_flock(fd, LOCK_EX | LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            let holder = read_holder(fd);
            unsafe { libc_close(fd) };
            let who = match holder {
                Some(pid) => format!("pid {pid}"),
                None => err.to_string(),
            };
            return Err(format!(
                "another mrsd already owns {} ({who}). Two clients on one \
                 framebuffer overwrite each other's rows and the screen flickers. \
                 Stop the other one first.",
                path.display()
            ));
        }

        // Now that the lock is held, it is safe to rewrite the contents.
        let pid = format!("{}\n", unsafe { getpid() });
        unsafe {
            libc_ftruncate(fd, 0);
            libc_lseek(fd, 0, SEEK_SET);
        }
        write_all(fd, pid.as_bytes());

        Ok(Self { path, fd })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DisplayLock {
    fn drop(&mut self) {
        // Explicit rather than left to close(2): the intent is that the claim
        // covers presentation, and releasing it in a documented place makes the
        // window legible.
        unsafe {
            libc_flock(self.fd, LOCK_UN);
            libc_close(self.fd);
        }
    }
}

/// Convenience for the standard path.
pub fn acquire_default() -> Result<DisplayLock, String> {
    DisplayLock::acquire(LOCK_PATH)
}

/// Read the recorded pid. A missing or unparseable file is not an error - the
/// lock is the authority, the pid is only there to make the message useful.
fn read_holder(fd: i32) -> Option<i32> {
    if unsafe { libc_lseek(fd, 0, SEEK_SET) } < 0 {
        return None;
    }
    let mut buf = [0u8; 32];
    let got = unsafe { libc_read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if got <= 0 {
        return None;
    }
    std::str::from_utf8(&buf[..got as usize])
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|p| *p > 0)
}

fn write_all(fd: i32, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { libc_write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n <= 0 {
            return;
        }
        bytes = &bytes[n as usize..];
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The lock must not outlive its process through a child: the dns-sd advertiser mrsd spawns
    /// used to inherit the fd, keep the flock after mrsd died, and block the restarted mrsd.
    #[test]
    fn a_child_process_does_not_keep_the_lock() {
        let path = format!("{}/mrs-lock-test-{}", std::env::temp_dir().display(), std::process::id());
        let lock = DisplayLock::acquire(&path).expect("first claim");
        let mut child = std::process::Command::new("sleep").arg("5").spawn().expect("spawn");
        drop(lock);
        // The child is still running; if it had inherited the fd the lock would still be held.
        let again = DisplayLock::acquire(&path);
        let _ = child.kill();
        let _ = std::fs::remove_file(&path);
        assert!(again.is_ok(), "lock held by a child: {:?}", again.err());
    }
}
