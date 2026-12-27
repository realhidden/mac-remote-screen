//! The iMac G4's GeForce2 MX in 32 bits, with video in its overlay (client/native/nv.c).

use crate::decoder::{avcodec::PicC, beam, Picture};

extern "C" {
    static mrs_nv_overlay: [*mut u8; 3];
    fn mrs_nv_open(fd: i32, w: i32, h: i32, stride: i32) -> *mut u8;
    fn mrs_nv_off();
    fn mrs_nv_busy(slot: i32) -> i32;
    fn mrs_nv_show(slot: i32, i: i32, w: i32, h: i32);
    fn mrs_nv_hide();
    fn mrs_vmx_uyvy(p: *const PicC, dst: *mut u8, pitch: i32, x0: i32, x1: i32, rows: i32);
}

/// Stores only, for the signal handler. Nothing if the card was never taken over.
pub fn off() {
    unsafe { mrs_nv_off() }
}

pub struct Nv {
    pub page: *mut u8,
    /// The card's slot for the next picture; the other one is on the panel.
    slot: usize,
    /// The video is on the panel.
    pub video: bool,
}

impl Nv {
    pub fn open(fd: i32, w: usize, h: usize, stride: usize) -> Option<Nv> {
        if !crate::decoder::avcodec::altivec() || std::env::var("MRS_NV").is_ok_and(|v| v == "0") {
            return None;
        }
        // SAFETY: probes the card, and returns null with nothing changed if it is another one.
        let page = unsafe { mrs_nv_open(fd, w as i32, h as i32, stride as i32) };
        if page.is_null() {
            return None;
        }
        // SAFETY: set by `mrs_nv_open`.
        beam::set(beam::Beam::new(unsafe { mrs_nv_overlay }));
        Some(Nv { page, slot: 0, video: false })
    }

    /// Swap the picture in at the next refresh, after copying what the decoder has not written itself.
    /// Bytes copied.
    pub fn show(&mut self, p: &Picture) -> usize {
        self.settle();
        let (id, slot, video) = ((p.stream, p.seq), self.slot, self.video);
        let copied = beam::with(|b| {
            if video && b.in_slot(slot ^ 1) == id {
                return None; // it is up already
            }
            let bytes = match b.need(id) {
                beam::Need::Nothing => return None,
                beam::Need::Flip => 0,
                beam::Need::Copy(have) => copy(p, b.mem[b.spare()], have),
            };
            // SAFETY: registers only.
            unsafe { mrs_nv_show(slot as i32, b.spare() as i32, p.w as i32, p.h as i32) };
            b.flipped(slot, id);
            Some(bytes)
        });
        let Some(Some(bytes)) = copied else { return 0 };
        self.slot ^= 1;
        self.video = true;
        bytes
    }

    /// Wait for the refresh that frees the slot: only when pictures come faster than the panel's.
    fn settle(&self) {
        let t0 = std::time::Instant::now();
        // SAFETY: a register read.
        while self.video && unsafe { mrs_nv_busy(self.slot as i32) } != 0 && t0.elapsed().as_millis() < 40 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub fn hide(&mut self) {
        if std::mem::take(&mut self.video) {
            // SAFETY: registers only.
            unsafe { mrs_nv_hide() };
        }
    }
}

/// Write what changed after the picture `have` to `dst`. Bytes written.
fn copy(p: &Picture, dst: *mut u8, have: u32) -> usize {
    let c = PicC {
        y: p.y, cb: p.cb, cr: p.cr, sy: p.stride_y as i32, sc: p.stride_c as i32,
        w: p.w as i32, h: p.h as i32, frame: std::ptr::null_mut(),
    };
    let (mw, pitch) = (p.w.div_ceil(16), p.w.div_ceil(16) * 32);
    let mut bytes = 0;
    for (my, row) in p.changed_at.chunks_exact(mw).enumerate() {
        let Some(x0) = row.iter().position(|&at| at > have) else { continue };
        let x1 = row.iter().rposition(|&at| at > have).unwrap_or(x0) + 1;
        let (y0, y1) = (my * 16, (my * 16 + 16).min(p.h));
        // SAFETY: `fits_overlay` bounds the buffer; the planes are padded to whole macroblocks.
        unsafe { mrs_vmx_uyvy(&c, dst, pitch as i32, x0 as i32, x1 as i32, (y0 << 16 | y1) as i32) };
        bytes += (x1 - x0) * 32 * (y1 - y0);
    }
    bytes
}
