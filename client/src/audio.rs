//! Sound for a clone-mode stream: the Mac's audio out of this machine's speakers, and this
//! machine's microphone back to the Mac.
//!
//! Only on a clone (the extra screen standing in for the machine's own display, like keyboard and
//! pointer): the handshake offers `audio=` / `mic=` and `enable` is called with what was offered.
//! Wire format is `s16le`, 48 kHz (`mrs_common::audio`); stereo to the speakers, raw or `adpcm` as the
//! Mac sees fit, mono from the microphone. The kernel's audio layer converts to whatever the codec really does.
//!
//! Playback never blocks the network reader: `play` appends to a bounded queue (oldest dropped
//! when full, so a stalled device cannot add seconds of latency) and a thread drains it.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use crate::atomic64::AtomicU64;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use mrs_common::audio::{MIC_CHANNELS, RATE, SPEAKER_CHANNELS};

/// Queued playback is capped at this much sound; more than this is dropped from the front.
const PLAY_MAX_MS: usize = 150;
/// A microphone backlog beyond this is stale, and dropped from the front.
const MIC_MAX_MS: usize = 300;
/// One read from the microphone (bytes, mono s16): 20 ms.
const MIC_READ: usize = (RATE as usize / 50) * 2 * MIC_CHANNELS as usize;

static SPEAKER_ON: AtomicBool = AtomicBool::new(false);
static MIC_ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static PLAYED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static CAPTURED: AtomicU64 = AtomicU64::new(0);

/// Sound to be played, a record each.
static PLAY_Q: Mutex<VecDeque<Vec<i16>>> = Mutex::new(VecDeque::new());
static PLAY_CV: Condvar = Condvar::new();
static MIC_Q: Mutex<VecDeque<u8>> = Mutex::new(VecDeque::new());

fn bytes_per_sec(channels: u16) -> usize {
    RATE as usize * 2 * channels as usize
}

/// Turn sound on for a connected clone stream (or off: `enable(false, false)`).
/// Starts the worker threads the first time anything is wanted.
pub fn enable(speaker: bool, mic: bool) {
    SPEAKER_ON.store(speaker, Ordering::Relaxed);
    MIC_ON.store(mic, Ordering::Relaxed);
    if !speaker {
        if let Ok(mut q) = PLAY_Q.lock() {
            q.clear();
        }
    }
    if !mic {
        if let Ok(mut q) = MIC_Q.lock() {
            q.clear();
        }
    }
    if (speaker || mic) && !STARTED.swap(true, Ordering::SeqCst) {
        std::thread::Builder::new().name("audio-play".into()).spawn(play_thread).ok();
        std::thread::Builder::new().name("audio-mic".into()).spawn(mic_thread).ok();
    }
    if speaker || mic {
        PLAY_CV.notify_all();
        log::info!("[MRS 60] audio: speakers {} microphone {}", on_off(speaker), on_off(mic));
    }
}

fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

pub fn speaker_on() -> bool {
    SPEAKER_ON.load(Ordering::Relaxed)
}

pub fn mic_on() -> bool {
    MIC_ON.load(Ordering::Relaxed)
}

/// The payload of `FLAG_SOUND`: muted, the sound need not be sent.
pub fn wanted() -> u8 {
    mrs_common::SOUND_ADPCM | if crate::volume::share() > 0.0 { mrs_common::SOUND_ON } else { 0 }
}

/// Queue sound from the Mac for the speakers: an audio record's flags and payload.
pub fn play(flags: u8, data: &[u8]) {
    if !speaker_on() || data.is_empty() {
        return;
    }
    let pcm = if flags & mrs_common::audio::FLAG_ADPCM != 0 {
        mrs_common::adpcm::decode(data)
    } else {
        data.chunks_exact(4).flat_map(|f| [i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]])]).collect()
    };
    let cap = bytes_per_sec(SPEAKER_CHANNELS) * PLAY_MAX_MS / 1000;
    if let Ok(mut q) = PLAY_Q.lock() {
        q.push_back(pcm);
        while q.iter().map(|r| r.len() * 2).sum::<usize>() > cap {
            let old = q.pop_front().map_or(0, |r| r.len() * 2);
            DROPPED.fetch_add(old as u64, Ordering::Relaxed);
        }
        PLAY_CV.notify_one();
    }
}

/// Microphone sound captured since the last call, ready to send, in records of at most
/// `mrs_common::audio::MAX_PAYLOAD` bytes.
pub fn take_mic() -> Vec<Vec<u8>> {
    if !mic_on() {
        return Vec::new();
    }
    let data: Vec<u8> = match MIC_Q.lock() {
        Ok(mut q) => q.drain(..).collect(),
        Err(_) => return Vec::new(),
    };
    data.chunks(mrs_common::audio::MAX_PAYLOAD & !1).map(|c| c.to_vec()).collect()
}

/// (bytes played, bytes dropped for latency, bytes captured) since start, for the log line.
pub fn stats() -> (u64, u64, u64) {
    (PLAYED.load(Ordering::Relaxed), DROPPED.load(Ordering::Relaxed), CAPTURED.load(Ordering::Relaxed))
}

fn play_thread() {
    let mut sink: Option<Box<dyn Write + Send>> = None;
    loop {
        let mut pcm = {
            let mut q = PLAY_Q.lock().unwrap();
            while q.is_empty() || !speaker_on() {
                if !speaker_on() {
                    sink = None; // release the device while nothing is wanted
                }
                q = PLAY_CV.wait_timeout(q, Duration::from_millis(500)).unwrap().0;
            }
            q.pop_front().unwrap_or_default()
        };
        if sink.is_none() {
            sink = open_sink();
            if sink.is_none() {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        }
        crate::volume::apply(&mut pcm);
        // SAFETY: two bytes a sample, and any byte is valid. In the order of this CPU, as `setup` says.
        let bytes = unsafe { std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2) };
        if let Some(s) = sink.as_mut() {
            if s.write_all(bytes).is_err() {
                sink = None;
            } else {
                PLAYED.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            }
        }
    }
}

fn mic_thread() {
    let mut src: Option<Box<dyn Read + Send>> = None;
    let mut buf = vec![0u8; MIC_READ];
    loop {
        if !mic_on() {
            src = None;
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        if src.is_none() {
            src = open_source();
            if src.is_none() {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        }
        match src.as_mut().unwrap().read(&mut buf) {
            Ok(0) => {
                log::warn!("[MRS 61] microphone read returned 0 bytes");
                src = None;
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::Interrupted => {
                // Nothing captured yet: ask again shortly rather than reopening the device.
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                log::warn!("[MRS 61] microphone read: {e}");
                src = None;
                std::thread::sleep(Duration::from_millis(250));
            }
            Ok(n) => {
                CAPTURED.fetch_add(n as u64, Ordering::Relaxed);
                if let Ok(mut q) = MIC_Q.lock() {
                    q.extend(&buf[..n & !1]);
                    let cap = bytes_per_sec(MIC_CHANNELS) * MIC_MAX_MS / 1000;
                    if q.len() > cap {
                        let excess = (q.len() - cap) & !1;
                        q.drain(..excess);
                    }
                }
            }
        }
    }
}

// ---- devices ---------------------------------------------------------------------------------

/// Where sound goes when there is no audio device: `MRS_AUDIO_FILE` collects the raw PCM (tests);
/// otherwise it is discarded.
#[cfg(not(target_os = "netbsd"))]
fn open_sink() -> Option<Box<dyn Write + Send>> {
    match std::env::var("MRS_AUDIO_FILE") {
        Ok(p) => std::fs::File::create(p).ok().map(|f| Box::new(f) as Box<dyn Write + Send>),
        Err(_) => Some(Box::new(std::io::sink())),
    }
}

#[cfg(not(target_os = "netbsd"))]
fn open_source() -> Option<Box<dyn Read + Send>> {
    // A 440 Hz tone from MRS_MIC_TONE, so the path to the Mac can be tested without a microphone.
    if std::env::var("MRS_MIC_TONE").is_ok() {
        return Some(Box::new(Tone { n: 0 }));
    }
    None
}

#[cfg(not(target_os = "netbsd"))]
struct Tone {
    n: u64,
}

#[cfg(not(target_os = "netbsd"))]
impl Read for Tone {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        // Paced like a real device: 20 ms of samples per 20 ms.
        std::thread::sleep(Duration::from_millis(20));
        for s in out.chunks_exact_mut(2) {
            let v = ((self.n as f64 * 440.0 * std::f64::consts::TAU / RATE as f64).sin() * 8000.0) as i16;
            s.copy_from_slice(&v.to_le_bytes());
            self.n += 1;
        }
        Ok(out.len() & !1)
    }
}

/// Is this mixer control a recording level (false) or its mute (true)? A codec with several inputs
/// has "reclvl", "reclvl2" and so on.
#[cfg(any(target_os = "netbsd", test))]
fn record_control(name: &str) -> Option<bool> {
    let (level, mute) = name.strip_suffix(".mute").map_or((name, false), |l| (l, true));
    level.strip_prefix("reclvl").filter(|n| n.bytes().all(|b| b.is_ascii_digit())).map(|_| mute)
}

/// How much louder the microphone is sent. A MacBook's comes in faint (speech peaks around -40 dB
/// with the recording level all the way up), and the kernel does not offer the codec's own boost.
#[cfg(any(target_os = "netbsd", test))]
const MIC_GAIN: i32 = 8;

/// Stereo s16le to mono, amplified. The channels are added, not averaged as the kernel would: the
/// MacBookAir5,1 has its one microphone on the right and silence on the left.
#[cfg(any(target_os = "netbsd", test))]
fn mic_mono(stereo: &[u8], mono: &mut [u8]) -> usize {
    let mut n = 0;
    for (f, out) in stereo.chunks_exact(4).zip(mono.chunks_exact_mut(2)) {
        let sum = i16::from_le_bytes([f[0], f[1]]) as i32 + i16::from_le_bytes([f[2], f[3]]) as i32;
        out.copy_from_slice(&((sum * MIC_GAIN).clamp(-32768, 32767) as i16).to_le_bytes());
        n += 2;
    }
    n
}

/// Which audio device has the speakers, by the AUDIO_GETPROPS of each: the first that both plays
/// and records. HDMI outputs only play.
#[cfg(any(target_os = "netbsd", test))]
fn pick(props: &[Option<i32>]) -> Option<usize> {
    const BOTH: i32 = 0x10 | 0x20; // AUDIO_PROP_PLAYBACK | AUDIO_PROP_CAPTURE
    props.iter().position(|p| p.is_some_and(|v| v & BOTH == BOTH))
}

#[cfg(target_os = "netbsd")]
mod bsd {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    /// `struct audio_prinfo` / `struct audio_info` from <sys/audioio.h> (136 bytes).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PrInfo {
        sample_rate: u32,
        channels: u32,
        precision: u32,
        encoding: u32,
        gain: u32,
        port: u32,
        seek: u32,
        avail_ports: u32,
        buffer_size: u32,
        _ispare: [u32; 1],
        samples: u32,
        eof: u32,
        pause: u8,
        error: u8,
        waiting: u8,
        balance: u8,
        cspare: [u8; 2],
        open: u8,
        active: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Info {
        play: PrInfo,
        record: PrInfo,
        monitor_gain: u32,
        blocksize: u32,
        hiwat: u32,
        lowat: u32,
        _ispare1: u32,
        mode: u32,
    }

    const AUDIO_SETINFO: libc_ulong = 0xc088_4116; // _IOWR('A', 22, struct audio_info)
    const AUDIO_GETPROPS: libc_ulong = 0x4004_4122; // _IOR('A', 34, int)
    const AUMODE_PLAY: u32 = 1;
    const AUMODE_RECORD: u32 = 2;
    const ENC_SLINEAR_LE: u32 = 6;
    /// The speakers': of this CPU. (7 is the big-endian one.)
    const ENC_SLINEAR_NE: u32 = if cfg!(target_endian = "big") { 7 } else { ENC_SLINEAR_LE };
    #[allow(non_camel_case_types)]
    type libc_ulong = std::os::raw::c_ulong;

    extern "C" {
        fn ioctl(fd: i32, req: libc_ulong, ...) -> i32;
    }

    fn setup(file: &std::fs::File, play: bool, channels: u16) -> bool {
        // AUDIO_INITINFO: every field 0xff = "leave alone".
        let mut info: Info = unsafe { std::mem::transmute([0xffu8; std::mem::size_of::<Info>()]) };
        let pr = PrInfo {
            sample_rate: RATE,
            channels: channels as u32,
            precision: 16,
            encoding: if play { ENC_SLINEAR_NE } else { ENC_SLINEAR_LE },
            pause: 0, // running (an all-0xff field would mean "leave as it is")
            ..info.play
        };
        if play {
            info.play = pr;
            info.mode = AUMODE_PLAY;
        } else {
            info.record = pr;
            info.mode = AUMODE_RECORD;
        }
        unsafe { ioctl(file.as_raw_fd(), AUDIO_SETINFO, &mut info as *mut Info) == 0 }
    }

    /// `MRS_AUDIO_DEV`, or the Mac's own codec. A 2013 or later Mac has the HDMI port's audio as
    /// audio0 and the speakers as audio1 (MacBookAir7,2), so /dev/audio plays into nothing.
    fn device() -> String {
        if let Ok(p) = std::env::var("MRS_AUDIO_DEV") {
            return p;
        }
        let props: Vec<Option<i32>> = (0..4)
            .map(|n| {
                // The control device: looking does not disturb what is playing.
                let f = OpenOptions::new().read(true).open(format!("/dev/audioctl{n}")).ok()?;
                let mut v = 0i32;
                (unsafe { ioctl(f.as_raw_fd(), AUDIO_GETPROPS, &mut v as *mut i32) } == 0).then_some(v)
            })
            .collect();
        pick(&props).map_or("/dev/audio".into(), |n| format!("/dev/audio{n}"))
    }

    pub fn open_sink() -> Option<Box<dyn Write + Send>> {
        let path = device();
        let f = OpenOptions::new().write(true).open(&path).map_err(|e| log::warn!("[MRS 61] {path}: {e}")).ok()?;
        if !setup(&f, true, SPEAKER_CHANNELS) {
            log::warn!("[MRS 61] {path}: AUDIO_SETINFO refused 48 kHz s16 stereo");
            return None;
        }
        log::info!("[MRS 60] speakers open on {path}");
        Some(Box::new(f))
    }

    /// `struct mixer_devinfo` and `struct mixer_ctrl` from <sys/audioio.h>.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Label {
        name: [u8; 16],
        _msg: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Choice {
        label: Label,
        ord: i32,
    }
    #[repr(C)]
    struct Control {
        index: i32,
        label: Label,
        kind: i32,
        _class_next_prev: [i32; 3],
        /// Of an on/off or list control; a level has its unit's name here, which is not used.
        n: i32,
        choice: [Choice; 32],
    }
    #[repr(C)]
    struct Setting {
        dev: i32,
        kind: i32,
        /// The choice's `ord`, or a level's number of channels.
        value: i32,
        level: [u8; 8],
    }
    const _: () = assert!(std::mem::size_of::<Control>() == 812 && std::mem::size_of::<Setting>() == 20);

    /// Recording starts out muted on the Macs' codecs: unmute it, all the way up.
    fn record_level_up(audio: &str) {
        const MIXER_READ: libc_ulong = 0xc014_4d00; // _IOWR('M', 0, mixer_ctrl_t)
        const MIXER_WRITE: libc_ulong = 0xc014_4d01;
        const MIXER_DEVINFO: libc_ulong = 0xc32c_4d02; // _IOWR('M', 2, mixer_devinfo_t)
        const ENUM: i32 = 1;
        const VALUE: i32 = 3;
        let path = audio.replace("audio", "mixer");
        let Ok(f) = OpenOptions::new().read(true).write(true).open(&path) else { return };
        let fd = f.as_raw_fd();
        for index in 0..64 {
            // SAFETY: plain integers, all zero is a valid value of each.
            let mut c: Control = unsafe { std::mem::zeroed() };
            c.index = index;
            if unsafe { ioctl(fd, MIXER_DEVINFO, &mut c as *mut Control) } != 0 {
                break;
            }
            let mut s = Setting { dev: index, kind: c.kind, value: 0, level: [0; 8] };
            match (record_control(text(&c.label)), c.kind) {
                (Some(false), VALUE) => {
                    s.value = 2;
                    if unsafe { ioctl(fd, MIXER_READ, &mut s as *mut Setting) } != 0 {
                        continue;
                    }
                    s.level = [255; 8];
                }
                (Some(true), ENUM) => {
                    let Some(off) = c.choice[..c.n.clamp(0, 32) as usize].iter().find(|m| text(&m.label) == "off") else { continue };
                    s.value = off.ord;
                }
                _ => continue,
            }
            if unsafe { ioctl(fd, MIXER_WRITE, &mut s as *mut Setting) } != 0 {
                log::warn!("[MRS 61] {path}: {}: {}", text(&c.label), std::io::Error::last_os_error());
            }
        }
    }

    fn text(l: &Label) -> &str {
        let n = l.name.iter().position(|&b| b == 0).unwrap_or(l.name.len());
        std::str::from_utf8(&l.name[..n]).unwrap_or("")
    }

    /// The microphone, read in stereo and handed on in mono.
    struct Mic {
        file: std::fs::File,
        buf: Vec<u8>,
    }

    impl Read for Mic {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.buf.resize(out.len() / 2 * 4, 0);
            let n = self.file.read(&mut self.buf)?;
            Ok(mic_mono(&self.buf[..n], out))
        }
    }

    pub fn open_source() -> Option<Box<dyn Read + Send>> {
        let path = device();
        record_level_up(&path);
        let f = OpenOptions::new().read(true).open(&path).map_err(|e| log::warn!("[MRS 61] mic {path}: {e}")).ok()?;
        if !setup(&f, false, 2) {
            log::warn!("[MRS 61] mic {path}: AUDIO_SETINFO refused 48 kHz s16 stereo");
            return None;
        }
        log::info!("[MRS 60] microphone open on {path}");
        Some(Box::new(Mic { file: f, buf: Vec::new() }))
    }
}

#[cfg(target_os = "netbsd")]
use bsd::{open_sink, open_source};

#[cfg(test)]
mod tests {
    use super::*;
    static LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn playback_queue_is_bounded() {
        let _g = LOCK.lock().unwrap();
        enable(true, false);
        // A second of sound at once: only PLAY_MAX_MS of it may be kept, the end.
        let second = vec![1u8; bytes_per_sec(SPEAKER_CHANNELS)];
        {
            PLAY_Q.lock().unwrap().clear();
        }
        // Block the drain thread from racing the assertion by filling faster than it can write:
        // push, then look at the queue length straight away.
        second.chunks(mrs_common::audio::MAX_PAYLOAD).for_each(|r| play(0, r));
        let len: usize = PLAY_Q.lock().unwrap().iter().map(|r| r.len() * 2).sum();
        assert!(len <= bytes_per_sec(SPEAKER_CHANNELS) * PLAY_MAX_MS / 1000);
        play(0, &second); // no record is that long
        assert!(PLAY_Q.lock().unwrap().is_empty());
        enable(false, false);
    }

    #[test]
    fn recording_controls_by_name() {
        assert_eq!(["reclvl", "reclvl2", "reclvl.mute", "reclvl2.mute"].map(record_control), [Some(false), Some(false), Some(true), Some(true)]);
        assert_eq!(["master", "master.mute", "mic", "reclvlx"].map(record_control), [None; 4]);
    }

    #[test]
    fn the_microphone_is_heard_from_either_channel() {
        let stereo: Vec<u8> = [(0i16, 100i16), (-100, 0), (30000, 30000), (-30000, 0)]
            .iter().flat_map(|(l, r)| [l.to_le_bytes(), r.to_le_bytes()].concat()).collect();
        let mut mono = [0u8; 8];
        assert_eq!(mic_mono(&stereo, &mut mono), 8);
        let got: Vec<i16> = mono.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(got, [800, -800, 32767, -32768]);
        assert_eq!(mic_mono(&stereo[..6], &mut mono), 2); // half a frame is left out
    }

    #[test]
    fn speakers_are_the_device_that_also_records() {
        assert_eq!(pick(&[Some(0x10), Some(0x37), None]), Some(1)); // HDMI first (MacBookAir7,2)
        assert_eq!(pick(&[Some(0x37), Some(0x10)]), Some(0));
        assert_eq!(pick(&[Some(0x10), None]), None); // nothing better: /dev/audio
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn nothing_is_taken_or_played_when_disabled() {
        let _g = LOCK.lock().unwrap();
        enable(false, false);
        play(0, &[0u8; 400]);
        assert!(PLAY_Q.lock().unwrap().is_empty());
        assert!(take_mic().is_empty());
    }
}
