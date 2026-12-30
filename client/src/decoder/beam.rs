//! Decoding straight into video memory. Of three overlay buffers one is on the panel, one may be
//! waiting for the refresh, and the third is always free: the decoder writes each changed macroblock
//! there as it finishes it, and showing the picture is only a flip. Whatever did not get there this
//! way is copied when it is shown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// A picture: (stream, seq). Streams are never 0.
type Id = (u64, u32);

pub struct Beam {
    pub mem: [*mut u8; 3],
    holds: [Id; 3],
    /// What the card's two slots show; `spare` is the third.
    slots: [usize; 2],
    spare: usize,
    /// A picture in `spare` nobody has shown yet.
    waiting: bool,
    writing: bool,
}

// SAFETY: video memory, mapped for as long as the program runs.
unsafe impl Send for Beam {}

/// What it takes to show a picture.
#[derive(Debug, PartialEq)]
pub enum Need {
    /// Copy what changed since this one into the spare buffer first (0: all of it).
    Copy(u32),
    Flip,
    /// A later one is there already.
    Nothing,
}

impl Beam {
    pub fn new(mem: [*mut u8; 3]) -> Beam {
        Beam { mem, holds: [(0, 0); 3], slots: [0, 1], spare: 2, waiting: false, writing: false }
    }

    pub fn spare(&self) -> usize {
        self.spare
    }

    pub fn in_slot(&self, slot: usize) -> Id {
        self.holds[self.slots[slot]]
    }

    fn take(&mut self, stream: u64) -> u32 {
        // Half written it holds nothing.
        let (s, seq) = std::mem::replace(&mut self.holds[self.spare], (0, 0));
        self.waiting = false;
        if s == stream { seq } else { 0 }
    }

    pub fn need(&mut self, id: Id) -> Need {
        let (s, seq) = self.holds[self.spare];
        if (s, seq) == id {
            Need::Flip
        } else if s == id.0 && seq > id.1 {
            Need::Nothing
        } else {
            Need::Copy(self.take(id.0))
        }
    }

    /// The spare buffer holds `id` and went into `slot`, whose old buffer is off the panel.
    pub fn flipped(&mut self, slot: usize, id: Id) {
        self.holds[self.spare] = id;
        std::mem::swap(&mut self.slots[slot], &mut self.spare);
        self.waiting = false;
        CHANGED.notify_all();
    }
}

/// The card fetches finished pictures itself (rage.c): the decoder writes nothing.
pub static FETCHED: AtomicBool = AtomicBool::new(false);

static BEAM: Mutex<Option<Beam>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

fn lock() -> MutexGuard<'static, Option<Beam>> {
    BEAM.lock().unwrap_or_else(|p| p.into_inner())
}

#[allow(dead_code)] // the display, which the library lacks
pub fn set(b: Beam) {
    *lock() = Some(b);
}

/// For the display, while the decoder does not write.
#[allow(dead_code)]
pub fn with<T>(f: impl FnOnce(&mut Beam) -> T) -> Option<T> {
    let writing = |b: &mut Option<Beam>| b.as_ref().is_some_and(|b| b.writing);
    let (mut g, _) = CHANGED.wait_timeout_while(lock(), Duration::from_millis(500), writing).unwrap_or_else(|p| p.into_inner());
    g.as_mut().map(f)
}

/// The decoder starts on a picture of `stream`: where to write it and the picture that is there.
/// Gives the display a moment to show the one before; if it does not, that one is dropped.
pub fn begin(stream: u64) -> Option<(*mut u8, u32)> {
    if FETCHED.load(Ordering::Relaxed) {
        return None;
    }
    let waiting = |b: &mut Option<Beam>| b.as_ref().is_some_and(|b| b.waiting);
    let (mut g, _) = CHANGED.wait_timeout_while(lock(), Duration::from_millis(10), waiting).unwrap_or_else(|p| p.into_inner());
    let b = g.as_mut()?;
    let have = b.take(stream);
    b.writing = true;
    Some((b.mem[b.spare], have))
}

/// It is done, and `id` is there whole if given.
pub fn end(id: Option<Id>) {
    if let Some(b) = lock().as_mut() {
        b.writing = false;
        if let Some(id) = id {
            b.holds[b.spare] = id;
            b.waiting = true;
        }
    }
    CHANGED.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoder_never_writes_what_the_panel_shows() {
        let m = |i: usize| i as *mut u8;
        set(Beam::new([m(1), m(2), m(3)]));
        let (mut on, mut before) = (m(0), m(0));
        for seq in 1..20u32 {
            let (p, have) = begin(7).unwrap();
            assert!(p != on && p != before, "written while it may be on the panel");
            assert_eq!(have, seq.saturating_sub(3), "each buffer is three pictures old");
            end(Some((7, seq)));
            let slot = seq as usize & 1;
            with(|b| {
                assert_eq!(b.need((7, seq)), Need::Flip);
                b.flipped(slot, (7, seq));
                assert_eq!(b.in_slot(slot), (7, seq));
            });
            (before, on) = (on, p);
        }
        // Not written, or only partly: copied, all of it once the buffer is spoilt.
        begin(7).unwrap();
        end(None);
        with(|b| {
            assert_eq!(b.need((7, 20)), Need::Copy(0));
            b.flipped(0, (7, 20));
            assert_eq!(b.need((7, 21)), Need::Copy(18));
            b.flipped(1, (7, 21));
            assert_eq!(b.need((8, 1)), Need::Copy(0), "another stream");
            b.flipped(0, (8, 1));
        });
        // Nobody shows it: the next one takes its place, and it is not shown late.
        begin(8).unwrap();
        end(Some((8, 2)));
        assert!(begin(8).is_some());
        end(Some((8, 3)));
        with(|b| {
            assert_eq!(b.need((8, 2)), Need::Nothing);
            assert_eq!(b.need((8, 3)), Need::Flip);
        });
        *lock() = None;
        assert!(begin(8).is_none());
    }
}
