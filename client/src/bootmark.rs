//! Boot timing marks: a label written to `hw.mrs.mark`, which the kernel records in its boot
//! trace with the CPU's TSC (it counts from power-on), next to the loader's, the kernel's and
//! the drivers' marks. `sysctl -n hw.mrs.boottrace` reads the whole timeline back. The kernel
//! keeps the first occurrence of each label only, so marking an event that repeats is
//! harmless. Machines without the trace (non-x86) have no such node and the write simply fails.

#[cfg(target_os = "netbsd")]
pub fn mark(label: &str) {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_void};
    extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> c_int;
    }
    let (Ok(name), Ok(val)) = (CString::new("hw.mrs.mark"), CString::new(label)) else {
        return;
    };
    let bytes = val.as_bytes_with_nul();
    // SAFETY: both pointers are valid NUL-terminated strings for the duration of the call; no
    // old value is asked for.
    unsafe {
        sysctlbyname(name.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), bytes.as_ptr().cast(), bytes.len());
    }
}

#[cfg(not(target_os = "netbsd"))]
pub fn mark(_label: &str) {}
