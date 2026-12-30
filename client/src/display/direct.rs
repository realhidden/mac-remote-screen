//! A decoder's pictures on a 32-bit framebuffer, for PowerPC without AltiVec: in the overlay of a Rage Pro
//! (client/native/rage.c), and what that does not reach, or without one everything, converted on the way to the
//! framebuffer (client/native/g3.c), only the macroblocks that changed.

use crate::decoder::{avcodec::PicC, beam, Picture};

extern "C" {
    fn mrs_g3_rgb(p: *const PicC, dst: *mut u8, pitch: i32, x0: i32, x1: i32, rows: i32);
    fn mrs_g3_copy(dst: *mut u8, src: *const u8, n: i32);
    fn mrs_g3_planes(p: *const PicC, dst: *mut u8, my: i32, x0: i32, x1: i32);
    static mrs_rage_overlay: [*mut u8; 3];
    static mrs_g3_fb: *mut u8;
    static mrs_rage_fetches: i32;
    fn mrs_rage_fetch(i: i32, p: *const PicC, row: *const u8, rows: i32) -> i32;
    fn mrs_rage_open(w: i32, h: i32, used: i32) -> i32;
    fn mrs_rage_show(i: i32, w: i32, h: i32, on: i32);
    fn mrs_rage_hide();
    fn mrs_rage_close();
}

/// Registers only, for the signal handler. Nothing without a Rage Pro.
pub fn off() {
    unsafe { mrs_rage_close() }
}

/// B, G, R, X where the picture shows through the layer: `OVERLAY_KEY` in main.rs.
const KEY: [u8; 4] = [1, 0, 1, 0];

/// Macroblocks from the left that the overlay shows at most: `MRS_RAGE_MBS`.
const RAGE_MBS: usize = 48;

pub struct Direct {
    pub w: usize,
    h: usize,
    /// The picture (stream, seq) in the framebuffer. Streams are never 0.
    on: (u64, u32),
    /// What lies over it: whole rows from the top, as given.
    layer: Vec<u8>,
    /// A row of macroblocks, for those the layer reaches into. u64 for its alignment.
    row: Vec<u64>,
    /// Macroblocks from the left that the overlay shows, over `KEY`. 0: there is none.
    left: usize,
    /// The slot for the next picture; the other one is on the screen.
    slot: usize,
    /// The overlay is on.
    video: bool,
}

impl Direct {
    /// `used`: bytes of video memory up to the end of the framebuffer. The screen may get narrower: `w`.
    pub fn new(w: usize, h: usize, used: usize) -> Direct {
        // SAFETY: probes the card, and returns 0 with nothing changed if it is another one.
        let wide = if std::env::var("MRS_RAGE").is_ok_and(|v| v == "0") { 0 } else { unsafe { mrs_rage_open(w as i32, h as i32, used as i32) } };
        let rage = wide != 0;
        let w = if rage { wide as usize } else { w };
        if rage {
            // SAFETY: set by `mrs_rage_open`.
            beam::set(beam::Beam::new(unsafe { mrs_rage_overlay }));
            fetches();
        }
        let left = if rage { (w / 16).min(RAGE_MBS) } else { 0 };
        crate::decoder::OVERLAY_SIZE.store((w << 16 | h) as u32, std::sync::atomic::Ordering::Relaxed);
        crate::decoder::OVERLAY.store(true, std::sync::atomic::Ordering::Relaxed);
        Direct { w, h, on: (0, 0), layer: Vec::new(), row: vec![0; w.div_ceil(2) * 16], left, slot: 0, video: false }
    }

    pub fn path(&self) -> &'static str {
        if fetches() { "the Rage Pro's overlay, which fetches them" } else if self.left > 0 { "the Rage Pro's overlay" } else { "the framebuffer" }
    }

    /// Something else was drawn there.
    pub fn covered(&mut self) {
        self.on = (0, 0);
        self.layer.clear();
        if std::mem::take(&mut self.video) {
            // SAFETY: registers only.
            unsafe { mrs_rage_hide() };
        }
    }

    /// Into the overlay, after writing there what the decoder has not. Rows written.
    fn overlay(&mut self, p: &Picture, c: &PicC) -> usize {
        let (id, slot, video, left) = ((p.stream, p.seq), self.slot, self.video, self.left);
        let (w, h) = ((left * 16) as i32, self.h as i32);
        let copied = beam::with(|b| {
            if video && b.in_slot(slot ^ 1) == id {
                return None; // it is up already
            }
            let mut rows = 0;
            match b.need(id) {
                beam::Need::Nothing => return None,
                beam::Need::Flip => {}
                beam::Need::Copy(have) => {
                    let changed: Vec<u8> = p.changed_at.chunks_exact(self.w.div_ceil(16)).map(|at| at[..left].iter().any(|&a| a > have) as u8).collect();
                    // SAFETY: `p` keeps the planes, and this waits until the card has them.
                    let fetched = unsafe { mrs_rage_fetch(b.spare() as i32, c, changed.as_ptr(), changed.len() as i32) } != 0;
                    if fetched {
                        rows = changed.iter().filter(|&&c| c != 0).count() * 16;
                    } else {
                        fetches();
                    }
                    for (my, at) in p.changed_at.chunks_exact(self.w.div_ceil(16)).enumerate().filter(|_| !fetched) {
                        rows += 16 * runs(&at[..left], have, |x0, x1| {
                            // SAFETY: the buffers hold whole macroblocks, as the planes do.
                            unsafe { mrs_g3_planes(c, b.mem[b.spare()], my as i32, x0 as i32, x1 as i32) }
                        }) as usize;
                    }
                }
            }
            // SAFETY: registers only.
            unsafe { mrs_rage_show(b.spare() as i32, w, h, video as i32) };
            b.flipped(slot, id);
            Some(rows)
        });
        let Some(Some(rows)) = copied else { return 0 };
        self.slot ^= 1;
        self.video = true;
        rows
    }

    /// Rows written. `fb` is where the first pixel lies.
    pub fn show(&mut self, p: &Picture, layer: Option<(&[u8], usize)>, fb: *mut u8, stride: usize) -> usize {
        if (p.w, p.h) != (self.w, self.h) {
            return 0; // `OVERLAY_SIZE` keeps those away
        }
        // SAFETY: set once, by `mrs_rage_open`: the same memory, mapped for bursts.
        let fb = if unsafe { mrs_g3_fb.is_null() } { fb } else { unsafe { mrs_g3_fb } };
        let have = if self.on.0 == p.stream { self.on.1 } else { 0 };
        let line = self.w * 4;
        let mut redo = 0; // rows whose layer changed
        if let Some((px, rows)) = layer {
            let rows = rows.min(self.h);
            // Up to its last row with something in it.
            let used = px[..rows * line].chunks_exact(line).rposition(|r| r.chunks_exact(4).any(|q| q != KEY)).map_or(0, |y| y + 1);
            redo = used.max(self.layer.len() / line);
            self.layer.clear();
            self.layer.extend_from_slice(&px[..used * line]);
        }
        let c = PicC {
            y: p.y, cb: p.cb, cr: p.cr, sy: p.stride_y as i32, sc: p.stride_c as i32,
            w: p.w as i32, h: p.h as i32, frame: std::ptr::null_mut(),
        };
        let mw = self.w.div_ceil(16);
        let left = self.left;
        let mut written = 0;
        if left > 0 {
            // The layer first: the overlay shows through it where it is `KEY`.
            let below = if self.on.0 == 0 { self.h } else { redo };
            for y in 0..below {
                let row = self.row.as_mut_ptr().cast::<u32>();
                let from = self.layer.get(y * line..(y + 1) * line);
                // SAFETY: `row` holds 16 lines, the framebuffer `h` rows of `stride`.
                unsafe {
                    for i in 0..left * 16 {
                        let q = from.map_or(&KEY[..], |l| &l[i * 4..i * 4 + 4]);
                        row.add(i).write(u32::from_le_bytes([q[0], q[1], q[2], 0]));
                    }
                    mrs_g3_copy(fb.add(y * stride), row.cast(), (left * 64) as i32);
                }
            }
            written += below + self.overlay(p, &c);
        }
        for (my, at) in p.changed_at.chunks_exact(mw).enumerate() {
            if left == mw {
                break;
            }
            let (y0, y1) = (my * 16, (my * 16 + 16).min(self.h));
            if y0 >= y1 {
                break;
            }
            let yy = (y0 << 16 | y1) as i32;
            let under = y0 * line < self.layer.len();
            if under || y0 < redo {
                if y0 >= redo && at[left..].iter().all(|&a| a <= have) {
                    continue;
                }
                let row = self.row.as_mut_ptr().cast::<u8>();
                // SAFETY: `row` holds 16 lines, the planes whole macroblocks, the framebuffer `h` rows of `stride`.
                unsafe {
                    mrs_g3_rgb(&c, row, line as i32, left as i32, mw as i32, yy);
                    for (i, q) in self.layer[(y0 * line).min(self.layer.len())..(y1 * line).min(self.layer.len())].chunks_exact(4).enumerate() {
                        if q != KEY {
                            row.cast::<u32>().add(i).write(u32::from_le_bytes([q[0], q[1], q[2], 0]));
                        }
                    }
                    for y in y0..y1 {
                        mrs_g3_copy(fb.add(y * stride + left * 64), row.add((y - y0) * line + left * 64), (line - left * 64) as i32);
                    }
                }
                written += y1 - y0;
                continue;
            }
            // SAFETY: as above.
            let any = runs(&at[left..], have, |x0, x1| unsafe {
                mrs_g3_rgb(&c, fb.add(y0 * stride), stride as i32, (left + x0) as i32, (left + x1) as i32, yy)
            });
            if any {
                written += y1 - y0;
            }
        }
        self.on = (p.stream, p.seq);
        written
    }
}

/// Whether the card fetches pictures itself; tells the decoder.
fn fetches() -> bool {
    // SAFETY: an int, set by `mrs_rage_open` and cleared by `mrs_rage_fetch`, both on this thread.
    let on = unsafe { mrs_rage_fetches } != 0;
    beam::FETCHED.store(on, std::sync::atomic::Ordering::Relaxed);
    on
}

/// Each run of macroblocks changed after `have` by itself: every pixel left out saves a write over PCI. Whether there was one.
fn runs(at: &[u32], have: u32, mut f: impl FnMut(usize, usize)) -> bool {
    let mut x = 0;
    while let Some(x0) = at[x..].iter().position(|&a| a > have).map(|i| i + x) {
        x = at[x0..].iter().position(|&a| a <= have).map_or(at.len(), |i| i + x0);
        f(x0, x);
    }
    x > 0
}
