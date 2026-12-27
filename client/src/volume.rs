//! How loud the Mac's sound plays here: twenty steps and a mute, applied to the samples and
//! remembered on the disk. The Mac's own volume does not reach what it sends, and the codecs'
//! mixers differ, so it is done in software.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::Relaxed};

pub const MAX: usize = 20;
const FILE: &str = "/etc/mrs-volume";

static LEVEL: AtomicUsize = AtomicUsize::new(MAX);
static MUTED: AtomicBool = AtomicBool::new(false);
/// The gain the last samples left with, in 1/65536.
static GAIN: AtomicI32 = AtomicI32::new(0);

/// Load the saved level (once, at start). Always starts unmuted.
pub fn load() {
    if let Some(l) = std::fs::read_to_string(FILE).ok().and_then(|s| parse(&s)) {
        LEVEL.store(l, Relaxed);
    }
}

/// "35%"; a bare number is from when there were ten steps.
fn parse(s: &str) -> Option<usize> {
    let s = s.trim();
    let percent = match s.strip_suffix('%') {
        Some(p) => p.parse::<usize>().ok()?,
        None => s.parse::<usize>().ok()?.min(10) * 10,
    };
    Some(percent.min(100) * MAX / 100)
}

/// One step (+1 louder, -1 quieter), which also unmutes; 0 mutes or unmutes.
pub fn step(dir: i32) {
    if dir == 0 {
        MUTED.fetch_xor(true, Relaxed);
    } else {
        MUTED.store(false, Relaxed);
        let was = LEVEL.load(Relaxed);
        let l = (was as i32 + dir).clamp(0, MAX as i32) as usize;
        LEVEL.store(l, Relaxed);
        if l != was {
            let _ = std::fs::write(FILE, format!("{}%\n", l * 100 / MAX));
        }
    }
    log::info!("[MRS 62] volume {}", label());
}

/// "70%", or "muted".
pub fn label() -> String {
    if MUTED.load(Relaxed) { "muted".into() } else { format!("{}%", LEVEL.load(Relaxed) * 100 / MAX) }
}

/// 0 to 1, for a bar; 0 when muted.
pub fn share() -> f64 {
    if MUTED.load(Relaxed) { 0.0 } else { LEVEL.load(Relaxed) as f64 / MAX as f64 }
}

/// Scale interleaved stereo s16le samples to the current volume.
pub fn apply(pcm: &mut [u8]) {
    let to = gain(if MUTED.load(Relaxed) { 0 } else { LEVEL.load(Relaxed) });
    scale(pcm, GAIN.swap(to, Relaxed), to);
}

/// Every step is the same 2.5 dB, which is heard as the same difference; the lowest is silence.
fn gain(level: usize) -> i32 {
    if level == 0 { 0 } else { (65536.0 * 10f64.powf((level as f64 - MAX as f64) * 2.5 / 20.0)) as i32 }
}

/// From one gain to the other over the length of `pcm`, so that a step does not click.
fn scale(pcm: &mut [u8], from: i32, to: i32) {
    if from == 65536 && to == 65536 {
        return;
    }
    let n = (pcm.len() / 4).max(1) as i64;
    for (i, frame) in pcm.chunks_mut(4).enumerate() {
        let g = from as i64 + (to - from) as i64 * (i as i64 + 1).min(n) / n;
        for s in frame.chunks_exact_mut(2) {
            let v = i16::from_le_bytes([s[0], s[1]]) as i64;
            s.copy_from_slice(&(((v * g) >> 16) as i16).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scaled(samples: &[i16], from: i32, to: i32) -> Vec<i16> {
        let mut b: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        scale(&mut b, from, to);
        b.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect()
    }

    #[test]
    fn full_volume_changes_nothing_and_none_is_silent() {
        let s = [i16::MIN, -1000, 1000, i16::MAX];
        assert_eq!(gain(MAX), 65536);
        assert_eq!(scaled(&s, gain(MAX), gain(MAX)), s);
        assert_eq!(scaled(&s, 0, 0), [0; 4]);
    }

    #[test]
    fn steps_are_even_and_a_change_is_a_ramp() {
        for l in 2..=MAX {
            let ratio = gain(l) as f64 / gain(l - 1) as f64;
            assert!((ratio - 1.3335).abs() < 0.01, "step {l}: {ratio}");
        }
        assert_eq!(scaled(&[1000; 8], 0, 65536), [250, 250, 500, 500, 750, 750, 1000, 1000]);
    }

    #[test]
    fn reads_the_saved_level_old_and_new() {
        assert_eq!(parse("35%\n"), Some(7));
        assert_eq!(parse("7\n"), Some(14)); // was 70%
        assert_eq!(parse("400%"), Some(MAX));
        assert_eq!(parse("x"), None);
    }
}
