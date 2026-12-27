//! The wscons keyboard event stream (`/dev/wskbd`).
//!
//! What each key *means* is decided by `crate::input::Router`; this module only
//! opens the device and turns it into `(type, value)` pairs.
//!
//! This replaces reading the CapsLock *LED* (see `hotkey.rs`) with reading the
//! *keys*. The LED route never fired on the appliance: `WSKBDIO_GETLEDS` on the
//! mux answers for whichever child keyboard it asks last, and the lock state is
//! tracked per keyboard, so a CapsLock on the internal keyboard did not show up
//! where it was read. Reading events has none of that ambiguity, and it is the
//! only route to the brightness keys at all.
//!
//! Opening `/dev/wskbd` (wsmux1, the display's keyboard mux) for reading puts
//! every keyboard in the mux into event mode (`sc_translating = 0`): keys come
//! here as USB HID usages instead of going to the console. That is what X11
//! does, and it is wanted here - the console behind the framebuffer is an
//! invisible root shell, and keystrokes typed on the appliance used to land in
//! it. Closing the device (including by dying) hands the keyboard back.
//!
//! A second opener gets `EBUSY`, so this is also a second guard against two
//! clients.
//!
//! On the Apple internal keyboard F1/F2 without Fn arrive as plain F1/F2
//! (0x3a/0x3b). With Fn, `ukbd(4)` turns them into `PMFE_DISPLAY_BRIGHTNESS_*`
//! events that nothing on x86 listens to, and they never reach this stream.

#[cfg(target_os = "netbsd")]
pub use wskbd::Keyboard;

#[cfg(target_os = "netbsd")]
mod wskbd {
    use crate::display::fb::libc_ioctl;
    use std::ffi::c_ulong;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::unix::io::AsRawFd;
    use std::time::Duration;

    // _IOW is IOC_IN (0x8000_0000) on NetBSD, _IOR is IOC_OUT (0x4000_0000).
    const WSKBDIO_GTYPE: c_ulong = 0x4004_5700; // _IOR('W', 0, u_int)
    const WSKBDIO_SETLEDS: c_ulong = 0x8004_570b; // _IOW('W', 11, int)
    const WSKBDIO_SETVERSION: c_ulong = 0x8004_5719; // _IOW('W', 25, int)
    const WSEVENT_VERSION: i32 = 1;
    const WSKBD_LED_CAPS: i32 = 0x01;
    const POLLIN: i16 = 0x0001;

    /// `struct wscons_event` at `WSEVENT_VERSION` 1: `u_int`, `int`, and a
    /// `struct timespec` whose `time_t` is 64-bit on every NetBSD port.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WsEvent {
        ty: u32,
        value: i32,
        tv_sec: i64,
        tv_nsec: std::ffi::c_long,
    }

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
    }

    pub struct Keyboard {
        file: File,
        buf: Vec<u8>,
        /// `WSKBD_TYPE_*`: 5 USB, 11 ADB (old PowerPC Macs), ...
        pub kind: u32,
    }

    impl Keyboard {
        pub const PATH: &'static str = "/dev/wskbd";

        pub fn open() -> io::Result<Self> {
            // Read-write: SETLEDS needs FWRITE, reading is what takes event mode.
            let file = std::fs::OpenOptions::new().read(true).write(true).open(Self::PATH)?;
            let fd = file.as_raw_fd();
            let mut version = WSEVENT_VERSION;
            // SAFETY: an int in, as the ioctl declares.
            if unsafe { libc_ioctl(fd, WSKBDIO_SETVERSION, &mut version as *mut i32) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut ty: u32 = 0;
            // Informational only; a mux with no keyboard yet has no type.
            unsafe { libc_ioctl(fd, WSKBDIO_GTYPE, &mut ty as *mut u32) };
            log::info!("[MRS 12k] {} opened in event mode (keyboard type {ty})", Self::PATH);
            Ok(Keyboard { file, buf: vec![0u8; 32 * std::mem::size_of::<WsEvent>()], kind: ty })
        }

        /// The CapsLock LED is ours now; show the HUD state on it.
        pub fn set_caps_led(&self, on: bool) {
            let mut leds = if on { WSKBD_LED_CAPS } else { 0 };
            unsafe { libc_ioctl(self.file.as_raw_fd(), WSKBDIO_SETLEDS, &mut leds as *mut i32) };
        }

        /// Wait up to `timeout` (forever for `None`) and return `(type, value)`
        /// pairs. An empty result is a timeout.
        pub fn read(&mut self, timeout: Option<Duration>) -> io::Result<Vec<(u32, i32)>> {
            let ms = timeout.map_or(-1, |d| d.as_millis().min(i32::MAX as u128) as i32);
            let mut p = PollFd { fd: self.file.as_raw_fd(), events: POLLIN, revents: 0 };
            // SAFETY: one live pollfd.
            let n = unsafe { poll(&mut p, 1, ms) };
            if n < 0 {
                let e = io::Error::last_os_error();
                return if e.kind() == io::ErrorKind::Interrupted { Ok(Vec::new()) } else { Err(e) };
            }
            if n == 0 {
                return Ok(Vec::new());
            }
            let got = self.file.read(&mut self.buf)?;
            if got == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "keyboard closed"));
            }
            let size = std::mem::size_of::<WsEvent>();
            Ok(self.buf[..got - got % size]
                .chunks_exact(size)
                .map(|c| {
                    // SAFETY: `c` is exactly one event's bytes; read_unaligned
                    // because a Vec<u8> promises no alignment.
                    let e: WsEvent = unsafe { std::ptr::read_unaligned(c.as_ptr().cast()) };
                    (e.ty, e.value)
                })
                .collect())
        }
    }
}
