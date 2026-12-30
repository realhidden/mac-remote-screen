//! Remote on-wire stream source (the real client path).
//!
//! Connects to a server over TCP, reads the handshake to negotiate codec, then reads
//! frames and feeds them to the appropriate `Decoder`. The reader + decoder run on a
//! background thread; `next()` returns decoded frames from a channel.
//!
//! # Where the socket read and the decode meet
//!
//! Phase 4 of PLAN.md asked for the decoder to be separated from the socket
//! reader, "so the socket is not drained while decoding". It is separated here
//! as three explicit stages on the *same* thread - read into the buffer, parse
//! the buffer into a batch, decode the batch - and deliberately not as a second
//! thread. The reasoning, because it is the whole decision and the next person
//! to read this file will reasonably want to challenge it:
//!
//! The socket and the decoder are in series, and the bytes in between are a
//! queue whether or not anyone calls it a queue. Today that queue is the
//! kernel's receive buffer; the alternative under consideration moves it into a
//! `Vec` in our own heap and hands it to a second thread. Both hold N frames
//! for the same N, in the same order, decoded by the same single decoder.
//! What actually changes is *where the backpressure is applied*: today the
//! sender is throttled by the kernel buffer filling, and with a second thread
//! it would be throttled by our bounded queue filling, one step later and in
//! our address space. Neither arrangement makes the Mac encode a frame it was
//! not going to encode, so throughput does not change. Latency gets worse by
//! exactly the pre-accepted depth, and this pipeline has already been bitten
//! by that trade once: the depth-1 slot in `AcceptSource` and in `RemoteSource`
//! is the scar, and the comment above the one there is the post-mortem.
//!
//! Worse, the second thread cannot avoid its own bound. The only way a reader
//! thread drains the socket *while* a decode is in progress is by accepting a
//! frame it has no capacity to decode yet, so the bound is not a safety limit
//! bolted on afterwards: it is the latency knob, and every value of it is a
//! latency increase. A depth-1 bound is indistinguishable from today, and a
//! deeper one is a latency regression dressed as a throughput fix.
//!
//! And the thing a second thread is usually bought for - parallelism - is not
//! available here anyway. H.264 is inter-frame coded, so frames must be decoded
//! in order, one at a time, and a frame that is dropped anywhere in that queue
//! breaks the reference chain for every frame up to the next IDR. A queue in
//! front of a decoder therefore cannot drop when full, ever, so it has to
//! block, so it is just the kernel buffer with an extra copy in it.
//!
//! So the socket stays the queue and the backpressure stays at the socket. What
//! this file does instead is remove the work that was standing between reads -
//! one allocation and one whole-frame memcpy per frame, to `to_vec()` a payload
//! that is then decoded immediately and thrown away - and then measure the two
//! stages, so that the next person to wonder about a second thread can see
//! whether the reader thread is even busy. `socket_read_ms` and `dispatch_ms`
//! in the timing report are those numbers: add them and divide by the length
//! of the window for the reader's duty cycle, and if it is a small fraction of
//! the window then the reader is idle in `read()` waiting for the Mac, where no
//! amount of threading will make a frame appear sooner.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mrs_common::{
    peek_frame_header, CONTROL_MAGIC, FLAG_BRIGHTNESS, FLAG_CLIENT_FPS, FLAG_FRAME_ACK, FLAG_KEYFRAME,
};

/// How stale a frame may be, in milliseconds, before it is worth *knowing* that
/// it was. Roughly four frames at 60fps, or eight at 30.
///
/// The threshold no longer does anything to the stream. It used to skip the
/// decode of a frame older than this, which is what let the socket drain - and
/// which cost the client almost every frame, for the reason in the next
/// paragraph. Latency is now handled where it can be handled safely: at the
/// depth-1 frame channel, which discards a decoded picture the display has not
/// reached yet, with the reference chain intact.
///
/// It is still counted, because "this frame was already stale when it got here"
/// is the measurement that says whether the pipeline is keeping up, and it is
/// the only number that does: a client that is losing the race sees it here
/// rather than nowhere. Settable from MRS_LATE_MS so the threshold can be
/// changed on the appliance without a rebuild - to confirm all of this on a
/// real link rather than by argument.
///
/// Dropping a frame out of an inter-frame-coded stream does not just save the
/// work: every later frame until the next IDR references the frame that was
/// dropped, so the decoder cannot produce a picture for any of them. Measured
/// here, with 18% of frames being late enough to drop, that is most of the
/// stream - which is what left the client rendering at 2.5fps while every
/// counter insisted nothing was being dropped late enough to matter.
const LATE_MS_DEFAULT: u64 = 250;

fn late_ms() -> u64 {
    static MS: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
        std::env::var("MRS_LATE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(LATE_MS_DEFAULT)
    });
    *MS
}

/// Frames parsed off the socket, whether or not they have been decoded yet.
/// The gap between this and DISPATCHED is the batch waiting in the buffer to be
/// decoded, which is bounded by MAX_BATCH_RECORDS - a small number by design,
/// and worth seeing rather than assuming.
static PARSED: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);
/// Control records (not pictures) skipped while parsing.
static CONTROLS: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

/// Frames handed to the decoder, whether or not it has returned yet. This is
/// the count that says how far behind the decoder is, which is where an
/// apparently silent stall has been hiding: the socket keeps handing over
/// frames and nothing comes out.
static DISPATCHED: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

pub fn take_parsed() -> (u64, u64, u64) {
    (PARSED.swap(0, std::sync::atomic::Ordering::Relaxed),
     CONTROLS.swap(0, std::sync::atomic::Ordering::Relaxed),
     DISPATCHED.swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The `ts_ms` of the last frame the decoder has finished with, plus 1 << 32 so that a
/// frame stamped 0 still reads as "something to acknowledge". The control reporter sends
/// it to the Mac whenever it changes (`FLAG_FRAME_ACK`).
///
/// This is the client's half of the fix for a screen that decodes slower than the Mac
/// captures: there is nowhere on this side that can drop a frame safely before decoding
/// (see `dispatch_batch`), so the Mac has to not send it. It needs to know how far behind
/// the screen is to do that, and the frame rate says nothing about a backlog.
static FRAME_ACK: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

/// `client_now - server_ts` in ms of the freshest frame of the last half to whole minute.
///
/// The two machines' clocks are unrelated, so a server timestamp cannot be compared with ours
/// directly. The smallest difference seen belongs to the frame that travelled fastest; a larger one
/// is that plus the time it was late. Only recent frames count, because the two clocks drift apart
/// by tens of ms an hour, and against an old minimum every frame would end up late.
struct Offset {
    current: i64,
    previous: i64,
    since_ms: i64,
}
const OFFSET_PERIOD_MS: i64 = 30_000;
static OFFSET: std::sync::Mutex<Offset> = std::sync::Mutex::new(Offset::new());

impl Offset {
    const fn new() -> Self {
        Offset { current: i64::MAX, previous: i64::MAX, since_ms: 0 }
    }

    /// How late, in ms, a frame stamped `ts_ms` is at `now_ms`.
    fn age(&mut self, now_ms: i64, ts_ms: u32) -> u64 {
        let raw = now_ms - ts_ms as i64;
        if self.current == i64::MAX {
            self.since_ms = now_ms;
        } else if now_ms - self.since_ms >= OFFSET_PERIOD_MS {
            (self.previous, self.current, self.since_ms) = (self.current, i64::MAX, now_ms);
        }
        self.current = self.current.min(raw);
        (raw - self.current.min(self.previous)) as u64
    }
}

/// Forget the offset. Called per connection: a restarted server starts `ts_ms` from zero again.
fn reset_clock_offset() {
    *OFFSET.lock().unwrap_or_else(|p| p.into_inner()) = Offset::new();
}

fn frame_age_ms(ts_ms: u32) -> u64 {
    // Not the wall clock: that is set from the network some seconds after boot.
    static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
    let now = START.elapsed().as_millis() as i64;
    OFFSET.lock().unwrap_or_else(|p| p.into_inner()).age(now, ts_ms)
}

// ---------------------------------------------------------------------------
// Brightness
// ---------------------------------------------------------------------------
//
// There are two brightnesses on this appliance and they are not the same
// control. The distinction is the whole reason both exist, so it is worth
// stating plainly rather than picking a winner:
//
//   * **Image brightness** (this module) dims the *pixels the server sends*.
//     The server captures a `CGVirtualDisplay`, which has no backlight and no
//     IOKit node, so there is no hardware brightness to move on that side - the
//     value is a lookup table folded into the copy the encoder already does
//     (server/Sources/mrs-server/Brightness.swift). It travels as
//     `FLAG_BRIGHTNESS`.
//
//   * **Panel backlight** is the appliance's own 1366x768 LCD, driven through
//     ACPI `hw.acpi.acpiout1.brightness`. That is a real backlight and it
//     changes how much light the panel emits, which software scaling of the
//     picture cannot do. It is a different machine-local mechanism, owned by
//     `mrsbright` (client/src/bin/mrsbright.rs), and it is deliberately *not*
//     sent over the wire: the server has no access to this hardware and a
//     remote peer has no business driving a local panel backlight.
//
// A user who says "the screen is too bright" can mean either, and they are
// genuinely different requests - one is about the content, the other about the
// light in the room. Conflating them would make one of the two unreachable.

/// Requested image brightness, in thousandths, exactly as it goes on the wire.
///
/// An `AtomicU32` rather than a `Mutex<f64>` because the writer is a key press
/// and the reader is a 1 Hz network thread, and because the wire value is
/// already an integer: storing the rounded thousandths means the number that is
/// remembered and the number that is sent cannot drift apart.
static IMAGE_BRIGHTNESS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(1000);

/// The default, and the value the server starts from.
pub const FULL_BRIGHTNESS_MILLI: u32 = 1000;

/// Twice as bright, for old tubes: the Mac lifts the middle tones, black and white stay.
pub const MAX_BRIGHTNESS_MILLI: u32 = 2000;

/// Set the software brightness of the streamed image, `0.0 ..= 2.0`.
///
/// Clamped rather than rejected, matching `StreamServer.setBrightness`, and for
/// the same reason the server clamps: a brightness key that walks off the end of
/// the range should stop at the end, not be ignored. Non-finite input clamps to
/// full, since `NaN` is not something a key press can produce and guessing
/// would be worse than taking the documented default.
///
/// Takes effect on the server within a frame or two; nothing here is queued,
/// because a brightness the user has already released the key for is stale.
pub fn set_image_brightness(scale: f64) -> u32 {
    let clamped = if scale.is_finite() {
        scale.clamp(0.0, MAX_BRIGHTNESS_MILLI as f64 / 1000.0)
    } else {
        1.0
    };
    let milli = (clamped * 1000.0).round() as u32;
    IMAGE_BRIGHTNESS.store(milli, std::sync::atomic::Ordering::Relaxed);
    IMAGE_BRIGHTNESS_SET.store(true, std::sync::atomic::Ordering::Relaxed);
    milli
}

/// Whether anything on this side has asked for a brightness. Until it has, the
/// client says nothing and the server keeps its own (the Mac app's slider, or
/// `--brightness` on the CLI server); asserting 100% on every connect would
/// silently undo those.
static IMAGE_BRIGHTNESS_SET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The current requested image brightness, in thousandths.
pub fn image_brightness_milli() -> u32 {
    IMAGE_BRIGHTNESS.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Link state and the input return path.
//
// The render loop needs to know, without owning the socket threads, whether a
// stream is up, whether it is a *clone* (so input should drive the Mac), and
// who the peer is. Input events are queued here by the keyboard/mouse readers
// and drained by the control reporter, which owns the socket's write half.
// ---------------------------------------------------------------------------

static LINK_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LINK_SERVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LINK_CLONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Bumped when a connection's reader is done with it. The control reporter holds a dup() of
/// the same socket and exits when this moves, so the socket really closes and the Mac sees
/// the connection end (it kept its virtual display while the reporter held the socket open).
static CONN_GEN: crate::atomic64::AtomicU64 = crate::atomic64::AtomicU64::new(0);

fn end_connection() {
    CONN_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The lid is closed: no stream is kept or accepted (see `lid`).
static SLEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_sleeping(on: bool) {
    SLEEPING.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn sleeping() -> bool {
    SLEEPING.load(std::sync::atomic::Ordering::Relaxed)
}
static LINK_PEER: Mutex<String> = Mutex::new(String::new());
static LINK_TARGET: Mutex<String> = Mutex::new(String::new());
static INPUT_Q: Mutex<Vec<mrs_common::input::Event>> = Mutex::new(Vec::new());
/// Events older than this many are dropped rather than replayed late; a
/// stalled link must not turn into a burst of stale clicks.
const INPUT_Q_MAX: usize = 4096;

static LAST_RECEIVED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// How long ago the Mac last sent something, if it ever did.
#[cfg_attr(not(target_os = "netbsd"), allow(dead_code))]
pub fn silent_for() -> Option<Duration> {
    LAST_RECEIVED.lock().ok()?.map(|t| t.elapsed())
}

/// A stream is connected (handshake done, frames flowing or expected).
pub fn link_up() -> bool {
    LINK_UP.load(std::sync::atomic::Ordering::Relaxed)
}

/// The connected stream is a mirror of a real display, so input is forwarded.
pub fn link_clone() -> bool {
    link_up() && LINK_CLONE.load(std::sync::atomic::Ordering::Relaxed)
}

/// This appliance waits to be pushed to (as opposed to dialling a server).
pub fn link_serving() -> bool {
    LINK_SERVING.load(std::sync::atomic::Ordering::Relaxed)
}

/// `host:port` of the connected server, or empty.
pub fn link_peer() -> String {
    LINK_PEER.lock().map(|g| g.clone()).unwrap_or_default()
}

/// `host:port` being dialled or waited for, or empty when still searching.
pub fn link_target() -> String {
    LINK_TARGET.lock().map(|g| g.clone()).unwrap_or_default()
}

static OFFER_SPK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static OFFER_MIC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The Mac says when it wants the microphone (`ondemand=1`), and whether it does now.
static MIC_ON_DEMAND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static MIC_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Remember what sound the server offered in its handshake (`audio=` / `mic=`).
fn note_audio_offer(meta: &std::collections::BTreeMap<String, String>) {
    let offered = |k: &str| meta.get(k).map(|v| v == mrs_common::audio::FORMAT).unwrap_or(false);
    OFFER_SPK.store(offered(mrs_common::txt::AUDIO), std::sync::atomic::Ordering::Relaxed);
    OFFER_MIC.store(offered(mrs_common::txt::MIC), std::sync::atomic::Ordering::Relaxed);
    let on_demand = meta.get(mrs_common::txt::ON_DEMAND).is_some_and(|v| v == "1");
    MIC_ON_DEMAND.store(on_demand, std::sync::atomic::Ordering::Relaxed);
    MIC_WANTED.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Sound follows the clone state, like input: only a connected clone gets speakers and mic. A Mac
/// that asks for the microphone when it needs it gets it in either mode.
fn sync_audio() {
    let on = link_clone();
    let o = |a: &std::sync::atomic::AtomicBool| a.load(std::sync::atomic::Ordering::Relaxed);
    let mic = if o(&MIC_ON_DEMAND) { link_up() && o(&MIC_WANTED) } else { on };
    crate::audio::enable(on && o(&OFFER_SPK), mic && o(&OFFER_MIC));
}

fn set_link(up: bool, clone: bool, peer: &str) {
    LINK_CLONE.store(clone, std::sync::atomic::Ordering::Relaxed);
    LINK_UP.store(up, std::sync::atomic::Ordering::Relaxed);
    sync_audio();
    if let Ok(mut g) = LINK_PEER.lock() {
        *g = if up { peer.to_string() } else { String::new() };
    }
    if !up {
        if let Ok(mut q) = INPUT_Q.lock() {
            q.clear();
        }
    }
}

fn set_target(t: &str) {
    if let Ok(mut g) = LINK_TARGET.lock() {
        *g = t.to_string();
    }
}

/// Holds a standby-screen poller while a stream is up. Each of them starts a program every few
/// seconds, and a fork makes the next write to every page of this process a fault and a copy:
/// the two frames after it took 11-19 ms to decode instead of 4-7. Nobody sees their answers then.
pub fn wait_while_streaming() {
    while link_up() {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Queue an input event for the Mac. Dropped unless the stream is a clone.
pub fn push_input(ev: mrs_common::input::Event) {
    if !link_clone() {
        return;
    }
    if let Ok(mut q) = INPUT_Q.lock() {
        if q.len() < INPUT_Q_MAX {
            q.push(ev);
        }
    }
    wake_reporter();
}

/// Set when the control reporter has something to send: an input event or a decoded frame.
static REPORT: Mutex<bool> = Mutex::new(false);
static REPORT_CV: std::sync::Condvar = std::sync::Condvar::new();

pub fn wake_reporter() {
    *REPORT.lock().unwrap_or_else(|p| p.into_inner()) = true;
    REPORT_CV.notify_all();
}

/// The last acknowledgement goes out again a few times when no frame follows it.
///
/// The Mac sends nothing more until it has it. Lost on the WiFi, it would come again only after
/// NetBSD's shortest resend time, a second in which the picture stands still: a few times a minute on
/// 2.4 GHz. Three segments after the lost one make TCP resend it at once.
#[derive(Default)]
struct AckRepeat {
    left: u32,
    at: Option<std::time::Instant>,
}

impl AckRepeat {
    /// Longer than from one frame to the next at 30 fps.
    const EVERY: Duration = Duration::from_millis(50);
    /// Some of them get lost as well.
    const TIMES: u32 = 5;

    fn after(sent: std::time::Instant) -> Self {
        AckRepeat { left: Self::TIMES, at: Some(sent + Self::EVERY) }
    }

    fn due(&mut self, now: std::time::Instant) -> bool {
        if self.left == 0 || self.at.is_none_or(|t| now < t) {
            return false;
        }
        self.left -= 1;
        self.at = Some(now + Self::EVERY);
        true
    }

    fn wait(&self, now: std::time::Instant) -> Duration {
        match self.at {
            Some(t) if self.left > 0 => t.saturating_duration_since(now),
            _ => Duration::MAX,
        }
    }
}

/// Sleep until `wake_reporter`, or `max`.
fn wait_for_report(max: Duration) {
    let pending = REPORT.lock().unwrap_or_else(|p| p.into_inner());
    let (mut pending, _) = REPORT_CV
        .wait_timeout_while(pending, max, |p| !*p)
        .unwrap_or_else(|p| p.into_inner());
    *pending = false;
}

fn take_input() -> Vec<mrs_common::input::Event> {
    INPUT_Q.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

/// Build a control record carrying one big-endian u64.
///
/// This is the single encoder for both client-to-server scalars - the FPS
/// report and the brightness - because they are the same ten bytes with the
/// same payload, and two hand-written copies of a wire format is one more than
/// there should be.
///
/// `ts_ms` is written as zero and the length as 8, which is what the server
/// reads: `TCPBroadcaster.drainControlRecords` reads the length from bytes 6..10
/// and `handle(controlFlags:payload:)` requires `payload.count == 8` before it
/// will decode either value, so a different length is silently classified
/// `.unhandled` rather than misparsed.
///
/// Byte-for-byte against the Swift side:
///   * magic  `CONTROL_MAGIC` = 0x45 'E' (`Wire.controlMagic`,
///     WireProtocol.swift:7). The server *rejects* anything else in this
///     direction - `drainControlRecords` bails on a non-control magic
///     (TCPBroadcaster.swift:192-198), so this byte is load-bearing.
///   * flags  `FLAG_BRIGHTNESS` = 0x20 (`Wire.flagBrightness`,
///     WireProtocol.swift:25).
///   * bytes 2..6 ts_ms, 6..10 length, 10..18 payload, all big-endian.
fn control_u64(flags: u8, value: u64) -> Vec<u8> {
    let mut rec = Vec::with_capacity(mrs_common::FRAME_HEADER_LEN + 8);
    rec.push(CONTROL_MAGIC);
    rec.push(flags);
    rec.extend_from_slice(&0u32.to_be_bytes()); // ts_ms, unused
    rec.extend_from_slice(&8u32.to_be_bytes());
    rec.extend_from_slice(&value.to_be_bytes());
    rec
}

/// A microphone record: audio header (flags 0, ts 0) and the raw PCM.
pub fn audio_record(pcm: &[u8]) -> Vec<u8> {
    let mut rec = Vec::with_capacity(mrs_common::FRAME_HEADER_LEN + pcm.len());
    rec.push(mrs_common::AUDIO_MAGIC);
    rec.push(0);
    rec.extend_from_slice(&0u32.to_be_bytes());
    rec.extend_from_slice(&(pcm.len() as u32).to_be_bytes());
    rec.extend_from_slice(pcm);
    rec
}

/// The brightness record, from a `0.0 ..= 1.0` scale.
///
/// Thousandths, matching `FLAG_CLIENT_FPS`'s millifps and the server's
/// `Double(bits) / 1000.0` (TCPBroadcaster.swift:237).
pub fn brightness_record(scale: f64) -> Vec<u8> {
    control_u64(FLAG_BRIGHTNESS, set_image_brightness(scale) as u64)
}

use super::{Source, SourceError};
use crate::decoder::{Decoder, RgbFrame};

const MAX_RECONNECTS: u32 = 5;
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
/// A read that blocks this long means the peer is gone without telling us.
///
/// Without it `read_frames` sits in a blocking `read()` forever: the `stop`
/// flag is only checked between reads, so a half-open connection cannot be
/// interrupted and the process never exits. The rc.local supervisor only
/// restarts us on exit, so a silently dead socket looks exactly like a
/// perfectly healthy but permanently blank screen.
///
/// The server sends a keyframe keepalive every couple of seconds precisely so
/// an idle screen never trips this.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// Bytes pulled from the socket per `read()`.
///
/// Big enough that a keyframe (100-300 KB) takes a few reads, not twenty.
const READ_CHUNK: usize = 128 * 1024;

/// What has arrived and is not used up: read from the socket and decoded in the same place. Each
/// copy on the way was 0.7% of the time a G3 has for a film.
struct Inbox {
    /// `from..to` is what there is; `decoder::ROOM` bytes after `to` always exist.
    mem: Vec<u8>,
    from: usize,
    to: usize,
}

impl Inbox {
    fn new(first: &[u8]) -> Self {
        let mut mem = vec![0; first.len() + 2 * READ_CHUNK + crate::decoder::ROOM];
        mem[..first.len()].copy_from_slice(first);
        Inbox { mem, from: 0, to: first.len() }
    }

    /// Where the next `READ_CHUNK` bytes go; `came` says how many did.
    fn space(&mut self) -> &mut [u8] {
        if self.from == self.to {
            (self.from, self.to) = (0, 0);
        }
        let room = READ_CHUNK + crate::decoder::ROOM;
        if self.to + room > self.mem.len() {
            self.mem.copy_within(self.from..self.to, 0);
            (self.from, self.to) = (0, self.to - self.from);
            if self.to + room > self.mem.len() {
                self.mem.resize((2 * self.to).max(READ_CHUNK) + room, 0);
            }
        }
        &mut self.mem[self.to..self.to + READ_CHUNK]
    }

    fn came(&mut self, n: usize) {
        self.to += n;
    }

    fn used(&mut self, n: usize) {
        self.from += n;
    }

    fn bytes(&self) -> &[u8] {
        &self.mem[self.from..self.to]
    }

    /// `bytes` and all of the memory behind them.
    fn beyond(&self) -> &[u8] {
        &self.mem[self.from..]
    }
}

/// The largest record this client will assemble, payload included.
///
/// The bound is enforced here rather than trusted from the wire: `header.len`
/// is a `u32` the server sets, and until this existed a corrupt or hostile one
/// made the read buffer grow towards 4GB, one chunk at a time, waiting for a
/// frame that was never coming. The old client had no bound at all on the only
/// unbounded allocation in the frame path.
///
/// 8 MiB is about eight seconds of the top bitrate the encoder is ever asked
/// for (8 Mbit/s), so a real frame - including a keyframe, which is the largest
/// thing here - is several times under it. A record claiming more than this is
/// not a slow link, it is a stream we cannot parse, and the connection is
/// dropped rather than buffered.
const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;

/// Most records decoded between two reads.
///
/// This is the batch the reader assembles before it decodes, and the only
/// place the design has a knob at all. It is deliberately small: the batch is
/// not a queue, it is the work already sitting in the read buffer, and the
/// bound is here so that a stream of zero-length records cannot turn the record
/// index into the unbounded thing the payload buffer used to be. Records
/// beyond the limit stay in the buffer and are parsed on the next pass, in
/// order, so the cap costs a little batching and no correctness.
const MAX_BATCH_RECORDS: usize = 64;

/// Outcome of the inner frame-read loop.
enum FrameLoopOutcome {
    /// The server said it was stopping on purpose. Distinguished from
    /// Disconnected so the reason is reported instead of a generic error.
    EndOfStream,
    /// The `stop` flag was set; do not reconnect.
    Stopped,
    /// The consumer (channel receiver) is gone; do not reconnect.
    ConsumerGone,
    /// The TCP connection dropped (EOF or read error); attempt to reconnect.
    Disconnected,
}

pub struct RemoteSource {
    rx: FrameRx,
    stop: Arc<std::sync::atomic::AtomicBool>,
    width: usize,
    height: usize,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// A RemoteSource that waits to be *pushed* to, instead of pulling.
///
/// The menu bar app models a remote screen as a real macOS virtual display and
/// then streams that display's content to the machine showing it. For that the
/// far end has to listen; mrsd is otherwise pull-only. This mirrors `run` but
/// accepts a connection and re-listens when it drops, so the appliance keeps
/// advertising across a server restart.
pub struct AcceptSource {
    rx: FrameRx,
    stop: Arc<std::sync::atomic::AtomicBool>,
    width: usize,
    height: usize,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AcceptSource {
    pub fn new(
        port: u16,
        width: usize,
        height: usize,
        _fps: u32,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self, SourceError> {
        let listener = std::net::TcpListener::bind(("0.0.0.0", port))
            .map_err(|e| SourceError::Io(format!("listen on {port}: {e}")))?;
        log::info!("[MRS 20] listening for a pushed stream on port {port}");
        crate::bootmark::mark("mrsd: listening");

        // Advertising is the caller's job now (`bonjour::Advertiser`): the service name is
        // the machine name, which depends on the address and so changes over time.
        // One frame of queue, no more.
    //
    // This used to be an unbounded channel, which is a latency bug waiting to
    // happen and here it is actively happening: decode costs ~115ms a frame
    // while frames arrive every ~62ms at 16fps, so the producer runs faster
    // than the consumer forever. An unbounded queue does not slow the producer
    // down, it just accumulates - and the client renders an ever older frame,
    // so lag grows without bound and never recovers. Measured: the appliance sat
    // tens of seconds behind.
    //
    // With a one-slot queue the decoder simply drops whatever will not fit and
    // the picture stays as close to live as the hardware allows. Dropping is the
    // right trade for a screen: a stale frame is worth less than a fresh one.
    let (tx, rx) = frame_slot();
        let stop2 = stop.clone();

        let handle = std::thread::spawn(move || {
            let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
            run_accept(&listener, width, height, &mut buf, &tx, &stop2);
        });

        Ok(AcceptSource {
            rx,
            stop,
            width,
            height,
            join: Mutex::new(Some(handle)),
        })
    }
}

type Decoded = Result<RgbFrame, SourceError>;

// ---------------------------------------------------------------------------
// The decoder -> display handoff: one slot, and the newest picture wins.
//
// This was `sync_channel(1)` fed with `try_send`, which on a full slot drops the
// frame being offered - the *newer* one. Frames arrive in bursts (a batch of
// records per socket read), so the last picture of a burst was routinely the one
// thrown away, and on a screen that then stops changing - the final keystroke of
// a sentence - the panel kept showing the frame before it until something else
// moved. Replacing the waiting picture instead keeps the display on the newest
// decoded state, which is the only one worth showing.
// ---------------------------------------------------------------------------

struct Slot {
    /// The waiting picture, whether the receiver is gone, whether the sender is.
    state: Mutex<(Option<Decoded>, bool, bool)>,
    ready: std::sync::Condvar,
}

struct FrameTx(Arc<Slot>);
struct FrameRx(Arc<Slot>);

fn frame_slot() -> (FrameTx, FrameRx) {
    let slot = Arc::new(Slot { state: Mutex::new((None, false, false)), ready: std::sync::Condvar::new() });
    (FrameTx(slot.clone()), FrameRx(slot))
}

fn lock_slot(s: &Slot) -> std::sync::MutexGuard<'_, (Option<Decoded>, bool, bool)> {
    s.state.lock().unwrap_or_else(|p| p.into_inner())
}

impl FrameTx {
    /// Offer a picture. `Ok(true)` when it replaced one the display had not
    /// taken yet; `Err` when the display is gone.
    fn put(&self, v: Decoded) -> Result<bool, ()> {
        let mut st = lock_slot(&self.0);
        if st.1 {
            return Err(());
        }
        let old = st.0.replace(v);
        drop(st);
        let replaced = old.is_some();
        if let Some(Ok(f)) = old {
            crate::decoder::pool::give(f);
        }
        self.0.ready.notify_one();
        Ok(replaced)
    }
}

impl Drop for FrameTx {
    fn drop(&mut self) {
        lock_slot(&self.0).2 = true;
        self.0.ready.notify_one();
    }
}

impl FrameRx {
    fn recv(&self, wait: Option<Duration>) -> Result<Decoded, std::sync::mpsc::RecvTimeoutError> {
        let deadline = wait.map(|w| std::time::Instant::now() + w);
        let mut st = lock_slot(&self.0);
        loop {
            if let Some(v) = st.0.take() {
                return Ok(v);
            }
            if st.2 {
                return Err(std::sync::mpsc::RecvTimeoutError::Disconnected);
            }
            st = match deadline {
                None => self.0.ready.wait(st).unwrap_or_else(|p| p.into_inner()),
                Some(d) => {
                    let now = std::time::Instant::now();
                    if now >= d {
                        return Err(std::sync::mpsc::RecvTimeoutError::Timeout);
                    }
                    self.0.ready.wait_timeout(st, d - now).unwrap_or_else(|p| p.into_inner()).0
                }
            };
        }
    }
}

impl Drop for FrameRx {
    fn drop(&mut self) {
        lock_slot(&self.0).1 = true;
    }
}

fn frame_from(
    r: Result<Decoded, std::sync::mpsc::RecvTimeoutError>,
) -> Result<Option<RgbFrame>, SourceError> {
    match r {
        Ok(Ok(f)) => Ok(Some(f)),
        Ok(Err(e)) => Err(e),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(SourceError::Idle),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
    }
}

impl Source for AcceptSource {
    fn next(&mut self) -> Result<Option<RgbFrame>, SourceError> {
        frame_from(self.rx.recv(None))
    }

    fn next_within(&mut self, wait: Duration) -> Result<Option<RgbFrame>, SourceError> {
        frame_from(self.rx.recv(Some(wait)))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.join.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

/// Parse an "WxH" resolution as advertised in a handshake.
fn parse_res(s: &str) -> Option<(usize, usize)> {
    let (w, h) = s.split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Kill a child process when this value is dropped.
struct ChildGuard(Option<std::process::Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
fn run_accept(
    listener: &std::net::TcpListener,
    width: usize,
    height: usize,
    buf: &mut Vec<u8>,
    tx: &FrameTx,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) {
    // Announce a push-mode appliance on its own service type. It must not be
    // _macremote._tcp: that is how appliances *find* servers, and reusing it
    // would make an appliance discover itself and try to connect to itself.
    let mut decoder: Option<Box<dyn Decoder>> = None;
    let mut first = true;

    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        if !first {
            log::info!("[MRS 23] waiting for the next push");
        }
        first = false;

        LINK_SERVING.store(true, std::sync::atomic::Ordering::Relaxed);
        set_target("waiting for a Mac");
        let peer_addr;
        let stream = match listener.accept() {
            Ok((s, peer)) => {
                log::info!("[MRS 21] push accepted from {peer}");
                peer_addr = peer.ip().to_string();
                s
            }
            Err(e) => {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                log::warn!("accept failed: {e}");
                std::thread::sleep(RECONNECT_DELAY);
                continue;
            }
        };
        if sleeping() {
            log::info!("[MRS 32] asleep (lid closed): push from {peer_addr} refused");
            continue;
        }
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let mut stream = stream;

        buf.clear();
        let meta = match read_handshake(&mut stream, buf) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("push handshake failed: {e}");
                continue;
            }
        };
        let codec = meta.get("codec").map(|s| s.as_str()).unwrap_or("raw-bgra");
        // The Mac app's pointer speed for this screen, when it has one (otherwise the stick's).
        if let Some(p) = meta.get("pointer").and_then(|v| v.parse::<u32>().ok()) {
            crate::pointer::set_permille(p);
        }
        // Prefer the size the pusher advertises: it is the authority on what
        // it is about to send. Passing zeros makes the raw-BGRA decoder report
        // 0x0 frames.
        let (mut fw, mut fh) = (width, height);
        if let Some((pw, ph)) = meta.get("res").and_then(|r| parse_res(r)) {
            fw = pw;
            fh = ph;
        }
        match make_decoder(codec, fw, fh) {
            Ok(d) => decoder = Some(d),
            Err(e) => {
                log::warn!("cannot make a {codec} decoder: {e}");
                continue;
            }
        }
        log::info!("[MRS 22] decoder ready ({codec}); waiting for a pushed keyframe");

        let d = decoder.as_mut().expect("decoder set above");
        // Second handle on the same socket, so the reporter can write while
        // this thread is blocked reading. The reader never writes.
        if let Ok(writer) = stream.try_clone() {
            spawn_control_reporter(writer, Arc::clone(stop));
        }
        // A pushed stream is a virtual display the Mac made for us: extended,
        // unless the pusher says otherwise.
        let is_clone = meta.get(mrs_common::txt::MODE).map(|m| m == "clone").unwrap_or(false);
        note_audio_offer(&meta);
        set_link(true, is_clone, &peer_addr);
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        crate::camera::offer(meta.get(mrs_common::txt::CAM), &peer_addr, port);
        let outcome = read_frames(&mut stream, buf, tx, stop, d);
        // Done with this connection whatever the outcome: close it for every handle (the
        // control reporter's dup included), so the Mac sees it end at once.
        let _ = stream.shutdown(std::net::Shutdown::Both);
        end_connection();
        crate::camera::offer(None, "", 0);
        set_link(false, false, "");
        match outcome {
            FrameLoopOutcome::Stopped | FrameLoopOutcome::ConsumerGone => break,
            FrameLoopOutcome::EndOfStream => {
                log::info!("[MRS 21] pusher ended the stream; listening again");
                if let Some(d) = decoder.as_mut() {
                    d.close();
                }
            }
            FrameLoopOutcome::Disconnected => {
                log::warn!("push disconnected; going back to listening");
                if let Some(d) = decoder.as_mut() {
                    d.close();
                }
            }
        }
    }
    if let Some(mut d) = decoder {
        d.close();
    }
}

impl RemoteSource {
    pub fn new(
        server: &str,
        width: usize,
        height: usize,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        let server = server.to_owned();
        Self::with_resolver(Box::new(move || Ok(server.clone())), width, height, stop)
    }

    /// Dial whatever `resolve` returns, re-resolving before every attempt.
    pub fn with_resolver(
        resolve: Resolver,
        width: usize,
        height: usize,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        // Same one-slot bound as the pull path: a stale frame is worth less than a
        // fresh one, whichever direction the pixels are coming from.
        let (tx, rx) = frame_slot();
        let stop2 = stop.clone();

        let handle = std::thread::spawn(move || {
            let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
            let _ = run(&resolve, width, height, &mut buf, &tx, &stop2);
        });

        RemoteSource {
            rx,
            stop,
            width,
            height,
            join: Mutex::new(Some(handle)),
        }
    }
}

/// Read the MRS1 handshake preamble from the stream. Returns the parsed metadata map.
fn read_handshake(
    stream: &mut dyn Read,
    buf: &mut Vec<u8>,
) -> Result<std::collections::BTreeMap<String, String>, SourceError> {
    // Every handshake starts a new server clock.
    reset_clock_offset();
    loop {
        if let Some(end) = find_handshake_end(buf) {
            let map = mrs_common::parse_handshake(&buf[..end])
                .map_err(|e| SourceError::Io(format!("handshake parse: {e}")))?;
            if let Some(codec) = map.get("codec") {
                log::info!(
                    "[MRS 15] server handshake: codec={codec} res={:?} fps={:?}",
                    map.get("res"),
                    map.get("fps")
                );
            }
            buf.drain(..end);
            return Ok(map);
        }
        // A stream that does not open with the magic will never produce a
        // handshake, and every byte read looking for one used to be kept: a
        // server that accepted us before it had a handshake to send (fixed on
        // that side too) left this loop buffering 8 Mbit/s forever with the
        // panel frozen. Fail, and let the reconnect get a proper preamble.
        if buf.len() >= 4 && buf[..4] != mrs_common::protocol_magic() {
            return Err(SourceError::Io("stream did not start with a handshake".into()));
        }
        if buf.len() > 64 * 1024 {
            return Err(SourceError::Io("handshake longer than 64 KiB".into()));
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk) {
            Ok(0) => return Err(SourceError::Io("connection closed during handshake".into())),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(_) => return Err(SourceError::Io("handshake read failed".into())),
        }
    }
}

/// Find the end offset of the handshake in `buf` (after the blank line).
fn find_handshake_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 4 || &buf[0..4] != mrs_common::protocol_magic() {
        return None;
    }
    // Look for "\n\n" after position 4 (the magic is followed by \n, then lines, then \n)
    for i in 4..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some(i + 2);
        }
    }
    None
}

/// Increment `reconnects` and report whether we are still under the limit.
///
/// Never gives up: the appliance now has a standby screen to sit on while the
/// Mac is away, so exiting (and waiting for the supervisor) would only lose the
/// screen's state. `reconnects` still counts, to back the delay off.
fn should_reconnect(reconnects: &mut u32) -> bool {
    *reconnects = reconnects.saturating_add(1);
    true
}

fn reconnect_delay(reconnects: u32) -> Duration {
    if reconnects > MAX_RECONNECTS {
        Duration::from_secs(5)
    } else {
        RECONNECT_DELAY
    }
}

/// Finds the server to dial. Called before every attempt, so a server that
/// moved (new DHCP lease, Bonjour name re-resolved) is followed.
pub type Resolver = Box<dyn Fn() -> Result<String, String> + Send>;

/// Main loop: resolve, connect, read handshake, create decoder, read frames.
/// Retries forever; the link state statics tell the UI which phase it is in.
fn run(
    resolve: &Resolver,
    width: usize,
    height: usize,
    buf: &mut Vec<u8>,
    tx: &FrameTx,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), SourceError> {
    let mut reconnects: u32 = 0;
    let mut decoder: Option<Box<dyn Decoder>> = None;
    let sleep = |reconnects: u32| {
        // Sleep in slices so `stop` is honoured promptly.
        let until = std::time::Instant::now() + reconnect_delay(reconnects);
        while std::time::Instant::now() < until && !stop.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
        set_link(false, false, "");
        if sleeping() {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        let server = match resolve() {
            Ok(s) => s,
            Err(e) => {
                log::warn!("no server yet: {e}");
                set_target("");
                should_reconnect(&mut reconnects);
                sleep(reconnects);
                continue;
            }
        };
        set_target(&server);

        log::info!("[MRS 13] connecting TCP to {server}");
        let mut stream = match stream_open(&server) {
            Ok(s) => {
                log::info!("[MRS 14] TCP connected");
                s
            }
            Err(e) => {
                log::warn!("connect failed: {e}");
                should_reconnect(&mut reconnects);
                sleep(reconnects);
                continue;
            }
        };

        // Clear any leftover bytes from the previous connection before handshake.
        buf.clear();

        let meta = match read_handshake(&mut *stream, buf) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("handshake failed: {e}");
                should_reconnect(&mut reconnects);
                sleep(reconnects);
                continue;
            }
        };

        // Create or reset the decoder based on the advertised codec.
        let codec = meta.get("codec").map(|s| s.as_str()).unwrap_or("raw-bgra");
        if decoder.is_none() {
            decoder = Some(make_decoder(codec, width, height)?);
            log::info!("[MRS 16] {codec} decoder ready; waiting for a keyframe");
        } else if let Some(d) = decoder.as_mut() {
            // Reset the existing decoder on reconnect (fresh decode context).
            d.close();
        }

        let is_clone = meta.get(mrs_common::txt::MODE).map(|m| m == "clone").unwrap_or(false);
        log::info!(
            "[MRS 15m] stream mode: {} (input {})",
            if is_clone { "clone" } else { "extended" },
            if is_clone { "forwarded to the Mac" } else { "not forwarded" }
        );
        note_audio_offer(&meta);
        set_link(true, is_clone, &server);
        reconnects = 0;

        let d = decoder.as_mut().expect("decoder set above");
        let outcome = read_frames(&mut *stream, buf, tx, stop, d);
        end_connection(); // the reporter lets go of its handle, so the socket closes
        set_link(false, false, "");

        match outcome {
            FrameLoopOutcome::Stopped | FrameLoopOutcome::ConsumerGone => break,
            FrameLoopOutcome::EndOfStream => {
                log::info!("[MRS 21] stream finished cleanly at the server's request");
                sleep(reconnects);
            }
            FrameLoopOutcome::Disconnected => {
                log::warn!("connection lost, reconnecting");
                should_reconnect(&mut reconnects);
                sleep(reconnects);
            }
        }
    }

    set_link(false, false, "");
    if let Some(mut d) = decoder {
        d.close();
    }
    Ok(())
}

/// Create the appropriate decoder based on the server-advertised codec.
fn make_decoder(codec: &str, width: usize, height: usize) -> Result<Box<dyn Decoder>, SourceError> {
    match codec {
        "h264-annexb" => {
            // edge264 by default where it is built, openh264 otherwise.
            //
            // Both decode the same wire format, so this is a drop-in swap
            // rather than a negotiation: the choice is a property of what the
            // build has, not of what the server offers. MRS_DECODER=openh264
            // forces the old path so the two can be compared on the same
            // appliance without a rebuild.
            //
            // `#[cfg]` rather than `cfg!`, because `cfg!` only hides the branch
            // at runtime - the code inside is still type-checked, and the
            // edge264 module does not exist without the feature.
            #[cfg(all(feature = "edge264", has_edge264))]
            {
                let want_edge =
                    std::env::var("MRS_DECODER").map(|v| v != "openh264").unwrap_or(true);
                if want_edge {
                    return Ok(Box::new(crate::decoder::edge264::Edge264Decoder::new(
                        width, height,
                    )));
                }
            }
            // PowerPC.
            #[cfg(has_avcodec)]
            if std::env::var("MRS_DECODER").map_or(true, |v| v != "openh264") {
                if let Some(d) = crate::decoder::avcodec::AvDecoder::new(width, height) {
                    return Ok(Box::new(d));
                }
            }
            Ok(Box::new(crate::decoder::annexb::AnnexBDecoder::new(width, height)))
        }
        _ => Ok(Box::new(crate::decoder::raw_bgra::RawBgraDecoder::new(
            width, height,
        ))),
    }
}

/// Report the client's measured rate to the server once a second, and its
/// brightness whenever that changes.
///
/// This is the first thing to travel client -> server, and it is what the
/// receive loop on the Mac side was added for. Until now `TCPBroadcaster`
/// never called receive, so the socket was write-only: the server could push
/// frames and the client had no way to answer. docs/PLAN.md has wanted this
/// since it identified the missing channel as the blocker on adaptive quality,
/// input and the OSD.
///
/// Kept deliberately dumb: a fixed period, no averaging, no backoff, and it
/// never blocks the frame path. A report that fails to send is dropped, since
/// the next one is a second away and a stalled report is not information.
///
/// # Why brightness is sent on change and not every second
///
/// The obvious thing, given the FPS report beside it, is to append brightness to
/// the 1 Hz record. That would be wrong, and the reason is what the server does
/// with it.
///
/// `StreamServer.setBrightness` calls `encoder?.requestKeyFrame()` on every
/// value that actually moved (StreamServer.swift:580). A brightness that is
/// re-sent unchanged is filtered out one step earlier, by
/// `BrightnessControl.set(scale:)` returning false when the value did not move
/// (Brightness.swift:110-117) - but only *after* the record has been decoded and
/// dispatched to it. So a 1 Hz resend costs a control record, a decode, and a
/// lock on the hot path, once a second, forever, to tell the server something it
/// already knows.
///
/// The value that must be re-sent is the one the server has *forgotten*. And it
/// does not forget it: `BrightnessControl` is held by `StreamServer` for the
/// life of the process, deliberately not by the encoder, which is created and
/// destroyed on every connect (Brightness.swift:77-84). The commit that added it
/// verified this by disconnecting, reconnecting and confirming nothing had to be
/// resent. So a client reconnect needs no resend either - the next server to be
/// asked already holds the value.
///
/// What that leaves is the server *restarting*, which throws the value away
/// unless the Mac app restored it from `UserDefaults`
/// (ServerController.swift:481-485). A client cannot detect that, and it does
/// not need to: the correct behaviour is to reassert the requested brightness on
/// every fresh connection, which is what the send-on-connect below does. After
/// that, only real changes travel.
fn spawn_control_reporter(
    stream: std::net::TcpStream,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    let gen = CONN_GEN.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || {
        // Writes must not sit behind a full send buffer forever if the server
        // stops reading, or this thread leaks instead of exiting on stop.
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
        // Ten-byte acks and input records: Nagle would hold each one back until the Mac has
        // acknowledged the previous.
        let _ = stream.set_nodelay(true);

        use std::io::Write;
        let send = |bytes: &[u8]| -> bool {
            let mut w = &stream;
            w.write_all(bytes).and_then(|_| w.flush()).is_ok()
        };

        if crate::bonjour::SLOW && !send(&[CONTROL_MAGIC, mrs_common::FLAG_SLOW, 0, 0, 0, 0, 0, 0, 0, 0]) {
            return;
        }

        // Once per connection, before the first tick: the server may have come
        // back with a different brightness than we last asked for, and the user
        // should not have to press a key to find out. Ten bytes, once.
        let mut sent_brightness = image_brightness_milli();
        if IMAGE_BRIGHTNESS_SET.load(std::sync::atomic::Ordering::Relaxed) {
            if !send(&control_u64(FLAG_BRIGHTNESS, sent_brightness as u64)) {
                return;
            }
            log::info!(
                "[MRS 27] image brightness {:.0}% sent to the server",
                sent_brightness as f64 / 10.0
            );
        }

        let sound = |w: u8| [CONTROL_MAGIC, mrs_common::FLAG_SOUND, 0, 0, 0, 0, 0, 0, 0, 1, w];
        let mut sent_sound = crate::audio::wanted();
        if !send(&sound(sent_sound)) {
            return;
        }

        // Acknowledgements belong to one connection: a later server restarts ts_ms at 0.
        FRAME_ACK.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut sent_ack = 0u64;
        let mut repeat = AckRepeat::default();

        let mut next = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            if stop.load(std::sync::atomic::Ordering::Relaxed)
                || CONN_GEN.load(std::sync::atomic::Ordering::Relaxed) != gen
            {
                return;
            }
            let now = std::time::Instant::now();
            let pending = take_input();
            if !pending.is_empty() {
                for chunk in pending.chunks(800) {
                    if !send(&mrs_common::input::record(chunk)) {
                        return;
                    }
                }
            }
            let wanted = crate::audio::wanted();
            if wanted != sent_sound {
                sent_sound = wanted;
                if !send(&sound(wanted)) {
                    return;
                }
            }
            for pcm in crate::audio::take_mic() {
                if !send(&audio_record(&pcm)) {
                    return;
                }
            }
            let ack = FRAME_ACK.load(std::sync::atomic::Ordering::Relaxed);
            if ack != sent_ack && ack != 0 {
                sent_ack = ack;
                repeat = AckRepeat::after(now);
                if !send(&control_u64(FLAG_FRAME_ACK, ack & 0xffff_ffff)) {
                    return;
                }
            } else if repeat.due(now) && !send(&control_u64(FLAG_FRAME_ACK, sent_ack & 0xffff_ffff)) {
                return;
            }
            if now < next {
                // Woken by input and by every decoded frame. This was a 4 ms sleep, which at
                // the kernel's HZ=100 is 10-20 ms: added to every ack (the Mac holds the next
                // frame for it) and every key, for 100 wakeups a second on an idle screen.
                // The microphone queue has no wakeup; `stop` and a new connection are
                // noticed within the quarter second.
                let max = if crate::audio::mic_on() { 10 } else { 250 };
                wait_for_report((next - now).min(Duration::from_millis(max)).min(repeat.wait(now)));
                continue;
            }
            next = now + std::time::Duration::from_secs(1);

            // Frames actually presented in the last second. Deliberately not
            // `take_report`, which resets the decode counters - see the note
            // there. The server only needs how fast we are actually showing
            // things, which is what got presented.
            let fps = crate::timing::take_rendered() as f64;
            let millifps = (fps.max(0.0) * 1000.0).min(u64::MAX as f64) as u64;

            let mut out = control_u64(FLAG_CLIENT_FPS, millifps);
            // Only when it moved. See the note above for why this is not
            // unconditional: the server asks for a keyframe on a real change,
            // and re-sending an unchanged value would ask for one every second.
            let wanted = image_brightness_milli();
            if wanted != sent_brightness {
                out.extend_from_slice(&control_u64(FLAG_BRIGHTNESS, wanted as u64));
                sent_brightness = wanted;
                log::info!(
                    "[MRS 27] image brightness -> {:.0}%",
                    wanted as f64 / 10.0
                );
            }

            if !send(&out) {
                // The server has gone. The read loop will notice too; no point
                // reporting anything further.
                return;
            }
        }
    });
}

/// Read the socket until the connection drops, `stop` is set, or the channel
/// receiver has been dropped, decoding what arrives on the way.
///
/// Three stages on this one thread: pull bytes off the socket, parse the buffer
/// into a bounded batch of records, decode the batch in order. The stages are
/// separate functions because they are separate decisions, and splitting them is
/// the whole of the refactor: the decoder and the socket no longer share a
/// body, they share a batch. What they deliberately do *not* get is a thread
/// each - the note at the top of this file is the argument for that, and it
/// comes down to the queue being the kernel's either way.
fn read_frames(
    stream: &mut dyn Read,
    buf: &mut Vec<u8>,
    tx: &FrameTx,
    stop: &Arc<std::sync::atomic::AtomicBool>,
    decoder: &mut Box<dyn Decoder>,
) -> FrameLoopOutcome {
    // Allocated once and reused for the life of the connection. Neither grows
    // in the steady state.
    let mut inbox = Inbox::new(&std::mem::take(buf));
    let mut batch: Vec<Record> = Vec::with_capacity(MAX_BATCH_RECORDS);
    // The clock is a system call on NetBSD, 1.6 us on a G4: read twice a round, not five times.
    let mut idle_since = std::time::Instant::now();

    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return FrameLoopOutcome::Stopped;
        }
        if sleeping() {
            log::info!("[MRS 32] asleep (lid closed): dropping the stream");
            return FrameLoopOutcome::Disconnected;
        }
        // Stage 1: the socket. Timed, because the question this refactor is
        // about - is the reader thread busy or waiting - has exactly one honest
        // answer and it is this number. A read that blocks for most of its life
        // is the reader waiting on the Mac, which no amount of threading fixes.
        let received;
        match stream.read(inbox.space()) {
            Ok(0) => return FrameLoopOutcome::Disconnected,
            Ok(n) => {
                received = std::time::Instant::now();
                crate::timing::record_socket_read((received - idle_since).as_nanos() as u64);
                if let Ok(mut t) = LAST_RECEIVED.lock() {
                    *t = Some(received);
                }
                inbox.came(n);
            }
            Err(e) => {
                use std::io::ErrorKind;
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                    log::warn!(
                        "no data for {READ_TIMEOUT:?}; treating the peer as gone"
                    );
                }
                return FrameLoopOutcome::Disconnected;
            }
        }

        // Stage 2: parse. Index every record the buffer holds, without moving
        // the bytes - the batch is a list of ranges into it, not a copy of
        // it, so there is no per-frame allocation between two reads any more.
        let parsed = scan_records(inbox.bytes(), &mut batch);

        // Stage 3: decode, in arrival order, straight out of the read buffer,
        // and hand each picture to the display. This is the only place a frame
        // is decoded and the only place one is dropped, and neither is changed
        // by the split - the reference chain is as intact here as it was when
        // this ran inline between two `drain`s.
        let consumer_gone = dispatch_batch(&batch, inbox.beyond(), tx, decoder).is_err();
        idle_since = std::time::Instant::now();
        crate::timing::record_dispatch((idle_since - received).as_nanos() as u64);

        inbox.used(parsed.consumed);

        if consumer_gone {
            return FrameLoopOutcome::ConsumerGone;
        }

        match parsed.scan {
            Scan::Batch => {}
            Scan::EndOfStream => {
                log::info!("[MRS 20] server ended the stream on purpose");
                return FrameLoopOutcome::EndOfStream;
            }
            // The records ahead of the bad one have already been decoded, which
            // is what the old inline loop did: it decoded as it walked the
            // buffer and bailed on the record it could not parse.
            Scan::Disconnected(why) => {
                log::warn!("unparseable stream: {why}");
                return FrameLoopOutcome::Disconnected;
            }
        }
    }
}

/// One complete frame record, as a range into the read buffer.
///
/// Deliberately not an owned `Vec<u8>`. The payload used to be copied out of
/// the buffer with `to_vec()` so the buffer could be drained before the decode
/// - an allocation and a whole-frame memcpy per frame, on the one thread whose
/// only job is to make the next `read()` happen sooner. The batch is decoded in
/// place instead.
#[derive(Clone, Copy)]
struct Record {
    /// First byte of the payload, i.e. just past the header.
    start: usize,
    /// One past the last byte of the payload.
    end: usize,
    key: bool,
    ts_ms: u32,
}

/// What one pass over the buffer found.
struct Parsed {
    /// Bytes at the front of the buffer that are finished with once the batch has been decoded:
    /// the records are indices into it.
    consumed: usize,
    /// Where parsing stopped. Whatever it is, the records indexed *before* it
    /// are real and still get decoded - which is what the old inline loop did,
    /// and what keeps a frame from vanishing because the record after it was
    /// bad.
    scan: Scan,
}

/// What parsing found at the point it stopped.
enum Scan {
    /// Everything in the buffer has been indexed. More may arrive.
    Batch,
    /// The server said it was stopping. The end-of-stream control record is
    /// counted as consumed; the frames before it are in the batch and still get
    /// decoded, exactly as they used to be.
    EndOfStream,
    /// Not parseable, and not worth buffering to find out why.
    Disconnected(&'static str),
}

/// Stage 2: index every complete record in `buf`.
///
/// Consumes only a whole-record prefix and does not touch `buf`: the payloads
/// stay where the socket put them, and the batch is a list of ranges into them.
/// A partial record at the end is left alone for the next read.
fn scan_records(buf: &[u8], records: &mut Vec<Record>) -> Parsed {
    records.clear();
    let mut consumed = 0usize;

    let scan = loop {
        let header = match peek_frame_header(&buf[consumed..]) {
            Ok(Some(h)) => h,
            // Not even a header yet: a partial record, or the tail of one.
            Ok(None) => break Scan::Batch,
            Err(e) => break Scan::Disconnected(e),
        };
        let total = mrs_common::FRAME_HEADER_LEN + header.len as usize;
        // The bound from the wire, not from us - see MAX_RECORD_BYTES. This is
        // the only check standing between a bad length field and a read buffer
        // that grows until the process dies.
        if total > MAX_RECORD_BYTES {
            break Scan::Disconnected("record claims more than MAX_RECORD_BYTES");
        }
        if buf.len() - consumed < total {
            break Scan::Batch;
        }
        if records.len() == MAX_BATCH_RECORDS {
            // Enough for one pass. The rest stays in the buffer, in order, and
            // is picked up next time - a limit on batching, not on the stream.
            break Scan::Batch;
        }
        let start = consumed + mrs_common::FRAME_HEADER_LEN;
        let end = consumed + total;
        consumed += total;

        // peek_frame_header accepts both magics and reports which it saw. A
        // control record carries no payload: it either says the server is
        // stopping or that nothing has changed, and neither is a frame.
        if header.magic == mrs_common::AUDIO_MAGIC {
            crate::audio::play(header.flags.0, &buf[start..end]);
            continue;
        }
        if header.magic == CONTROL_MAGIC {
            CONTROLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if header.flags.is_end_of_stream() {
                break Scan::EndOfStream;
            }
            if header.flags.0 == mrs_common::FLAG_WANT {
                let want = buf[start..end].first().copied().unwrap_or(0);
                MIC_WANTED.store(want & mrs_common::WANT_MIC != 0, std::sync::atomic::Ordering::Relaxed);
                sync_audio();
                continue;
            }
            // The Mac says whether this stream is a clone of a real display (input may
            // drive it) or an extended one, and may change its mind at any time.
            if header.flags.0 & mrs_common::FLAG_MODE_CLONE != 0 {
                LINK_CLONE.store(true, std::sync::atomic::Ordering::Relaxed);
                sync_audio();
                log::info!("[MRS 15m] stream is now a clone: input is forwarded to the Mac");
            } else if header.flags.0 & mrs_common::FLAG_MODE_EXTENDED != 0 {
                LINK_CLONE.store(false, std::sync::atomic::Ordering::Relaxed);
                sync_audio();
                log::info!("[MRS 15m] stream is now an extended display: input is not forwarded");
            }
            continue;
        }
        PARSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        records.push(Record {
            start,
            end,
            key: header.flags.0 & FLAG_KEYFRAME != 0,
            ts_ms: header.ts_ms,
        });
    };

    Parsed { consumed, scan }
}

/// Stage 3: decode a batch, in arrival order, and hand the pictures over.
///
/// The only place in the client where a frame is dropped, and it drops only
/// where dropping is safe: a decoded picture the display has not reached yet,
/// never an encoded one the decoder has not seen. The reference chain is
/// therefore intact for every frame in the batch, which is the property the
/// whole pipeline is built around.
///
/// `Err` means the display is gone; the caller turns that into ConsumerGone and
/// stops, because there is nothing left to decode for.
fn dispatch_batch(
    records: &[Record],
    buf: &[u8],
    tx: &FrameTx,
    decoder: &mut Box<dyn Decoder>,
) -> Result<(), ()> {
    for r in records {
        // Age check, and it is a *count* and nothing else.
        //
        // This used to skip the decode, and it was the single worst bug in the
        // client. H.264 is inter-frame coded: a P-frame is a set of
        // differences against the picture before it. Drop that picture and
        // every frame up to the next IDR has lost its reference, so the
        // decoder cannot produce a picture for any of them - it reports
        // dsRefLost and then errors on everything after that until an IDR
        // arrives again.
        //
        // It looked harmless, and the counters actively hid it: the frames
        // were dropped *before* decode, so nothing downstream ever saw them,
        // and the log showed a healthy decode rate on the frames that did
        // survive. Measured, same decoder, same encoder, same link:
        //
        //     late-drop on     217 access units ->  24 frames, 192 errors
        //     late-drop off     60 access units ->  59 frames,   0 errors
        //
        // Latency is not lost by not doing this, because it is handled where
        // it can be handled safely: `tx` is a depth-1 latest-wins slot.
        // The display is handed the newest decoded frame, anything it has not
        // reached yet is discarded *after* decoding, and a frame is never shown
        // late. The count is still taken, because "would have been stale" is
        // the only number that says whether this pipeline is keeping up.
        let age = frame_age_ms(r.ts_ms);
        if age > late_ms() {
            crate::timing::record_late();
        }
        if age > crate::timing::LAGGED_MS {
            crate::timing::record_lagged();
        }

        DISPATCHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Timed inside the decoder, by outcome - see the note there.
        match decoder.decode_in(buf, r.start..r.end, r.key) {
            Ok(Some(f)) => {
                // try_send, never send: a full slot means the display is
                // behind, and blocking here would make the socket back up and
                // add latency at the network layer too.
                // Latest wins: an older picture the display has not reached
                // yet is replaced, and that is the one counted as dropped.
                match tx.put(Ok(f)) {
                    Ok(false) => {}
                    Ok(true) => crate::timing::record_drop(),
                    Err(()) => return Err(()),
                }
            }
            Ok(None) => {}
            Err(_) => {}
        }
        // Whatever the outcome, the decoder is done with this frame.
        FRAME_ACK.store(r.ts_ms as u64 | 1 << 32, std::sync::atomic::Ordering::Relaxed);
        wake_reporter();
    }
    Ok(())
}

impl Source for RemoteSource {
    fn next(&mut self) -> Result<Option<RgbFrame>, SourceError> {
        frame_from(self.rx.recv(None))
    }

    fn next_within(&mut self, wait: Duration) -> Result<Option<RgbFrame>, SourceError> {
        frame_from(self.rx.recv(Some(wait)))
    }

    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn close(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.join.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

fn stream_open(server: &str) -> Result<Box<dyn Read + Send>, String> {
    let (host, port) = split_host_port(server);
    let stream = std::net::TcpStream::connect((host.as_str(), port)).map_err(|e| e.to_string())?;
    // A hung read is indistinguishable from a slow one, so bound it.
    if let Err(e) = stream.set_read_timeout(Some(READ_TIMEOUT)) {
        log::warn!("could not set read timeout: {e}");
    }

    // Start reporting on a second handle. The read half is handed on as a
    // bare `dyn Read`, which has no try_clone and no write side at all, so the
    // reporter has to be started here while the TcpStream is still in hand -
    // which is why it is not next to the read_frames() call like the push
    // path's is. The two handles are separate dup()s of the same socket, so
    // writes from this thread never race the reader for the socket itself.
    if let Ok(writer) = stream.try_clone() {
        // A stop flag the client does not currently flip: this thread runs
        // for the process lifetime. It writes once a second and returns the
        // moment the socket breaks, so the only cost of not wiring stop here is
        // a thread that outlives a reconnection until the socket dies with it.
        // Wiring the real stop flag is a small follow-up, and faking one would
        // mean pretending the thread is bounded when it is not.
        spawn_control_reporter(writer, Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        ));
        log::info!("[MRS 26] client control channel open (reporting every second)");
    }

    Ok(Box::new(stream))
}

fn split_host_port(server: &str) -> (String, u16) {
    if let Some((h, p)) = server.split_once(':') {
        (h.to_string(), p.parse::<u16>().unwrap_or(0))
    } else {
        (server.to_string(), 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lateness_follows_the_clocks_apart_but_sees_a_late_frame() {
        let mut o = Offset::new();
        let mut late = 0;
        // Two hours at 60 fps, this clock 50 ppm fast: 360 ms apart at the end.
        for n in 0..432_000i64 {
            let sent = n * 1000 / 60;
            let now = 5_000 + sent + sent * 50 / 1_000_000;
            late = late.max(o.age(now, sent as u32));
        }
        assert!(late <= 5, "drift read as {late} ms");
        assert!((80..=85).contains(&o.age(5_000 + 7_200_000 + 360 + 80, 7_200_000)));
    }

    /// Wire bytes for one frame record, the way the server writes them.
    fn rec(flags: u8, ts_ms: u32, payload: &[u8]) -> Vec<u8> {
        mrs_common::Frame::new(mrs_common::Flags(flags), ts_ms, payload.to_vec()).to_vec()
    }

    /// Wire bytes for one control record. `Frame::encode` always writes the
    /// frame magic, and a control record is the same ten bytes with the other
    /// one, so this is spelled out rather than borrowed.
    fn control(flags: u8, ts_ms: u32) -> Vec<u8> {
        let mut v = vec![mrs_common::CONTROL_MAGIC, flags];
        v.extend_from_slice(&ts_ms.to_be_bytes());
        v.extend_from_slice(&0u32.to_be_bytes());
        v
    }

    // -----------------------------------------------------------------------
    // The brightness record, checked against the Swift side field by field.
    //
    // The server side is `TCPBroadcaster.drainControlRecords` +
    // `handle(controlFlags:payload:)`, and every one of these assertions is
    // traceable to a line there. A brightness control that is silently
    // classified `.unhandled` would look exactly like a brightness control
    // that does nothing, which is why this is pinned rather than eyeballed.
    // -----------------------------------------------------------------------

    /// The magic must be 'E'. `drainControlRecords` returns without consuming
    /// anything for any other magic (TCPBroadcaster.swift:192-198), so a 'F'
    /// here would drop the whole buffer and the server would never see the
    /// brightness at all.
    #[test]
    fn brightness_record_starts_with_the_control_magic() {
        let r = control_u64(FLAG_BRIGHTNESS, 500);
        assert_eq!(r[0], mrs_common::CONTROL_MAGIC);
        assert_eq!(r[0], 0x45);
        assert_eq!(r[0], b'E');
    }

    /// The flag bit, against `Wire.flagBrightness` (WireProtocol.swift:25).
    #[test]
    fn brightness_record_carries_flag_brightness() {
        let r = control_u64(FLAG_BRIGHTNESS, 500);
        assert_eq!(FLAG_BRIGHTNESS, 0x20);
        assert_eq!(r[1], 0x20);
        // And it must not collide with the flags the server tests first, or the
        // record would be classified as one of those instead. `handle` checks
        // flagUnchanged, then flagClientFPS, then flagBrightness, in that order.
        assert_eq!(r[1] & mrs_common::FLAG_UNCHANGED, 0);
        assert_eq!(r[1] & FLAG_CLIENT_FPS, 0);
        assert_ne!(FLAG_BRIGHTNESS, mrs_common::FLAG_UNCHANGED);
        assert_ne!(FLAG_BRIGHTNESS, FLAG_CLIENT_FPS);
    }

    /// `handle` will only decode the payload `if payload.count == 8`
    /// (TCPBroadcaster.swift:231). The length field at bytes 6..10 is what the
    /// server uses to slice the payload off, so the two have to agree with each
    /// other and with the eight bytes actually written - a mismatch here is the
    /// difference between a working control and a silent `.unhandled`.
    #[test]
    fn brightness_record_length_matches_the_payload_it_declares() {
        for milli in [0u32, 1, 250, 500, 625, 999, 1000] {
            let r = control_u64(FLAG_BRIGHTNESS, milli as u64);
            let declared = u32::from_be_bytes(r[6..10].try_into().unwrap());
            assert_eq!(declared, 8, "declared length for {milli}");
            assert_eq!(&r[6..10], &8u32.to_be_bytes(), "length field for {milli}");
            assert_eq!(
                r.len(),
                mrs_common::FRAME_HEADER_LEN + declared as usize,
                "total record length for {milli}"
            );
            // The eight payload bytes are the value itself, big-endian.
            assert_eq!(&r[10..], &(milli as u64).to_be_bytes(), "payload for {milli}");
        }
    }

    /// Big-endian, and the value the server recovers by folding the eight bytes
    /// left (`bits = (bits << 8) | byte`) then dividing by 1000
    /// (TCPBroadcaster.swift:235-237).
    ///
    /// The decode is reimplemented here from that loop rather than using
    /// `u64::from_be_bytes`, so the test fails if the two ever disagree about
    /// which end is which - which is the mistake this encoding is most likely
    /// to acquire.
    #[test]
    fn the_last_acknowledgement_is_repeated_and_then_it_is_quiet() {
        let t = std::time::Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut r = AckRepeat::after(t);
        assert!(!r.due(ms(33)), "the next frame is there by then");
        assert_eq!(r.wait(ms(33)), Duration::from_millis(17));
        let at: Vec<u64> = (0..2000).filter(|&n| r.due(ms(n))).collect();
        assert_eq!(at, [50, 100, 150, 200, 250]);
        assert_eq!(r.wait(ms(2000)), Duration::MAX);
        assert_eq!(AckRepeat::default().wait(t), Duration::MAX);
    }

    #[test]
    fn brightness_payload_is_the_big_endian_u64_the_server_folds_back() {
        for (scale, expect) in [
            (0.0f64, 0u64),
            (0.001, 1),
            (0.4, 400),
            (0.5, 500),
            (0.625, 625),
            (0.75, 750),
            (1.0, 1000),
        ] {
            let r = brightness_record(scale);
            assert_eq!(r[1], FLAG_BRIGHTNESS);
            // The server's own decode, transcribed.
            let mut bits: u64 = 0;
            for byte in &r[10..18] {
                bits = (bits << 8) | *byte as u64;
            }
            assert_eq!(bits, expect, "wire value for {scale}");
            assert_eq!(bits as f64 / 1000.0, scale, "round trip for {scale}");
        }
    }

    /// Out-of-range input clamps instead of being rejected or wrapping, matching
    /// `StreamServer.setBrightness`. A
    /// brightness key that walks off the end should stop at the end.
    #[test]
    fn brightness_clamps_rather_than_wrapping() {
        assert_eq!(set_image_brightness(-1.0), 0);
        assert_eq!(set_image_brightness(0.0), 0);
        assert_eq!(set_image_brightness(1.0), 1000);
        assert_eq!(set_image_brightness(9.0), MAX_BRIGHTNESS_MILLI);
        // Not representable as a double, and not producible by a key press.
        // Clamping to full is the documented default rather than a guess.
        assert_eq!(set_image_brightness(f64::NAN), FULL_BRIGHTNESS_MILLI);
        assert_eq!(set_image_brightness(f64::INFINITY), FULL_BRIGHTNESS_MILLI);
        // Leave the process default in place for anything that runs after.
        assert_eq!(set_image_brightness(1.0), FULL_BRIGHTNESS_MILLI);
    }

    /// The remembered value and the sent value are the same number, because
    /// there is one place the value is rounded and everything else reads it.
    #[test]
    fn the_stored_value_is_the_value_that_would_be_sent() {
        set_image_brightness(0.4);
        let stored = image_brightness_milli();
        let r = brightness_record(0.4);
        let mut bits: u64 = 0;
        for byte in &r[10..18] {
            bits = (bits << 8) | *byte as u64;
        }
        assert_eq!(bits as u32, stored);
    }

    /// A brightness record and an FPS record are the same shape, so the server
    /// treats them identically up to the flag. Asserted because the FPS report
    /// is the thing that already works, and it is the reference this encoder
    /// replaced.
    #[test]
    fn brightness_and_fps_records_differ_only_in_the_flag() {
        let fps = control_u64(FLAG_CLIENT_FPS, 30500);
        let bri = control_u64(FLAG_BRIGHTNESS, 30500);
        assert_eq!(fps.len(), bri.len());
        assert_eq!(fps[0], bri[0]);
        assert_eq!(&fps[2..], &bri[2..]);
        assert_ne!(fps[1], bri[1]);
    }

    /// The record parses as a whole frame header, which is the only thing the
    /// server's receive loop does before dispatching: it peeks ten bytes and
    /// slices the payload by the declared length.
    #[test]
    fn brightness_record_parses_as_a_control_header() {
        let r = brightness_record(0.625);
        let hdr = peek_frame_header(&r).expect("valid header").expect("complete");
        assert_eq!(hdr.magic, mrs_common::CONTROL_MAGIC);
        assert_eq!(hdr.flags.0, FLAG_BRIGHTNESS);
        assert_eq!(hdr.len, 8);
        // ts_ms is unused in this direction and written as zero; the server
        // never reads it for a control record.
        assert_eq!(hdr.ts_ms, 0);
    }

    /// The payloads the batch indexes, read back out of the buffer. This is the
    /// property the whole in-place design rests on: a `Record` must still point
    /// at its payload after the scan, which is why the drain happens after the
    /// decode and not inside the scan.
    fn payloads(records: &[Record], buf: &[u8]) -> Vec<Vec<u8>> {
        records.iter().map(|r| buf[r.start..r.end].to_vec()).collect()
    }

    /// One pass of the reader: scan, decode what it found, then drain. Returns
    /// the payloads in the order they were decoded, which is the order they
    /// arrived.
    fn pass(buf: &mut Vec<u8>, batch: &mut Vec<Record>) -> (Vec<Vec<u8>>, Scan) {
        let parsed = scan_records(buf, batch);
        let out = payloads(batch, buf);
        if parsed.consumed > 0 {
            buf.drain(..parsed.consumed);
        }
        (out, parsed.scan)
    }

    /// Whatever the sizes of the pieces, the bytes come out as they went in, with room behind them.
    #[test]
    fn inbox_keeps_every_byte() {
        let all: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        for (step, piece) in [(READ_CHUNK, 100_000), (1448, 11_000), (77_777, 1_000_000)] {
            let mut inbox = Inbox::new(&all[..5]);
            let (mut sent, mut got) = (5, Vec::new());
            while got.len() < all.len() {
                let n = step.min(all.len() - sent);
                inbox.space()[..n].copy_from_slice(&all[sent..sent + n]);
                inbox.came(n);
                sent += n;
                assert!(inbox.beyond().len() >= inbox.bytes().len() + crate::decoder::ROOM);
                while inbox.bytes().len() >= piece || (sent == all.len() && !inbox.bytes().is_empty()) {
                    let n = piece.min(inbox.bytes().len());
                    got.extend_from_slice(&inbox.bytes()[..n]);
                    inbox.used(n);
                }
            }
            assert!(got == all);
        }
    }

    /// Records arrive in order, with the right flags and timestamps, and the
    /// buffer is left holding only what did not fit.
    #[test]
    fn parses_in_order_and_keeps_the_tail() {
        let mut buf = Vec::new();
        buf.extend(rec(mrs_common::FLAG_KEYFRAME, 100, b"one"));
        buf.extend(rec(0, 200, b"two"));
        // A record that has only half arrived.
        let partial = rec(mrs_common::FLAG_KEYFRAME, 300, b"three");
        buf.extend_from_slice(&partial[..partial.len() - 2]);

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out, vec![b"one".to_vec(), b"two".to_vec()]);
        assert!(batch[0].key);
        assert!(!batch[1].key);
        assert_eq!((batch[0].ts_ms, batch[1].ts_ms), (100, 200));
        assert_eq!(buf, partial[..partial.len() - 2]);

        // The rest of it arrives, and the record is picked up as it was.
        buf.extend_from_slice(&partial[partial.len() - 2..]);
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out, vec![b"three".to_vec()]);
        assert!(buf.is_empty());
    }

    /// A control record is not a frame: it is counted and stepped over, and
    /// the frames around it are unaffected.
    #[test]
    fn steps_over_control_records() {
        let mut buf = Vec::new();
        buf.extend(rec(0, 1, b"a"));
        buf.extend(control(mrs_common::FLAG_UNCHANGED, 2));
        buf.extend(rec(0, 3, b"b"));

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out, vec![b"a".to_vec(), b"b".to_vec()]);
        assert!(buf.is_empty());
    }

    /// End of stream keeps the frames that came before it. The old inline loop
    /// decoded them on the way past, and losing one now would put a visible gap
    /// at the end of every recording.
    #[test]
    fn end_of_stream_keeps_the_frames_before_it() {
        let mut buf = Vec::new();
        buf.extend(rec(0, 1, b"a"));
        buf.extend(control(mrs_common::FLAG_END_OF_STREAM, 2));

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::EndOfStream));
        assert_eq!(out, vec![b"a".to_vec()]);
        assert!(buf.is_empty());
    }

    /// The batch cap is a cap on batching, not on the stream: what did not fit
    /// is still in the buffer, still in order, and still gets decoded.
    #[test]
    fn batch_cap_defers_rather_than_drops() {
        let n = MAX_BATCH_RECORDS as u32;
        let mut buf = Vec::new();
        for i in 0..(n + 3) {
            buf.extend(rec(0, i, &[i as u8]));
        }

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out.len(), MAX_BATCH_RECORDS);
        assert_eq!(out[0], vec![0u8]);
        assert_eq!(out[MAX_BATCH_RECORDS - 1], vec![n as u8 - 1]);
        assert_eq!(batch[0].ts_ms, 0);
        assert_eq!(batch[MAX_BATCH_RECORDS - 1].ts_ms, n - 1);

        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out, vec![vec![n as u8], vec![n as u8 + 1], vec![n as u8 + 2]]);
        assert!(buf.is_empty());
    }

    /// A length field from the wire is not trusted, and nothing is buffered
    /// waiting to find out whether it was telling the truth.
    #[test]
    fn rejects_an_impossible_length_without_buffering_it() {
        let mut buf = vec![mrs_common::FRAME_MAGIC, 0, 0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF];
        let before = buf.clone();

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Disconnected(_)));
        assert!(out.is_empty());
        assert_eq!(buf, before);
    }

    /// A record that is merely large is not a broken one: 1 MiB is well inside
    /// the bound and has to parse, or the bound is in the wrong place.
    #[test]
    fn accepts_a_large_but_legal_record() {
        let payload = vec![7u8; 1024 * 1024];
        let mut buf = rec(mrs_common::FLAG_KEYFRAME, 7, &payload);
        let last = buf.pop().expect("non-empty record");

        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert!(out.is_empty(), "a truncated record is not a record yet");

        buf.push(last);
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Batch));
        assert_eq!(out, vec![payload]);
        assert!(buf.is_empty());
    }

    /// Garbage is refused, and so is everything after it - we do not go looking
    /// for a resynchronisation point, because there is not one.
    #[test]
    fn refuses_garbage() {
        let mut buf = vec![0xFFu8; 32];
        let mut batch = Vec::new();
        let (out, scan) = pass(&mut buf, &mut batch);
        assert!(matches!(scan, Scan::Disconnected(_)));
        assert!(out.is_empty());
    }

    /// The buffer cannot be walked off the end, whatever the wire says. A
    /// header that claims a short record in a long buffer, and a buffer that
    /// stops mid-record, are both ordinary states and neither may read past it.
    #[test]
    fn never_indexes_past_the_buffer() {
        let mut batch = Vec::new();

        // A zero-length record, repeated: legal, useless, and the fastest way
        // to make the batch limit bite.
        let mut buf = Vec::new();
        for _ in 0..200 {
            buf.extend(rec(0, 1, b""));
        }
        let mut seen = 0;
        while !buf.is_empty() {
            let (out, scan) = pass(&mut buf, &mut batch);
            assert!(matches!(scan, Scan::Batch));
            seen += out.len();
            assert!(batch.len() <= MAX_BATCH_RECORDS);
        }
        assert_eq!(seen, 200);
    }
}
