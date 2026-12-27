//! `AtomicU64` / `AtomicI64` on every target.
//!
//! 32-bit PowerPC has no 64-bit atomic instructions, so `std` does not provide
//! these types there. Everything in the client that counts frames or keeps a
//! timestamp in one is off the hot path (per frame, not per pixel), so where the
//! hardware lacks them a mutex stands in with the same API. Elsewhere this is a
//! re-export and costs nothing.

#[cfg(target_has_atomic = "64")]
#[allow(unused_imports)] // whichever is in use
pub use std::sync::atomic::{AtomicI64, AtomicU64};

#[cfg(not(target_has_atomic = "64"))]
pub use shim::{AtomicI64, AtomicU64};

// Also compiled under test so the shim is exercised on hosts that have the real thing.
#[cfg(any(test, not(target_has_atomic = "64")))]
#[allow(dead_code)]
mod shim {
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    macro_rules! shim {
        ($name:ident, $int:ty) => {
            pub struct $name(Mutex<$int>);

            #[allow(dead_code)]
            impl $name {
                pub const fn new(v: $int) -> Self {
                    $name(Mutex::new(v))
                }
                fn g(&self) -> std::sync::MutexGuard<'_, $int> {
                    self.0.lock().unwrap_or_else(|p| p.into_inner())
                }
                pub fn load(&self, _: Ordering) -> $int {
                    *self.g()
                }
                pub fn store(&self, v: $int, _: Ordering) {
                    *self.g() = v;
                }
                pub fn swap(&self, v: $int, _: Ordering) -> $int {
                    std::mem::replace(&mut *self.g(), v)
                }
                pub fn fetch_add(&self, v: $int, _: Ordering) -> $int {
                    let mut g = self.g();
                    let old = *g;
                    *g = old.wrapping_add(v);
                    old
                }
                pub fn fetch_sub(&self, v: $int, _: Ordering) -> $int {
                    let mut g = self.g();
                    let old = *g;
                    *g = old.wrapping_sub(v);
                    old
                }
                pub fn fetch_max(&self, v: $int, _: Ordering) -> $int {
                    let mut g = self.g();
                    let old = *g;
                    *g = old.max(v);
                    old
                }
                pub fn fetch_min(&self, v: $int, _: Ordering) -> $int {
                    let mut g = self.g();
                    let old = *g;
                    *g = old.min(v);
                    old
                }
                pub fn compare_exchange(&self, cur: $int, new: $int, _: Ordering, _: Ordering) -> Result<$int, $int> {
                    let mut g = self.g();
                    if *g == cur {
                        *g = new;
                        Ok(cur)
                    } else {
                        Err(*g)
                    }
                }
                pub fn compare_exchange_weak(&self, cur: $int, new: $int, s: Ordering, f: Ordering) -> Result<$int, $int> {
                    self.compare_exchange(cur, new, s, f)
                }
            }
        };
    }

    shim!(AtomicU64, u64);
    shim!(AtomicI64, i64);
}

#[cfg(test)]
mod tests {
    use super::shim::{AtomicI64, AtomicU64};
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn behaves_like_the_std_types() {
        let a = AtomicU64::new(5);
        assert_eq!(a.fetch_add(3, Relaxed), 5);
        assert_eq!(a.swap(1, Relaxed), 8);
        assert_eq!(a.load(Relaxed), 1);
        a.store(10, Relaxed);
        assert_eq!(a.compare_exchange(10, 11, Relaxed, Relaxed), Ok(10));
        assert_eq!(a.compare_exchange(10, 12, Relaxed, Relaxed), Err(11));
        assert_eq!(a.fetch_max(99, Relaxed), 11);
        let i = AtomicI64::new(-3);
        assert_eq!(i.fetch_sub(2, Relaxed), -3);
        assert_eq!(i.load(Relaxed), -5);
    }
}
