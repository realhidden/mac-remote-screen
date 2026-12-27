//! Tear-free presents through the kernel's DRM/KMS driver: two buffers of our own, the hidden one
//! drawn into and swapped in at the panel's next refresh. Raw ioctls (NetBSD's drmkms has the
//! Linux interface), because the appliance has no libdrm.
//!
//! wsdisplay stays the owner of the screen: this borrows the mode the console set up and puts the
//! console's framebuffer back at the end. Anything unexpected is an `Err`, and `fb.rs` goes on
//! copying into the visible framebuffer as it does on machines without such a driver.

use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const O_RDWR: c_int = 2;
const O_CLOEXEC: c_int = 0x0040_0000;
const PROT_RW: c_int = 3;
const MAP_SHARED: c_int = 1;
const POLLIN: i16 = 1;
/// A refresh is 17 ms; a swap this late is not coming.
const FLIP_TIMEOUT_MS: c_int = 200;
const PAGE_FLIP_EVENT: u32 = 1;

extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
    fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn poll(fds: *mut PollFd, n: u32, timeout: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
}

#[repr(C)]
struct PollFd { fd: c_int, events: i16, revents: i16 }

const fn iowr<T>(nr: u32) -> c_ulong {
    (0xc000_0000u32 | (std::mem::size_of::<T>() as u32) << 16 | (b'd' as u32) << 8 | nr) as c_ulong
}
const SET_MASTER: c_ulong = 0x2000_641e;
const DROP_MASTER: c_ulong = 0x2000_641f;

#[derive(Default)]
#[repr(C)]
struct Version {
    major: c_int, minor: c_int, patch: c_int,
    name_len: usize, name: usize, date_len: usize, date: usize, desc_len: usize, desc: usize,
}
#[derive(Default)]
#[repr(C)]
struct CardRes {
    fbs: u64, crtcs: u64, connectors: u64, encoders: u64,
    n_fbs: u32, n_crtcs: u32, n_connectors: u32, n_encoders: u32,
    min_w: u32, max_w: u32, min_h: u32, max_h: u32,
}
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Mode {
    clock: u32,
    hdisplay: u16, hsync_start: u16, hsync_end: u16, htotal: u16, hskew: u16,
    vdisplay: u16, vsync_start: u16, vsync_end: u16, vtotal: u16, vscan: u16,
    vrefresh: u32, flags: u32, kind: u32, name: [u8; 32],
}
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Crtc {
    connectors: u64, n_connectors: u32,
    id: u32, fb: u32, x: u32, y: u32, gamma_size: u32, mode_valid: u32, mode: Mode,
}
#[derive(Default)]
#[repr(C)]
struct Encoder { id: u32, kind: u32, crtc: u32, possible_crtcs: u32, possible_clones: u32 }
#[derive(Default)]
#[repr(C)]
struct Connector {
    encoders: u64, modes: u64, props: u64, prop_values: u64,
    n_modes: u32, n_props: u32, n_encoders: u32,
    encoder: u32, id: u32, kind: u32, kind_id: u32, connection: u32, mm_w: u32, mm_h: u32, subpixel: u32, pad: u32,
}
#[derive(Default)]
#[repr(C)]
struct FbCmd { id: u32, w: u32, h: u32, pitch: u32, bpp: u32, depth: u32, handle: u32 }
#[derive(Default)]
#[repr(C)]
struct PageFlip { crtc: u32, fb: u32, flags: u32, reserved: u32, user: u64 }
#[derive(Default)]
#[repr(C)]
struct CreateDumb { h: u32, w: u32, bpp: u32, flags: u32, handle: u32, pitch: u32, size: u64 }
#[derive(Default)]
#[repr(C)]
struct MapDumb { handle: u32, pad: u32, offset: u64 }

const _: () = assert!(std::mem::size_of::<Mode>() == 68 && std::mem::size_of::<Crtc>() == 104);
const _: () = assert!(std::mem::size_of::<CardRes>() == 64 && std::mem::size_of::<Connector>() == 80);

fn call<T>(fd: c_int, nr: u32, v: &mut T) -> Result<(), String> {
    // SAFETY: `v` is the layout request `nr` reads and fills; its size is in the request.
    if unsafe { ioctl(fd, iowr::<T>(nr), v as *mut T) } == 0 {
        return Ok(());
    }
    Err(format!("DRM ioctl {nr:#x}: {}", std::io::Error::last_os_error()))
}

struct Page { fb: u32, ptr: *mut u8, size: usize }

/// What `restore` needs, reachable from a signal handler.
struct Console { fd: c_int, crtc: Crtc, connector: u32 }
static CONSOLE: AtomicUsize = AtomicUsize::new(0);

/// Put the console's framebuffer back and close the device. Only syscalls: runs in a signal handler.
pub fn restore() {
    let p = CONSOLE.swap(0, Relaxed) as *mut Console;
    if p.is_null() {
        return;
    }
    // SAFETY: leaked by `Flipper::open` and taken out of CONSOLE exactly once.
    unsafe {
        let c = &mut *p;
        c.crtc.connectors = &c.connector as *const u32 as u64;
        c.crtc.n_connectors = 1;
        ioctl(c.fd, iowr::<Crtc>(0xa2), &mut c.crtc as *mut Crtc);
        close(c.fd);
    }
}

pub struct Flipper { fd: c_int, crtc: u32, pages: Vec<Page>, pub stride: usize, pending: bool }

impl Flipper {
    pub fn open(w: usize, h: usize) -> Result<Flipper, String> {
        // SAFETY: a NUL-terminated path. Not inherited: a child would keep the display ours.
        let fd = unsafe { open(c"/dev/dri/card0".as_ptr(), O_RDWR | O_CLOEXEC) };
        if fd < 0 {
            return Err(format!("/dev/dri/card0: {}", std::io::Error::last_os_error()));
        }
        let mut f = Flipper { fd, crtc: 0, pages: Vec::new(), stride: 0, pending: false };
        f.setup(w, h)?; // Drop closes
        Ok(f)
    }

    fn setup(&mut self, w: usize, h: usize) -> Result<(), String> {
        let fd = self.fd;
        let mut name = [0u8; 16];
        let mut v = Version { name_len: name.len(), name: name.as_mut_ptr() as usize, ..Default::default() };
        call(fd, 0x00, &mut v)?;
        // The one driver this has run on; others keep the copy until somebody tries them.
        let name = String::from_utf8_lossy(&name[..v.name_len.min(name.len())]).into_owned();
        if name != "i915" && !std::env::var("MRS_FLIP").is_ok_and(|v| v == "1") {
            return Err(format!("not tried on {name}"));
        }
        // SAFETY: no argument. The first to open the device is master already.
        unsafe { ioctl(fd, SET_MASTER) };

        let (mut crtcs, mut connectors) = ([0u32; 16], [0u32; 32]);
        let mut res = CardRes {
            crtcs: crtcs.as_mut_ptr() as u64, n_crtcs: 16,
            connectors: connectors.as_mut_ptr() as u64, n_connectors: 32, ..Default::default()
        };
        call(fd, 0xa0, &mut res)?;
        // Exactly one lit output, at our size: with a second one plugged in the console mirrors
        // onto both, and taking one over would split them.
        let mut lit = Vec::new();
        for &id in &crtcs[..(res.n_crtcs as usize).min(16)] {
            let mut c = Crtc { id, ..Default::default() };
            call(fd, 0xa1, &mut c)?;
            if c.mode_valid != 0 && c.fb != 0 {
                lit.push(c);
            }
        }
        let crtc = match lit[..] {
            [c] if (c.mode.hdisplay as usize, c.mode.vdisplay as usize) == (w, h) => c,
            _ => return Err(format!("{} lit output(s), none alone at {w}x{h}", lit.len())),
        };
        let mut connector = None;
        for &id in &connectors[..(res.n_connectors as usize).min(32)] {
            // One mode asked for: with none the kernel probes the output, which takes long.
            let mut mode = Mode::default();
            let mut c = Connector { id, n_modes: 1, modes: &mut mode as *mut Mode as u64, ..Default::default() };
            call(fd, 0xa7, &mut c)?;
            let mut e = Encoder { id: c.encoder, ..Default::default() };
            if c.encoder != 0 && call(fd, 0xa6, &mut e).is_ok() && e.crtc == crtc.id {
                connector = Some(id);
            }
        }
        let connector = connector.ok_or("no connector on the lit output")?;

        for _ in 0..2 {
            let mut d = CreateDumb { w: w as u32, h: h as u32, bpp: 32, ..Default::default() };
            call(fd, 0xb2, &mut d)?;
            let mut m = MapDumb { handle: d.handle, ..Default::default() };
            call(fd, 0xb3, &mut m)?;
            let mut fb = FbCmd {
                w: w as u32, h: h as u32, pitch: d.pitch, bpp: 32, depth: 24, handle: d.handle, ..Default::default()
            };
            call(fd, 0xae, &mut fb)?;
            // SAFETY: a fresh shared mapping of the buffer just made, `size` bytes long.
            let p = unsafe { mmap(std::ptr::null_mut(), d.size as usize, PROT_RW, MAP_SHARED, fd, m.offset as i64) };
            if p as isize == -1 {
                return Err(format!("mapping a buffer: {}", std::io::Error::last_os_error()));
            }
            self.stride = d.pitch as usize;
            self.pages.push(Page { fb: fb.id, ptr: p as *mut u8, size: d.size as usize });
        }
        self.crtc = crtc.id;
        CONSOLE.store(Box::into_raw(Box::new(Console { fd, crtc, connector })) as usize, Relaxed);
        Ok(())
    }

    pub fn page(&self, i: usize) -> *mut u8 {
        self.pages[i].ptr
    }

    /// Show page `i` from the next refresh on.
    pub fn flip(&mut self, i: usize) -> Result<(), String> {
        self.wait()?;
        let mut p = PageFlip { crtc: self.crtc, fb: self.pages[i].fb, flags: PAGE_FLIP_EVENT, ..Default::default() };
        call(self.fd, 0xb0, &mut p)?;
        self.pending = true;
        Ok(())
    }

    /// Until the last flip has happened, when the other page is free to draw into.
    pub fn wait(&mut self) -> Result<(), String> {
        if !self.pending {
            return Ok(());
        }
        self.pending = false;
        let mut p = PollFd { fd: self.fd, events: POLLIN, revents: 0 };
        let mut events = [0u64; 32];
        // SAFETY: one descriptor; then a read of the event it reported into a buffer of our own.
        unsafe {
            if poll(&mut p, 1, FLIP_TIMEOUT_MS) != 1 {
                return Err("a page flip did not complete".into());
            }
            if read(self.fd, events.as_mut_ptr() as *mut c_void, 256) <= 0 {
                return Err(format!("reading the flip event: {}", std::io::Error::last_os_error()));
            }
        }
        Ok(())
    }

    /// Run `f` with the display given back to the kernel: it refuses the console's own calls
    /// (panel on/off) while somebody else is master.
    pub fn released<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let _ = self.wait();
        // SAFETY: no arguments.
        unsafe { ioctl(self.fd, DROP_MASTER) };
        let r = f();
        unsafe { ioctl(self.fd, SET_MASTER) };
        r
    }
}

impl Drop for Flipper {
    fn drop(&mut self) {
        let _ = self.wait();
        for p in &self.pages {
            // SAFETY: mapped in `setup`, unmapped once.
            unsafe { munmap(p.ptr as *mut c_void, p.size) };
        }
        if CONSOLE.load(Relaxed) != 0 {
            restore();
        } else {
            // SAFETY: our own descriptor; `setup` failed before CONSOLE took it over.
            unsafe { close(self.fd) };
        }
    }
}
