//! Framebuffer throughput benchmark.
//!
//! Isolate where the ~34.6ms per frame actually goes. mrsd's presenter is a
//! straight blit - the stream is natively sized and matches the framebuffer, so
//! there is no scaling and no per-pixel work - yet 4.2MB was taking 34.6ms, which
//! is 121MB/s, roughly two orders of magnitude off a normal memcpy. Either the
//! mapping is uncached/write-combining badly, or something else is going on, and
//! that is not a question to answer by reading code.
//!
//! So: same 4.2MB, five destinations, timed the same way. If RAM->RAM runs at
//! GB/s and every framebuffer case converges on ~120MB/s, the destination path
//! is the limit and no amount of codec work will help. If a contiguous framebuffer
//! memcpy is dramatically faster than the row-by-row copies mrsd does, then the
//! copy path itself is worth looking at.
//!
//! Run on the appliance:  ./fbbench [iterations]

use std::time::Instant;

// Declared directly rather than pulling in the libc crate, matching what
// client/src/display/fb.rs does. A benchmark should not add a dependency to the
// thing it is measuring.
unsafe extern "C" {
    fn open(path: *const i8, flags: i32, ...) -> i32;
    fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
    fn mmap(
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
}

const O_RDWR: i32 = 2;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;

const WSDISPLAYIO_SMODE: std::ffi::c_ulong = 0x8004_574c;
const WSDISPLAYIO_GET_FBINFO: std::ffi::c_ulong = 0xc048_5768;
const MODE_DUMBFB: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct FbInfo {
    fb_size: u64,
    fb_offset: u64,
    width: u32,
    height: u32,
    stride: u32,
    bits_per_pixel: u32,
    pixel_type: u32,
    red_offset: u32,
    red_size: u32,
    green_offset: u32,
    green_size: u32,
    blue_offset: u32,
    blue_size: u32,
    alpha_offset: u32,
    alpha_size: u32,
    flags: u32,
}

fn main() {
    let iters: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);

    let path = std::ffi::CString::new("/dev/ttyE0").unwrap();
    let fd = unsafe { open(path.as_ptr(), O_RDWR) };
    if fd < 0 {
        eprintln!("cannot open /dev/ttyE0: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    // Dumb framebuffer mode: the same mode the real client switches into.
    let mode = MODE_DUMBFB;
    if unsafe { ioctl(fd, WSDISPLAYIO_SMODE, &mode) } < 0 {
        eprintln!("SMODE failed: {}", std::io::Error::last_os_error());
    }

    let mut info = FbInfo::default();
    if unsafe { ioctl(fd, WSDISPLAYIO_GET_FBINFO, &mut info) } < 0 {
        eprintln!("GET_FBINFO failed: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    println!(
        "framebuffer {}x{}x{} stride={} size={} offset={}",
        info.width, info.height, info.bits_per_pixel, info.stride, info.fb_size, info.fb_offset
    );

    let fb_bytes = info.fb_size as usize;
    let ptr: *mut u8 = unsafe {
        mmap(
            std::ptr::null_mut(),
            fb_bytes,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            // Map at the framebuffer's offset, so the mapping is exactly
            // fb_size bytes of framebuffer (see display/fb.rs).
            info.fb_offset as i64,
        )
    };
    if ptr as isize == -1 {
        eprintln!("mmap failed: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    let fb = ptr as *mut u8;

    let w = info.width as usize;
    let h = info.height as usize;
    let stride = info.stride as usize;
    let row_bytes = w * 4;
    let frame_bytes = row_bytes * h;

    // A RAM-side source and a RAM-side previous frame, so the dirty-tile case
    // can be measured honestly rather than assumed.
    let src: Vec<u8> = (0..frame_bytes).map(|i| (i % 251) as u8).collect();
    let mut ram_dst = vec![0u8; frame_bytes];
    let mut prev = vec![0u8; frame_bytes];

    println!("\n{} iterations x {:.2} MB\n", iters, frame_bytes as f64 / 1e6);

    // 1. RAM -> RAM. The control: this is what "fast" looks like.
    let t = Instant::now();
    for _ in 0..iters {
        ram_dst.copy_from_slice(&src);
    }
    report("1. RAM -> RAM memcpy", t.elapsed(), frame_bytes, iters);

    // 2. memset the framebuffer.
    let t = Instant::now();
    for _ in 0..iters {
        unsafe { std::ptr::write_bytes(fb, 0, frame_bytes) };
    }
    report("2. memset -> framebuffer", t.elapsed(), frame_bytes, iters);

    // 3. One contiguous memcpy into the framebuffer.
    let t = Instant::now();
    for _ in 0..iters {
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), fb, frame_bytes) };
    }
    report("3. contiguous memcpy -> framebuffer", t.elapsed(), frame_bytes, iters);

    // 4. What mrsd actually does today: row by row, honouring the stride.
    let t = Instant::now();
    for _ in 0..iters {
        for y in 0..h {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(y * row_bytes),
                    fb.add(y * stride),
                    row_bytes,
                );
            }
        }
    }
    report("4. row copies -> framebuffer (current)", t.elapsed(), frame_bytes, iters);

    // 5. Dirty tiles: compare against the previous frame in cached RAM and only
    // write what changed. This is the one that matters, because a desktop
    // mostly does not change. Half the screen is dirtied here so the number is
    // not flattered by an all-static frame.
    for tile_y in (0..h).step_by(32).take(h / 64) {
        let y0 = tile_y * 32;
        for y in y0..(y0 + 32).min(h) {
            let o = y * row_bytes;
            prev[o..o + row_bytes].copy_from_slice(&src[o..o + row_bytes]);
        }
    }
    let t = Instant::now();
    let mut written = 0usize;
    for _ in 0..iters {
        // A quarter of the tiles change each pass.
        for ty in (0..h).step_by(32) {
            let y0 = ty * 32;
            let y1 = (y0 + 32).min(h);
            let changes = (ty / 32) % 4 == 0;
            for y in y0..y1 {
                let o = y * row_bytes;
                if changes || prev[o..o + row_bytes] != src[o..o + row_bytes] {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src.as_ptr().add(o),
                            fb.add(y * stride),
                            row_bytes,
                        );
                    }
                    written += row_bytes;
                }
            }
        }
    }
    let el = t.elapsed();
    report("5. dirty tiles (25% changed)", el, written / iters, iters);

    println!("\nIf 1 is orders of magnitude faster than 2-4, the framebuffer mapping");
    println!("is the limit. If 3 beats 4, the copy path is the limit. 5 is the shape");
    println!("of the fix: it avoids the expensive destination entirely.");
}

fn report(label: &str, el: std::time::Duration, bytes: usize, iters: usize) {
    let total_ms = el.as_secs_f64() * 1000.0;
    let per = total_ms / iters as f64;
    let mbps = (bytes * iters) as f64 / el.as_secs_f64() / 1e6;
    println!("{label:<38} {per:>8.2} ms/iter  {mbps:>9.0} MB/s");
}
