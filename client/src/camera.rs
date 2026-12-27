//! This machine's camera for the Mac that shows its picture here (`mrs_common::camera`).
//!
//! H.264 at 640x480: 14% of a core at 800 MHz and 1 Mbit/s for 14 pictures a second. The JPEGs the
//! camera makes by itself cost no CPU, but are 260 KB each: they filled the WiFi, 5 of 15 a second
//! came through and the screen lagged by 140 ms. 1280x720 raw is 36% of a core, and the camera
//! sends only 9.5 of those a second. It runs only while the Mac is connected to the camera port, which is open only while its stream
//! is, to its address and with the token of that stream's handshake.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use mrs_common::camera::{HELLO, PORT_OFFSET, TOKEN_LEN};
use mrs_common::{FLAG_END_OF_STREAM, FLAG_KEYFRAME, FRAME_HEADER_LEN, FRAME_MAGIC};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;

/// Counts streams; a thread of an earlier one sees it move and ends.
static STREAM: AtomicU32 = AtomicU32::new(0);

const WIDTH: usize = 640;
const HEIGHT: usize = 480;
const BITRATE: u32 = 1_000_000;

/// Pictures waiting in the socket are delay. A keyframe or a quarter of a second.
const SEND_BUFFER: i32 = 32 * 1024;

/// Of the last picture this much may still be waiting to be sent or acknowledged (the Mac takes its
/// time to acknowledge the last two packets) when the next one goes out. With more the way to the Mac
/// is full, and pictures are skipped until there is room: what the screen shows shares that way, and on
/// a poor 2.4 GHz link the camera left it 1 of 30 pictures a second.
const WAITING_MAX: usize = 4 * 1024;

/// Nothing went out for this long: the connection is dead.
const STUCK: Duration = Duration::from_secs(10);

/// A stream began with this `cam=` token (or without one), or ended (`None`).
pub fn offer(token: Option<&String>, peer: &str, push_port: u16) {
    let me = STREAM.fetch_add(1, Ordering::SeqCst) + 1;
    let Some(token) = token.filter(|t| t.len() == TOKEN_LEN) else { return };
    let (token, peer) = (token.clone(), peer.to_string());
    let r = std::thread::Builder::new().name("camera".into()).spawn(move || {
        let current = || STREAM.load(Ordering::SeqCst) == me;
        // The previous stream's thread may still hold the port for a moment.
        while current() {
            match TcpListener::bind(("0.0.0.0", push_port + PORT_OFFSET)) {
                Ok(l) => return serve(&l, &token, &peer, &current, &open),
                Err(e) => log::warn!("[MRS 62] camera port: {e}"),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    if let Err(e) = r {
        log::warn!("[MRS 62] camera thread: {e}");
    }
}

/// Waits for the next picture and gives the newest: WIDTH x HEIGHT, YUYV.
trait Camera {
    fn next(&mut self) -> std::io::Result<&[u8]>;
}

type Open<'a> = &'a dyn Fn() -> std::io::Result<Box<dyn Camera>>;

fn serve(l: &TcpListener, token: &str, peer: &str, current: &dyn Fn() -> bool, open: Open) {
    if l.set_nonblocking(true).is_err() {
        return;
    }
    while current() {
        match l.accept() {
            Ok((s, from)) => {
                if from.ip().to_string() != peer {
                    log::warn!("[MRS 62] camera: refused {from}, which is not the Mac on the screen");
                } else if let Err(e) = send(s, token, current, open) {
                    log::info!("[MRS 62] camera off: {e}");
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn header(flags: u8, ts_ms: u32, len: usize) -> [u8; FRAME_HEADER_LEN] {
    let mut h = [0; FRAME_HEADER_LEN];
    h[0] = FRAME_MAGIC;
    h[1] = flags;
    h[2..6].copy_from_slice(&ts_ms.to_be_bytes());
    h[6..].copy_from_slice(&(len as u32).to_be_bytes());
    h
}

fn send(mut s: TcpStream, token: &str, current: &dyn Fn() -> bool, open: Open) -> std::io::Result<()> {
    s.set_nonblocking(false)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    s.set_nodelay(true)?;
    let mut hello = [0; HELLO.len() + TOKEN_LEN];
    s.read_exact(&mut hello)?;
    if hello[..HELLO.len()] != HELLO[..] || hello[HELLO.len()..] != *token.as_bytes() {
        return Err(std::io::Error::other("wrong token"));
    }
    limit_send_buffer(&s);
    let mut cam = match open() {
        Ok(c) => c,
        Err(e) => {
            s.write_all(&header(FLAG_END_OF_STREAM, 0, 0))?;
            return Err(e);
        }
    };
    let mut encoder = H264::new()?;
    let mut flags = FLAG_KEYFRAME;
    log::info!("[MRS 62] camera on");
    let t0 = Instant::now();
    let mut sent = t0;
    while current() {
        let picture = cam.next()?;
        // What the Mac did not take before it hung up counts as waiting for good, and nothing is
        // written then that would fail.
        if gone(&s) {
            return Err(std::io::Error::other("the Mac closed it"));
        }
        if waiting(&s) > WAITING_MAX {
            if sent.elapsed() > STUCK {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            continue;
        }
        let h264 = encoder.encode(picture)?;
        sent = Instant::now();
        let mut record = header(flags, t0.elapsed().as_millis() as u32, h264.len()).to_vec();
        record.extend_from_slice(&h264);
        s.write_all(&record)?;
        flags = 0;
    }
    Err(std::io::Error::other("the stream ended"))
}

/// Two pixels are Y U Y V; H.264 wants the three apart, with half the lines of colour.
fn split(yuyv: &[u8], y: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    let lines = yuyv.chunks_exact(4 * WIDTH).zip(y.chunks_exact_mut(2 * WIDTH));
    for ((two, y), (u, v)) in lines.zip(u.chunks_exact_mut(WIDTH / 2).zip(v.chunks_exact_mut(WIDTH / 2))) {
        let (a, b) = two.split_at(2 * WIDTH);
        let (ya, yb) = y.split_at_mut(WIDTH);
        let luma = ya.chunks_exact_mut(2).zip(yb.chunks_exact_mut(2));
        for ((((a, b), (ya, yb)), u), v) in a.chunks_exact(4).zip(b.chunks_exact(4)).zip(luma).zip(u).zip(v) {
            (ya[0], ya[1], yb[0], yb[1]) = (a[0], a[2], b[0], b[2]);
            *u = (a[1] as u16 + b[1] as u16).div_ceil(2) as u8;
            *v = (a[3] as u16 + b[3] as u16).div_ceil(2) as u8;
        }
    }
}

struct H264 {
    encoder: Encoder,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl H264 {
    fn new() -> std::io::Result<H264> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(Complexity::Low)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(BITRATE))
            .max_frame_rate(FrameRate::from_hz(15.0))
            .intra_frame_period(IntraFramePeriod::from_num_frames(300))
            .skip_frames(false)
            .num_threads(1)
            .vui(VuiConfig::bt601());
        Ok(H264 {
            encoder: Encoder::with_api_config(openh264::OpenH264API::from_source(), config).map_err(std::io::Error::other)?,
            y: vec![0; WIDTH * HEIGHT],
            u: vec![0; WIDTH * HEIGHT / 4],
            v: vec![0; WIDTH * HEIGHT / 4],
        })
    }

    fn encode(&mut self, yuyv: &[u8]) -> std::io::Result<Vec<u8>> {
        split(yuyv, &mut self.y, &mut self.u, &mut self.v);
        let picture = YUVSlices::new((&self.y, &self.u, &self.v), (WIDTH, HEIGHT), (WIDTH, WIDTH / 2, WIDTH / 2));
        Ok(self.encoder.encode(&picture).map_err(std::io::Error::other)?.to_vec())
    }
}

/// The Mac says nothing after its hello, so all there is to read is that it hung up.
fn gone(s: &TcpStream) -> bool {
    let _ = s.set_nonblocking(true);
    let r = s.peek(&mut [0]);
    let _ = s.set_nonblocking(false);
    match r {
        Ok(n) => n == 0,
        Err(e) => e.kind() != std::io::ErrorKind::WouldBlock,
    }
}

/// Bytes written to the socket and not yet acknowledged.
fn waiting(s: &TcpStream) -> usize {
    let mut n = 0i32;
    #[cfg(target_os = "netbsd")]
    {
        use std::os::fd::AsRawFd;
        const FIONWRITE: std::ffi::c_ulong = 0x4004_6679;
        // SAFETY: FIONWRITE fills a live int.
        unsafe { crate::display::fb::libc_ioctl(s.as_raw_fd(), FIONWRITE, &mut n as *mut i32) };
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn getsockopt(fd: i32, level: i32, name: i32, val: *mut i32, len: *mut u32) -> i32;
        }
        let mut len = 4;
        // SAFETY: SOL_SOCKET, SO_NWRITE, a live int and its size.
        unsafe { getsockopt(s.as_raw_fd(), 0xffff, 0x1024, &mut n, &mut len) };
    }
    #[cfg(not(any(target_os = "netbsd", target_os = "macos")))]
    let _ = (s, &mut n);
    n.max(0) as usize
}

fn limit_send_buffer(s: &TcpStream) {
    #[cfg(any(target_os = "netbsd", target_os = "macos"))]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn setsockopt(fd: i32, level: i32, name: i32, val: *const i32, len: u32) -> i32;
        }
        // SAFETY: SOL_SOCKET, SO_SNDBUF and a live int.
        unsafe { setsockopt(s.as_raw_fd(), 0xffff, 0x1001, &SEND_BUFFER, 4) };
    }
    #[cfg(not(any(target_os = "netbsd", target_os = "macos")))]
    let _ = (s, SEND_BUFFER);
}

/// `MRS_CAM_FILE`: a raw picture, 15 times a second, so the path to the Mac can be tested without a
/// camera.
#[cfg(not(target_os = "netbsd"))]
fn open() -> std::io::Result<Box<dyn Camera>> {
    let p = std::env::var("MRS_CAM_FILE").map_err(|_| std::io::Error::other("no camera"))?;
    Ok(Box::new(Still(std::fs::read(p)?)))
}

#[cfg(not(target_os = "netbsd"))]
struct Still(Vec<u8>);

#[cfg(not(target_os = "netbsd"))]
impl Camera for Still {
    fn next(&mut self) -> std::io::Result<&[u8]> {
        std::thread::sleep(Duration::from_millis(66));
        Ok(&self.0)
    }
}

#[cfg(target_os = "netbsd")]
fn open() -> std::io::Result<Box<dyn Camera>> {
    Ok(Box::new(v4l2::Device::open("/dev/video0")?))
}

/// video(4) through <sys/videoio.h>.
#[cfg(target_os = "netbsd")]
mod v4l2 {
    use std::ffi::{c_int, c_ulong, c_void};
    use std::io::{Error, Result};
    use std::mem::{size_of, zeroed};
    use std::os::fd::AsRawFd;

    /// Union members are as aligned as a pointer (`struct v4l2_window` has some).
    #[repr(C)]
    struct Format {
        kind: u32,
        _align: [c_ulong; 0],
        /// width, height, pixelformat, field, ...
        pix: [u32; 50],
    }
    #[repr(C)]
    struct StreamParm {
        kind: u32,
        /// capability, capturemode, timeperframe (numerator, denominator), ...
        capture: [u32; 50],
    }
    #[repr(C)]
    struct RequestBuffers {
        count: u32,
        kind: u32,
        memory: u32,
        reserved: [u32; 2],
    }
    #[repr(C)]
    struct Timeval {
        sec: i64,
        usec: c_int,
    }
    #[repr(C)]
    struct Buffer {
        index: u32,
        kind: u32,
        bytesused: u32,
        flags: u32,
        field: u32,
        timestamp: Timeval,
        timecode: [u32; 4],
        sequence: u32,
        memory: u32,
        offset: c_ulong,
        length: u32,
        reserved: [u32; 2],
    }
    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<Format>() == 208 && size_of::<StreamParm>() == 204 && size_of::<Buffer>() == 88);
    #[cfg(target_arch = "x86")]
    const _: () = assert!(size_of::<Format>() == 204 && size_of::<StreamParm>() == 204 && size_of::<Buffer>() == 72);

    extern "C" {
        fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
        fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> c_int;
        fn poll(fds: *mut PollFd, n: u32, timeout: c_int) -> c_int;
    }

    const CAPTURE: u32 = 1; // V4L2_BUF_TYPE_VIDEO_CAPTURE
    const MMAP: u32 = 1; // V4L2_MEMORY_MMAP
    const YUYV: u32 = u32::from_le_bytes(*b"YUYV");
    const IOW: c_ulong = 0x8000_0000;
    const IOWR: c_ulong = 0xc000_0000;
    const fn req<T>(dir: c_ulong, n: c_ulong) -> c_ulong {
        dir | (size_of::<T>() as c_ulong) << 16 | (b'V' as c_ulong) << 8 | n
    }

    fn call<T>(name: &str, fd: c_int, dir: c_ulong, n: c_ulong, v: &mut T) -> Result<()> {
        // SAFETY: the request number carries the size of the structure it is given.
        if unsafe { ioctl(fd, req::<T>(dir, n), v as *mut T) } < 0 {
            return Err(failed(name));
        }
        Ok(())
    }

    fn failed(what: &str) -> Error {
        Error::other(format!("{what}: {}", Error::last_os_error()))
    }

    pub struct Device {
        file: std::fs::File,
        maps: Vec<(*mut c_void, usize)>,
        /// The buffer the last picture was handed out from.
        held: Option<u32>,
    }

    impl Device {
        pub fn open(path: &str) -> Result<Device> {
            let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
            let fd = file.as_raw_fd();
            // SAFETY: plain integers, all of them valid as zero.
            let mut f: Format = unsafe { zeroed() };
            f.kind = CAPTURE;
            let want = [super::WIDTH as u32, super::HEIGHT as u32, YUYV];
            f.pix[..3].copy_from_slice(&want);
            call("S_FMT", fd, IOWR, 5, &mut f)?;
            if f.pix[..3] != want {
                return Err(Error::other("the camera has no 640x480 YUYV"));
            }
            let mut p: StreamParm = unsafe { zeroed() };
            p.kind = CAPTURE;
            p.capture[2..4].copy_from_slice(&[1, 15]);
            let _ = call("S_PARM", fd, IOWR, 22, &mut p);
            let mut r: RequestBuffers = unsafe { zeroed() };
            (r.count, r.kind, r.memory) = (4, CAPTURE, MMAP);
            call("REQBUFS", fd, IOWR, 8, &mut r)?;
            let mut d = Device { file, maps: Vec::new(), held: None };
            for i in 0..r.count {
                let mut b = Self::buffer(i);
                call("QUERYBUF", fd, IOWR, 9, &mut b)?;
                // The kernel's field is 32 bits in a union with a pointer; above them is leftover.
                let offset = b.offset as u32 as i64;
                // SAFETY: a new read-only shared mapping of what the driver described.
                let m = unsafe { mmap(std::ptr::null_mut(), b.length as usize, 1, 1, fd, offset) };
                if m as isize == -1 {
                    return Err(failed("mmap"));
                }
                d.maps.push((m, b.length as usize));
                d.give_back(i)?;
            }
            call("STREAMON", fd, IOW, 18, &mut (CAPTURE as c_int))?;
            Ok(d)
        }

        fn buffer(index: u32) -> Buffer {
            // SAFETY: plain integers.
            let mut b: Buffer = unsafe { zeroed() };
            (b.index, b.kind, b.memory) = (index, CAPTURE, MMAP);
            b
        }

        fn give_back(&self, i: u32) -> Result<()> {
            call("QBUF", self.file.as_raw_fd(), IOWR, 15, &mut Self::buffer(i))
        }

        fn ready(&self, timeout_ms: c_int) -> bool {
            let mut p = PollFd { fd: self.file.as_raw_fd(), events: 1, revents: 0 };
            // SAFETY: one descriptor.
            unsafe { poll(&mut p, 1, timeout_ms) == 1 }
        }
    }

    impl super::Camera for Device {
        fn next(&mut self) -> Result<&[u8]> {
            if let Some(i) = self.held.take() {
                self.give_back(i)?;
            }
            const SIZE: usize = super::WIDTH * super::HEIGHT * 2;
            let at = loop {
                if !self.ready(5000) {
                    return Err(Error::other("the camera stopped sending pictures"));
                }
                let mut b = Self::buffer(0);
                call("DQBUF", self.file.as_raw_fd(), IOWR, 17, &mut b)?;
                let &(m, size) = self.maps.get(b.index as usize).ok_or_else(|| Error::other("bad buffer"))?;
                // Cut short, or another one is waiting already and this one is old.
                if (b.bytesused as usize) < SIZE || size < SIZE || self.ready(0) {
                    self.give_back(b.index)?;
                    continue;
                }
                self.held = Some(b.index);
                break m;
            };
            // SAFETY: mapped in `open`, checked to be long enough; `held` keeps it ours until the
            // next call.
            Ok(unsafe { std::slice::from_raw_parts(at as *const u8, SIZE) })
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            let _ = call("STREAMOFF", self.file.as_raw_fd(), IOW, 19, &mut (CAPTURE as c_int));
            for &(m, n) in &self.maps {
                // SAFETY: mapped once in `open`.
                unsafe { munmap(m, n) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct Fake(Vec<u8>, &'static AtomicBool);
    impl Camera for Fake {
        fn next(&mut self) -> std::io::Result<&[u8]> {
            std::thread::sleep(Duration::from_millis(2));
            let n = self.0[0].wrapping_add(16);
            self.0.fill(n);
            Ok(&self.0)
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            self.1.store(false, Ordering::SeqCst);
        }
    }

    #[test]
    fn only_the_mac_on_the_screen_gets_the_camera_and_only_while_it_asks() {
        static ON: AtomicBool = AtomicBool::new(false);
        static STREAMING: AtomicBool = AtomicBool::new(true);
        let token = "0123456789abcdef0123456789abcdef";
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            serve(&l, token, "127.0.0.1", &|| STREAMING.load(Ordering::SeqCst), &|| {
                ON.store(true, Ordering::SeqCst);
                Ok(Box::new(Fake(vec![7; WIDTH * HEIGHT * 2], &ON)))
            })
        });
        let dial = |hello: String| {
            let mut s = TcpStream::connect(at).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            s.write_all(hello.as_bytes()).unwrap();
            s
        };
        let read = |s: &mut TcpStream| -> std::io::Result<Vec<u8>> {
            let mut h = [0; FRAME_HEADER_LEN];
            s.read_exact(&mut h)?;
            assert_eq!(h[0], FRAME_MAGIC);
            let mut p = vec![0; u32::from_be_bytes(h[6..].try_into().unwrap()) as usize];
            s.read_exact(&mut p)?;
            p.push(h[1]);
            Ok(p)
        };
        let off = || (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !ON.load(Ordering::SeqCst)
        });

        assert!(read(&mut dial(format!("MRSC{}", "f".repeat(32)))).is_err(), "wrong token");
        assert!(!ON.load(Ordering::SeqCst), "and the camera stayed off");
        let mut s = dial(format!("MRSC{token}"));
        let (a, b) = (read(&mut s).unwrap(), read(&mut s).unwrap());
        assert_eq!((a.last(), b.last()), (Some(&FLAG_KEYFRAME), Some(&0)));
        assert!(a.starts_with(&[0, 0, 0, 1, 0x67]), "begins with what a decoder needs: {:?}", &a[..6]);
        assert!(ON.load(Ordering::SeqCst));
        drop(s);
        assert!(off(), "hanging up turns it off");
        let mut s = dial(format!("MRSC{token}"));
        read(&mut s).unwrap();
        STREAMING.store(false, Ordering::SeqCst);
        while read(&mut s).is_ok() {}
        assert!(off(), "and so does the end of the stream");
        t.join().unwrap();
    }

    #[test]
    #[cfg(any(target_os = "netbsd", target_os = "macos"))]
    fn what_the_other_side_has_not_taken_is_counted() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut b, _) = l.accept().unwrap();
        assert_eq!(waiting(&a), 0);
        a.set_nonblocking(true).unwrap();
        let mut sent = 0;
        while let Ok(n) = a.write(&[0; 4096]) {
            sent += n;
        }
        assert!(waiting(&a) > WAITING_MAX, "{} of {sent}", waiting(&a));
        b.read_exact(&mut vec![0; sent]).unwrap();
        for _ in 0..100 {
            if waiting(&a) == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{} still waiting", waiting(&a));
    }

    #[test]
    fn hanging_up_turns_the_camera_off_with_pictures_still_waiting() {
        static ON: AtomicBool = AtomicBool::new(true);
        let token = "0123456789abcdef0123456789abcdef";
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mac, _) = l.accept().unwrap();
        s.write_all(format!("MRSC{token}").as_bytes()).unwrap();
        // It never reads. Then it stops sending, which leaves what is waiting where it is.
        let t = std::thread::spawn(move || {
            send(mac, token, &|| true, &|| Ok(Box::new(Fake(vec![7; WIDTH * HEIGHT * 2], &ON))))
        });
        std::thread::sleep(Duration::from_millis(500));
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let t0 = Instant::now();
        assert_eq!(t.join().unwrap().unwrap_err().to_string(), "the Mac closed it");
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        assert!(!ON.load(Ordering::SeqCst));
    }

    #[test]
    fn another_address_and_a_machine_without_a_camera() {
        static STREAMING: AtomicBool = AtomicBool::new(true);
        let token = "0123456789abcdef0123456789abcdef";
        for (peer, first) in [("192.0.2.1", None), ("127.0.0.1", Some(FLAG_END_OF_STREAM))] {
            STREAMING.store(true, Ordering::SeqCst);
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap();
            let t = std::thread::spawn(move || {
                serve(&l, token, peer, &|| STREAMING.load(Ordering::SeqCst), &|| Err(std::io::Error::other("no camera")))
            });
            let mut s = TcpStream::connect(at).unwrap();
            let _ = s.write_all(format!("MRSC{token}").as_bytes());
            let mut h = [0; FRAME_HEADER_LEN];
            assert_eq!(s.read_exact(&mut h).ok().map(|_| h[1]), first);
            STREAMING.store(false, Ordering::SeqCst);
            t.join().unwrap();
        }
    }

    #[test]
    fn colours_come_apart() {
        let mut b: Vec<u8> = (0..WIDTH * HEIGHT / 2).flat_map(|_| [10, 20, 30, 40]).collect();
        b[2 * WIDTH + 1] = 23; // U of the first pair on the second line
        let (mut y, mut u, mut v) = (vec![0; WIDTH * HEIGHT], vec![0; WIDTH * HEIGHT / 4], vec![0; WIDTH * HEIGHT / 4]);
        split(&b, &mut y, &mut u, &mut v);
        assert!(y.chunks(2).all(|p| p == [10, 30]));
        assert_eq!(u[0], 22);
        assert!(u[1..].iter().all(|&x| x == 20) && v.iter().all(|&x| x == 40));
    }
}
