//! What this CPU can do, detected at run time.
//!
//! One image has to run on every x86 Mac from the 2006 Core 2 to a 2015 Broadwell,
//! so nothing in the binary may assume more than baseline x86-64 (SSE2). The hot
//! code picks its path by asking the CPU:
//!
//! * the H.264 decoder (edge264) is built three times, baseline / x86-64-v2 /
//!   x86-64-v3, and picks one itself with the same criteria as `level()`;
//! * the YUV->BGRA conversion has an SSE2 path and a scalar fallback
//!   (`decoder::yuv`).
//!
//! `level()` mirrors edge264's own test so the UI can say which decoder path is
//! running without asking the library.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// x86-64 baseline (SSE2), or a non-x86 host.
    Baseline,
    /// popcnt + SSE3 + SSSE3 + SSE4.1 + SSE4.2 (Nehalem, 2008-2009 and later).
    V2,
    /// AVX + AVX2 + BMI1/2 + FMA (Haswell, 2013 and later).
    V3,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Baseline => "baseline",
            Level::V2 => "v2",
            Level::V3 => "v3",
        }
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub fn level() -> Level {
    let v2 = is_x86_feature_detected!("popcnt")
        && is_x86_feature_detected!("sse3")
        && is_x86_feature_detected!("ssse3")
        && is_x86_feature_detected!("sse4.1")
        && is_x86_feature_detected!("sse4.2");
    let v3 = v2
        && is_x86_feature_detected!("avx")
        && is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("fma");
    if v3 {
        Level::V3
    } else if v2 {
        Level::V2
    } else {
        Level::Baseline
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
pub fn level() -> Level {
    Level::Baseline
}

/// The highest SIMD tier, for humans: "AVX2", "AVX", "SSE4.2", "SSSE3", "SSE2", or "-".
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub fn simd_name() -> &'static str {
    if is_x86_feature_detected!("avx2") {
        "AVX2"
    } else if is_x86_feature_detected!("avx") {
        "AVX"
    } else if is_x86_feature_detected!("sse4.2") {
        "SSE4.2"
    } else if is_x86_feature_detected!("sse4.1") {
        "SSE4.1"
    } else if is_x86_feature_detected!("ssse3") {
        "SSSE3"
    } else if is_x86_feature_detected!("sse3") {
        "SSE3"
    } else if is_x86_feature_detected!("sse2") {
        "SSE2"
    } else {
        "none"
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
pub fn simd_name() -> &'static str {
    "-"
}

/// "AVX2, decoder v3" - what the info box and the log say.
pub fn summary() -> String {
    format!("{}, decoder {}", simd_name(), level().name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_ordered_and_named() {
        assert!(Level::Baseline < Level::V2 && Level::V2 < Level::V3);
        assert_eq!(Level::V3.name(), "v3");
        assert!(!summary().is_empty());
    }
}
