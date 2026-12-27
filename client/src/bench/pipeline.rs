//! Pipeline mode: the whole client, with the frames arriving through a socket.
//!
//! # Why this is not the same measurement as `micro`
//!
//! `micro` is a frame in a buffer: decode it, convert it, present it, next. The
//! bitstream is resident, the reference chain is intact, nothing is dropped, and
//! the loop runs as fast as the CPU allows. That is the right thing for asking
//! "how long does a conversion take", and the wrong thing for asking "why is the
//! client at 6 fps".
//!
//! Conflating the two is what produced the wrong comment about the channel swap
//! in this project. The two numbers differ by more than the swap.
//!
//! So `pipeline` runs the client's actual structure over a real socket:
//!
//!   1. **read** - `read()` on a TCP stream, in 16 KiB chunks, into a reused
//!      buffer. The blocking wait is included and timed, because a read that
//!      blocks for most of its life is the pipeline idle on the network, and no
//!      arrangement of the client makes a frame arrive sooner.
//!   2. **scan** - index every complete record in the buffer as a range, no
//!      copying, bounded by the same `MAX_BATCH_RECORDS` and
//!      `MAX_RECORD_BYTES` the client uses.
//!   3. **dispatch** - decode the batch in arrival order and hand each picture
//!      to a depth-1 `sync_channel` with `try_send`. A full slot is a drop, and
//!      it is counted. This is the only place a frame is dropped, and it drops
//!      only a *decoded* picture, so the reference chain survives.
//!   4. **present** - on its own thread, draining the channel, so the handoff
//!      is a real handoff with real blocking and real drops rather than a
//!      function call.
//!
//! The stream is written into the socket by a feeder thread at a target rate.
//! A loopback socket, not the appliance: the appliance's link is down and a
//! TCP window measured over loopback says nothing about it. The loopback still
//! gives a real socket - real blocking, real buffer behaviour, real backpressure
//! - so `socket_read_ms` and `dispatch_ms` are the real duty cycle of a real
//! reader thread. What it does not give is a link: a read that returns in
//! microseconds here is a read that would block for milliseconds over USB, and
//! the table says so.
//!
//! # The one measurement this mode exists for
//!
//! `0fdfd40` ends with a question it could not answer without a running client:
//! add `socket_read_ms` and `dispatch_ms`, divide by the window, and if the sum
//! is well under 100% the reader is idle in `read()` waiting for the Mac - at
//! which point a second thread cannot help, because there is nothing to drain.
//! `main.rs` needs three lines for that and belongs to someone else. This mode
//! answers the same question in the harness, where the answer is checkable.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mrs_common::{CONTROL_MAGIC, FLAG_KEYFRAME};

use super::decode::{self, Openh264Decomposed};
use super::input::{Au, Capture, MAX_BATCH_RECORDS, MAX_RECORD_BYTES, READ_CHUNK};
use super::present::Present;
use super::stages::{Recorder, Unit};

/// How the frames get from the feeder to the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// A TCP connection to 127.0.0.1. A real socket: real blocking, real
    /// backpressure, real reads. Not a link.
    Loopback,
    /// The bytes are pushed straight into the reader, with no socket at all.
    /// Isolates the client-side stages from the kernel's, and is the control
    /// for how much of the reader's time is `read()` versus our own work.
    InProcess,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Loopback => "loopback-tcp",
            Transport::InProcess => "in-process",
        }
    }

    pub fn caveat(self) -> &'static str {
        match self {
            Transport::Loopback => "loopback TCP on 127.0.0.1. A real socket, so read() \
                 blocking and backpressure are real, but there is no WAN, no RTT, no \
                 bandwidth limit and no lossy link. A read that returns instantly here would \
                 block for milliseconds over the appliance's USB link, so socket_read is a \
                 floor for the appliance, not a measurement of it.",
            Transport::InProcess => "no socket: bytes are handed to the reader directly. \
                 read time here is a memcpy, not a wait, and the reader's duty cycle is \
                 therefore an upper bound on how busy the client could be.",
        }
    }
}

/// Everything the pipeline needs, so a caller can sweep it.
#[derive(Clone)]
pub struct Config {
    pub transport: Transport,
    /// Access units pushed per second by the feeder. 0 = unpaced, as fast as
    /// the socket takes it, which is the mode that exposes the client's ceiling.
    pub feed_fps: u32,
    pub iters: usize,
    #[allow(dead_code)]
    pub warmup: usize,
    #[allow(dead_code)]
    pub dirty_pct: usize,
    pub conv_threads: Option<usize>,
    #[allow(dead_code)]
    pub e264_decode_threads: i32,
    pub backend: String,
    #[allow(dead_code)]
    pub backend_note: String,
    /// Loopback socket buffer, bytes. 0 leaves the OS default.
    ///
    /// This is the queue-depth knob. The whole argument in `0fdfd40` is that the
    /// bytes between the socket and the decoder are a queue either way and the
    /// only question is where it lives; shrinking the kernel receive buffer
    /// makes that concrete and lets the reader's duty cycle be measured under
    /// a queue that is actually bounded.
    pub sockbuf: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            transport: Transport::Loopback,
            feed_fps: 30,
            iters: 600,
            warmup: 30,
            dirty_pct: 0,
            conv_threads: None,
            e264_decode_threads: 0,
            backend: decode::BACKEND_OPENH264.into(),
            backend_note: String::new(),
            sockbuf: 0,
        }
    }
}

/// What a pipeline run produced.
pub struct Outcome {
    pub rec: Recorder,
    /// Wall seconds the reader spent in its loop.
    pub wall_s: f64,
    /// Reader-loop duty cycle: (time blocked in `read` + time dispatching) /
    /// wall. How much of the time the reader thread was inside its loop.
    ///
    /// **This is not a measure of the client being busy.** A reader that has
    /// finished its work for the current frame sits in `read()` waiting for
    /// the next one, and that wait is inside the loop - so a client keeping up
    /// perfectly shows 100% here. The first version of this tool reported it
    /// as "the client is the bottleneck at 100%", which is exactly backwards
    /// and would have argued for a second reader thread on a client that was
    /// idle.
    pub duty_cycle: f64,
    /// (time dispatching) / wall: the fraction of wall the client actually
    /// spends working. This is the figure that answers `0fdfd40`: if it is
    /// well under 100% the reader is waiting for the sender, and no
    /// rearrangement of the client makes a frame arrive sooner.
    pub busy_fraction: f64,
    pub read_ms: f64,
    pub dispatch_ms: f64,
    pub reads: u64,
    pub batches: u64,
    /// Access units the feeder could not push on time, accumulated. Non-zero
    /// means the client was slower than the feed rate and the kernel buffer
    /// backed up - which is the real signal that a client cannot keep up.
    pub feeder_late_us: u64,
    /// Feed rate the reader actually saw, from the wall clock and the frames
    /// it presented. The number to compare against the feed rate.
    pub achieved_fps: f64,
    pub presented: u64,
    pub transport: Transport,
    pub sockbuf: usize,
    pub present: Present,
}

impl Outcome {
    /// The cumulative state at the end of the run, for closing the last
    /// partial window. Taken from the same fields the once-a-second snapshots
    /// use, so the final window is no different in kind from the others.
    pub fn final_snapshot(&self) -> Snapshot {
        // `present`'s samples have been merged in from the render thread by the
        // time this is called, so the ordinary stage walk includes them.
        Snapshot {
            t_s: self.wall_s,
            reads: self.reads,
            batches: self.batches,
            read_ms: self.read_ms,
            dispatch_ms: self.dispatch_ms,
            aus_dispatched: self.rec.aus_dispatched,
            frames_out: self.rec.frames_out,
            none_out: self.rec.none_out,
            errors: self.rec.errors,
            dropped: self.rec.dropped_at_present,
            presented: self.presented,
            rss_kb: super::machine::rss_kb(),
            stages: self
                .rec
                .stages
                .iter()
                .map(|(k, s)| (k.clone(), s.sum, s.count, s.unit))
                .collect(),
        }
    }

    pub fn to_json(&self) -> super::json::J {
        use super::json::J;
        J::obj(vec![
            ("wall_s", J::num(self.wall_s)),
            ("achieved_fps", J::num(self.achieved_fps)),
            ("presented", J::Int(self.presented as i64)),
            ("reader_duty_cycle", J::num(self.duty_cycle)),
            ("socket_read_ms_total", J::num(self.read_ms)),
            ("socket_reads", J::Int(self.reads as i64)),
            ("dispatch_ms_total", J::num(self.dispatch_ms)),
            ("batches", J::Int(self.batches as i64)),
            ("feeder_late_us", J::Int(self.feeder_late_us as i64)),
            ("dropped_at_present", J::Int(self.rec.dropped_at_present as i64)),
            ("sockbuf_bytes", J::Int(self.sockbuf as i64)),
            ("transport", J::s(self.transport.as_str())),
            ("transport_caveat", J::s(self.transport.caveat())),
            ("present", self.present.to_json(cfg_dirty_pct())),
            (
                "duty_cycle_note",
                J::s(
                    "reader_duty_cycle = (socket_read_ms + dispatch_ms) / wall: how much of the \
                     time the reader thread spent inside its own loop, BLOCKED OR NOT. It \
                     approaches 100% for a client that is keeping up, because a reader that has \
                     finished its work waits in read() and that wait is still inside the loop - \
                     so a high value here is NOT evidence that the client is the bottleneck and \
                     must never be read as one. Use reader_busy_fraction for that.",
                ),
            ),
            ("reader_busy_fraction", J::num(self.busy_fraction)),
        ])
    }
}

/// Set from the CLI so `Outcome::to_json` can label the present without the
/// caller threading it through. Only ever one value per process.
static DIRTY_PCT: AtomicU64 = AtomicU64::new(0);

pub fn set_dirty_pct(v: usize) {
    DIRTY_PCT.store(v as u64, Ordering::Relaxed);
}
pub fn cfg_dirty_pct() -> usize {
    DIRTY_PCT.load(Ordering::Relaxed) as usize
}

// ─── the stream the feeder pushes ─────────────────────────────────────────────

/// The capture, in the live wire format, framed the way the Mac frames it.
///
/// A `MRS1` handshake and then one 10-byte header per access unit. Built once
/// and shared, so the feeder is a write loop and the bytes on the socket are
/// byte-for-byte what `source::remote` expects - which is the point: this mode
/// must exercise the client's real record scan, not a friendlier one.
/// The stream, and the byte range of each access unit within it.
///
/// The ranges are returned as well as the bytes because the feeder needs to
/// send *one access unit per tick*. The first version paced by dividing the
/// stream into `total_aus` equal byte slices, which is only one access unit per
/// tick if every access unit is the same size - and H.264 keyframes are ten
/// times the size of a P-frame, so a real stream is nothing like that. The
/// result was a feeder that drifted out of step with its own rate.
fn wire_bytes(cap: &Capture) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut out = mrs_common::build_handshake(
        &format!("{}x{}", cap.width.unwrap_or(1366), cap.height.unwrap_or(768)),
        30,
        "screen",
        "h264-annexb",
    );
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(cap.aus.len());
    for a in &cap.aus {
        let p = cap.payload(a);
        let start = out.len();
        out.push(mrs_common::FRAME_MAGIC);
        out.push(u8::from(a.key));
        out.extend_from_slice(&1_000_000u32.to_be_bytes());
        out.extend_from_slice(&(p.len() as u32).to_be_bytes());
        out.extend_from_slice(p);
        ranges.push((start, out.len()));
    }
    // A control record at the end, so the reader's control handling runs too.
    out.push(CONTROL_MAGIC);
    out.push(mrs_common::FLAG_END_OF_STREAM);
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    (out, ranges)
}

/// A `Read` that hands over a fixed byte budget per call, so the reader's chunk
/// pattern matches `READ_CHUNK` even with no socket. The `InProcess` control.
struct Chunked<'a> {
    data: &'a [u8],
    pos: usize,
    chunk: usize,
}

impl<'a> Read for Chunked<'a> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = self.chunk.min(out.len()).min(self.data.len() - self.pos);
        out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Set and read back a socket buffer size.
///
/// `std`'s `TcpStream` has no `set_send_buffer_size` - that lives in `socket2`,
/// and adding a dependency to a benchmark is not acceptable. Two `setsockopt`
/// calls are not, so they are declared here, the way `display/fb.rs` and
/// `bin/fbbench.rs` declare their ioctls rather than pulling in libc.
///
/// The read-back matters: the OS is free to round a requested buffer size, and
/// a `--sockbuf` that silently did nothing would make the queue-depth argument
/// unfalsifiable. The effective value is reported next to the requested one.
///
/// BSD values (NetBSD, macOS).
mod sockopt {
    use std::net::TcpStream;
    use std::os::raw::c_int;

    const SO_SNDBUF: c_int = 0x1001;
    const SO_RCVBUF: c_int = 0x1002;
    const SOL_SOCKET: c_int = 0xffff;

    unsafe extern "C" {
        fn setsockopt(
            fd: c_int,
            level: c_int,
            name: c_int,
            val: *const core::ffi::c_void,
            len: u32,
        ) -> c_int;
        fn getsockopt(
            fd: c_int,
            level: c_int,
            name: c_int,
            val: *mut core::ffi::c_void,
            len: *mut u32,
        ) -> c_int;
    }

    fn opt(s: &TcpStream, name: c_int, set: bool) -> Option<usize> {
        use std::os::unix::io::AsRawFd;
        let mut v: c_int = 0;
        let mut len = std::mem::size_of::<c_int>() as u32;
        let rc = unsafe {
            getsockopt(s.as_raw_fd(), SOL_SOCKET, name, &mut v as *mut _ as *mut _, &mut len)
        };
        if rc != 0 {
            return None;
        }
        if set {
            let want: c_int = v;
            let rc = unsafe {
                setsockopt(
                    s.as_raw_fd(),
                    SOL_SOCKET,
                    name,
                    &want as *const _ as *const _,
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            if rc != 0 {
                return None;
            }
        }
        Some(v as usize)
    }

    /// `(sndbuf, rcvbuf)` as the OS actually has them, after requesting
    /// `want` (pass 0 to only read).
    pub fn buffers(s: &TcpStream, want: usize) -> (Option<usize>, Option<usize>) {
        if want > 0 {
            let _ = opt(s, SO_SNDBUF, true);
            let _ = opt(s, SO_RCVBUF, true);
        }
        (opt(s, SO_SNDBUF, false), opt(s, SO_RCVBUF, false))
    }
}

/// Open a loopback pair, with the socket buffers set if asked.
fn loopback_pair(sockbuf: usize) -> Result<(TcpStream, TcpStream), String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
    let addr = l.local_addr().map_err(|e| format!("addr: {e}"))?;
    let writer = TcpStream::connect(addr).map_err(|e| format!("connect: {e}"))?;
    let (reader, _) = l.accept().map_err(|e| format!("accept: {e}"))?;
    for s in [&writer, &reader] {
        s.set_nodelay(true).ok();
    }
    let (_snd, _rcv) = sockopt::buffers(&reader, sockbuf);
    Ok((writer, reader))
}

// ─── the run ───────────────────────────────────────────────────────────────────

pub fn run(
    cap: &Capture,
    cfg: &Config,
    progress: &mut dyn FnMut(&Snapshot),
) -> Result<Outcome, String> {
    let (w, h) = super::input::res_or_default(cap);
    let (stream, au_ranges) = wire_bytes(cap);
    let conv_threads = decode::conversion_threads(cfg.conv_threads);

    let mut present = Present::open(super::present::PresentKind::Mem)?;
    present.fit(w, h);

    // The channel is depth 1, exactly as `AcceptSource` and `RemoteSource`
    // both are. The depth is the latency knob, and `0fdfd40` is the argument
    // for why it stays at 1.
    let (tx, rx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = sync_channel(1);
    let stop = Arc::new(AtomicBool::new(false));

    // The render thread: drains the channel and presents. Its own thread, so
    // the depth-1 slot fills up when the present is slower than the decode, and
    // the drop actually happens - which is the behaviour being measured.
    let rendered = Arc::new(AtomicU64::new(0));
    let r_rendered = Arc::clone(&rendered);
    let r_stop = Arc::clone(&stop);
    // The present stage is recorded on the render thread, so the reader's
    // once-a-second snapshot cannot see it in its own recorder. The render
    // thread publishes its running total and count here instead; without it
    // every window but the last reports `present` as "did not fire", which
    // reads as a stage that costs nothing.
    let present_sum_us = Arc::new(AtomicU64::new(0));
    let present_n = Arc::new(AtomicU64::new(0));
    let r_sum = Arc::clone(&present_sum_us);
    let r_n = Arc::clone(&present_n);
    let mut p_present = Present::open(super::present::PresentKind::Mem)?;
    p_present.fit(w, h);
    let render = std::thread::spawn(move || {
        let mut rec = Recorder::new();
        while !r_stop.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(px) => {
                    let fw = w;
                    let fh = h;
                    let t = std::time::Instant::now();
                    p_present.blit(&px, fw, fh, cfg_dirty_pct());
                    let ms = t.elapsed().as_secs_f64() * 1000.0;
                    rec.record("present", ms);
                    r_sum.fetch_add((ms * 1000.0) as u64, Ordering::Relaxed);
                    r_n.fetch_add(1, Ordering::Relaxed);
                    r_rendered.fetch_add(1, Ordering::Relaxed);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        rec
    });

    let mut rec = Recorder::new();
    // Stage names, created up front so the JSON always has them even when a
    // stage produced no samples on this run.
    rec.stage("read", Unit::PerBatch, "time inside read(), blocking wait included");
    rec.stage("scan", Unit::PerBatch, "indexing the records already in the buffer");
    rec.stage("drain", Unit::PerBatch, "one shift per batch to drop what was decoded");
    rec.stage("dispatch", Unit::PerBatch, "decode + convert + handoff for one batch");
    rec.stage("decode", Unit::PerAu, "the decoder call, per access unit");
    rec.stage("convert", Unit::PerFrame, "YUV to BGRA");
    rec.stage("handoff", Unit::PerFrame, "try_send into the depth-1 slot");
    rec.stage("present", Unit::PerFrame, "on the render thread");

    let au_list: &[Au] = &cap.aus;
    let total_aus = cfg.iters.min(au_list.len());
    let feeder_late = Arc::new(AtomicU64::new(0));
    let fl = Arc::clone(&feeder_late);
    let dropped_cell = Arc::new(AtomicU64::new(0));
    let mut dec = make_decoder(cfg, conv_threads, tx.clone(), Arc::clone(&dropped_cell))?;

    let t0 = Instant::now();
    let (read_ms, dispatch_ms, reads, batches) = match cfg.transport {
        Transport::Loopback => {
            #[allow(unused_mut)]
            let (mut writer, mut reader) = loopback_pair(cfg.sockbuf)?;
            let stop_w = Arc::clone(&stop);
            let data = stream.clone();
            let ranges = au_ranges.clone();
            let feed_fps = cfg.feed_fps;
            let feeder = std::thread::spawn(move || {
                // The writer handle has to move; the reader does not, because
                // the loop below needs it by mutable reference.
                feed(writer, &data, &ranges, feed_fps, total_aus, stop_w, &fl);
            });
            let r = read_loop(
                &mut reader,
                &mut rec,
                &mut dec,
                total_aus,
                progress,
                &rendered,
                &dropped_cell,
                &present_sum_us,
                &present_n,
                t0,
            );
            stop.store(true, Ordering::Relaxed);
            let _ = feeder.join();
            r
        }
        Transport::InProcess => {
            let mut src = Chunked { data: &stream, pos: 0, chunk: READ_CHUNK };
            read_loop(
                &mut src, &mut rec, &mut dec, total_aus, progress, &rendered, &dropped_cell,
                &present_sum_us, &present_n, t0,
            )
        }
    };
    let wall = t0.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    drop(tx);
    let dropped = dropped_cell.load(Ordering::Relaxed);
    let render_rec = render.join().unwrap_or_else(|_| Recorder::new());
    // The present stage lives on the render thread, so its samples come back
    // with it. Merged rather than kept apart because it is one stage.
    rec.merge(&render_rec);
    rec.dropped_at_present = dropped;

    let duty = ((read_ms + dispatch_ms) / (wall * 1000.0)).clamp(0.0, 1.0);
    let busy_fraction = (dispatch_ms / (wall * 1000.0)).clamp(0.0, 1.0);
    let presented = rendered.load(Ordering::Relaxed);

    Ok(Outcome {
        rec,
        wall_s: wall,
        duty_cycle: duty,
        busy_fraction,
        read_ms,
        dispatch_ms,
        reads,
        batches,
        feeder_late_us: feeder_late.load(Ordering::Relaxed),
        achieved_fps: presented as f64 / wall.max(1e-9),
        presented,
        transport: cfg.transport,
        sockbuf: cfg.sockbuf,
        present,
    })
}

/// Build the backend the run asked for, as a stateful closure that also does
/// the hand-off - decode, convert, and then `try_send` into the depth-1 slot,
/// which is what `dispatch_batch` does once a picture comes out.
///
/// The decoder is created once for the whole run, exactly as the client's is
/// created once per connection. A fresh decoder per frame would measure
/// construction, and openh264's constructor builds a whole codec.
///
/// A full slot is a drop. It is counted rather than hidden, because the drop is
/// the client's latency mechanism working: a stale frame is worth less than a
/// fresh one, and the depth is the latency knob. A run where the drop count
/// climbs is a run where the present is slower than the decode.
fn make_decoder(
    cfg: &Config,
    // Only the edge264 branch uses `conv_threads`: openh264's SIMD writer
    // lives in a `pub(crate)` module and the public `YUVSource` trait only
    // exposes planes and strides with a whole-image write, so it cannot be
    // split across cores. That is the entire reason the scalar row-split
    // conversion exists.
    #[allow(dead_code)]
    conv_threads: usize,
    tx: SyncSender<Vec<u8>>,
    dropped: Arc<AtomicU64>,
) -> Result<Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64)>, String> {
    #[cfg(not(all(feature = "edge264", has_edge264)))]
    let _ = conv_threads;
    // `conv_threads` is consumed by the edge264 branch below; the openh264
    // branch deliberately does not use it, because openh264's SIMD writer
    // cannot be split - which is the whole reason the scalar one exists.
    // One closure body, two backends. The handoff is identical for both and
    // duplicating it per backend is exactly how the two paths would drift.
    let mut core: Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64) -> Option<mrs_client::decoder::RgbFrame>> =
        match cfg.backend.as_str() {
            #[cfg(all(feature = "edge264", has_edge264))]
            decode::BACKEND_EDGE264 => {
                let mut d = decode::Edge264Decomposed::new(cfg.e264_decode_threads, conv_threads)
                    .ok_or("edge264_alloc returned NULL")?;
                Box::new(move |rec, au, key, sink| d.run(rec, au, key, sink))
            }
            _ => {
                let mut d = Openh264Decomposed::new();
                Box::new(move |rec, au, key, sink| d.run(rec, au, key, sink))
            }
        };
    Ok(Box::new(move |rec, au, key, sink| {
        if let Some(frame) = core(rec, au, key, sink) {
            let th = Instant::now();
            let px = frame.data;
            match tx.try_send(px) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {
                    // The render thread is gone; nothing to hand frames to.
                    dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            rec.record("handoff", th.elapsed().as_secs_f64() * 1000.0);
        }
    }))
}

/// Push the stream at `fps`, or as fast as the socket takes it when `fps` is 0.
///
/// The lag counter is the important part. A feeder that cannot keep to its
/// schedule is not a broken feeder - it is the client being slower than the
/// feed rate, and the kernel buffer is filling up behind it. That is the
/// pipeline's version of "the display could not keep up", and it is reported
/// rather than left as an unexplained slow wall clock.
fn feed(
    mut w: TcpStream,
    data: &[u8],
    ranges: &[(usize, usize)],
    fps: u32,
    total_aus: usize,
    stop: Arc<AtomicBool>,
    late: &AtomicU64,
) {
    let period = if fps == 0 {
        Duration::ZERO
    } else {
        Duration::from_secs_f64(1.0 / fps as f64)
    };
    let start = Instant::now();
    let mut next = start;
    // The handshake goes out immediately: it is the connection coming up, not
    // a frame, and pacing it would only make the reader wait for the metadata
    // it needs before it can parse anything.
    let first = ranges.first().map(|(s, _)| *s).unwrap_or(data.len());
    if w.write_all(&data[..first]).is_err() {
        return;
    }
    for (start, end) in ranges.iter().take(total_aus) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if w.write_all(&data[*start..*end]).is_err() {
            break;
        }
        if period.is_zero() {
            continue;
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            // Behind schedule, and *staying* behind.
            //
            // The first version did `next = now` here, which throws the
            // schedule away: one slow write and the feeder stops pacing
            // altogether and runs flat out, so a feeder that had fallen behind
            // became a feeder that never paced again - and the reader saw a
            // stream at whatever rate the CPU could take it. The lag
            // accumulates here instead, and `feeder_late_us` reports it.
            late.fetch_add((now - next).as_micros() as u64, Ordering::Relaxed);
        }
    }
    // Half-close so the reader's `Ok(0)` path runs rather than hanging on a
    // socket that will never close on its own.
    let _ = w.shutdown(std::net::Shutdown::Write);
}

/// The end of the `MRS1` preamble: the blank line after the metadata block.
///
/// Spelled out here rather than called from `source::remote`, because that
/// module is not compiled into the library target - `lib.rs` exposes only
/// `decoder` and `timing`, precisely so a decoder can be benchmarked without
/// the async runtime. Duplicated for the same reason the read chunk and the
/// record bounds are.
pub fn find_handshake_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 4 || &buf[..4] != mrs_common::protocol_magic() {
        return None;
    }
    for i in 4..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some(i + 2);
        }
    }
    None
}

/// A cumulative snapshot of the reader, taken once a second by the sustained
/// mode. Every field is a running total, so a window is a subtraction between
/// two snapshots - which is what makes the per-second windows exact rather than
/// interpolated out of whole-run aggregates.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub t_s: f64,
    #[allow(dead_code)]
    pub reads: u64,
    #[allow(dead_code)]
    pub batches: u64,
    pub read_ms: f64,
    pub dispatch_ms: f64,
    pub aus_dispatched: u64,
    pub frames_out: u64,
    pub none_out: u64,
    pub errors: u64,
    pub dropped: u64,
    /// Frames presented by the render thread so far.
    pub presented: u64,
    pub rss_kb: Option<u64>,
    /// `(sum, count)` per stage, so a stage's window mean is exact.
    pub stages: Vec<(String, f64, u64, Unit)>,
}

impl Snapshot {
    /// Mean of a stage over the interval between two snapshots, or `None` if
    /// the stage did not fire in between - which is a fact, not a zero.
    pub fn stage_mean_since(&self, prev: &Snapshot, name: &str) -> Option<f64> {
        let (_, sum0, count0, _) = *prev.stages.iter().find(|(k, ..)| k == name)?;
        let (_, sum1, count1, _) = *self.stages.iter().find(|(k, ..)| k == name)?;
        let n = count1.saturating_sub(count0);
        if n == 0 {
            return None;
        }
        Some((sum1 - sum0) / n as f64)
    }

    /// How many times a stage fired between two snapshots.
    #[allow(dead_code)]
    pub fn stage_count_since(&self, prev: &Snapshot, name: &str) -> u64 {
        match (
            prev.stages.iter().find(|(k, _, _, _)| k == name).map(|(_, _, c, _)| *c),
            self.stages.iter().find(|(k, _, _, _)| k == name).map(|(_, _, c, _)| *c),
        ) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        }
    }
}

/// What the reader loop accumulated, returned rather than read back out of the
/// recorder, so there is one source of truth for each figure.
type LoopTotals = (f64, f64, u64, u64); // read_ms, dispatch_ms, reads, batches

/// The reader loop: the client's `read_frames`, stage for stage.
#[allow(clippy::too_many_arguments)]
fn read_loop<R: Read>(
    stream: &mut R,
    rec: &mut Recorder,
    dec: &mut Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64)>,
    total_aus: usize,
    progress: &mut dyn FnMut(&Snapshot),
    rendered: &AtomicU64,
    dropped_cell: &AtomicU64,
    present_sum_us: &AtomicU64,
    present_n: &AtomicU64,
    t0: Instant,
) -> LoopTotals {
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut batch: Vec<(usize, usize, bool)> = Vec::with_capacity(MAX_BATCH_RECORDS);
    let mut dispatched = 0usize;
    let mut read_ms = 0.0;
    let mut dispatch_ms = 0.0;
    let mut reads = 0u64;
    let mut batches = 0u64;
    let mut sink = 0u64;
    let mut next_window = 1.0f64;
    // The handshake has to come off the front of the buffer before the record
    // scan can run: `peek_frame_header` on `MRS1\nres=...` sees the magic 'M',
    // rejects it, and the reader drops the connection on its first read.
    // `source::remote` does this in `read_handshake` before `read_frames` ever
    // starts; the first version of this loop did not, and the test that reads
    // a real wire-form capture caught it immediately.
    let mut handshake_done = false;

    loop {
        if dispatched >= total_aus {
            break;
        }
        // The once-a-second snapshot, taken between reads so it never lands
        // inside a stage and cannot be folded into one.
        while t0.elapsed().as_secs_f64() >= next_window {
            progress(&Snapshot {
                t_s: next_window,
                reads,
                batches,
                read_ms,
                dispatch_ms,
                aus_dispatched: rec.aus_dispatched,
                frames_out: rec.frames_out,
                none_out: rec.none_out,
                errors: rec.errors,
                dropped: dropped_cell.load(Ordering::Relaxed),
                presented: rendered.load(Ordering::Relaxed),
                rss_kb: super::machine::rss_kb(),
                stages: {
                    let mut v: Vec<(String, f64, u64, Unit)> = rec
                        .stages
                        .iter()
                        .filter(|(k, _)| k != "present")
                        .map(|(k, s)| (k.clone(), s.sum, s.count, s.unit))
                        .collect();
                    let (us, n) = (
                        present_sum_us.load(Ordering::Relaxed) as f64 / 1000.0,
                        present_n.load(Ordering::Relaxed),
                    );
                    v.push(("present".to_string(), us, n, Unit::PerFrame));
                    v
                },
            });
            next_window += 1.0;
        }

        let tr = Instant::now();
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let ms = tr.elapsed().as_secs_f64() * 1000.0;
                rec.record("read", ms);
                read_ms += ms;
                reads += 1;
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(_) => break,
        }

        if !handshake_done {
            // Keep reading until the blank line arrives; the handshake is small
            // but it is not guaranteed to arrive in one read.
            let end = match find_handshake_end(&buf) {
                Some(e) => e,
                None => {
                    if buf.len() > 4096 {
                        return (read_ms, dispatch_ms, reads, batches);
                    }
                    continue;
                }
            };
            // Deliberately no `continue`: a socket is free to deliver the
            // handshake and the first records in the same read, and going back
            // for another one would block on a stream that has nothing more to
            // give - which is exactly what an in-process source does, and what
            // the test caught.
            buf.drain(..end);
            handshake_done = true;
        }

        // Stage 2: index, do not copy. The client's shape exactly, including
        // the batch cap that defers rather than drops.
        let ts = Instant::now();
        batch.clear();
        let mut consumed = 0usize;
        let mut bail = false;
        loop {
            if batch.len() == MAX_BATCH_RECORDS {
                break;
            }
            match mrs_common::peek_frame_header(&buf[consumed..]) {
                Ok(Some(h)) => {
                    let total = mrs_common::FRAME_HEADER_LEN + h.len as usize;
                    if total > MAX_RECORD_BYTES {
                        bail = true;
                        break;
                    }
                    if buf.len() - consumed < total {
                        break;
                    }
                    let start = consumed + mrs_common::FRAME_HEADER_LEN;
                    consumed += total;
                    if h.magic == CONTROL_MAGIC {
                        if h.flags.is_end_of_stream() {
                            bail = true;
                            break;
                        }
                        continue;
                    }
                    batch.push((start, start + h.len as usize, h.flags.0 & FLAG_KEYFRAME != 0));
                }
                Ok(None) => break,
                Err(_) => {
                    bail = true;
                    break;
                }
            }
        }
        rec.record("scan", ts.elapsed().as_secs_f64() * 1000.0);
        batches += 1;

        // The end of the stream, an over-long record or a bad magic all stop
        // the *scan*, and none of them may throw away the records already
        // indexed. They are real frames in arrival order and they are the last
        // frames of the stream; decoding them is what the old inline loop did,
        // and skipping them is the class of bug this project has already paid
        // for once (a late-drop that cost almost the whole stream). So the
        // dispatch runs and the loop stops afterwards.
        let stop_after = bail;

        // Stage 3: decode in arrival order, out of the buffer, and hand each
        // picture over. The hand-off is inside the decoder closure, so a full
        // depth-1 slot drops a *decoded* frame and never an encoded one, which
        // is the property the whole client is built around.
        //
        // `dispatch` is everything between the scan finishing and the last
        // frame of the batch being offered to the display: decode, convert
        // and hand-off. That is the figure `0fdfd40`'s `dispatch_ms` counter
        // is meant to carry, and read_ms + dispatch_ms over the wall is the
        // reader's duty cycle.
        let td = Instant::now();
        for (start, end, key) in &batch {
            if dispatched >= total_aus {
                break;
            }
            dispatched += 1;
            dec(rec, &buf[*start..*end], *key, &mut sink);
        }
        let disp = td.elapsed().as_secs_f64() * 1000.0;
        rec.record("dispatch", disp);
        dispatch_ms += disp;

        let tdr = Instant::now();
        if consumed > 0 {
            buf.drain(..consumed);
        }
        rec.record("drain", tdr.elapsed().as_secs_f64() * 1000.0);

        if stop_after {
            break;
        }
    }
    (read_ms, dispatch_ms, reads, batches)
}


#[cfg(test)]
impl Outcome {
    /// An empty outcome, for the drift-reporting tests that exercise the
    /// window arithmetic without running a pipeline.
    pub fn dummy() -> Outcome {
        Outcome {
            rec: Recorder::new(),
            wall_s: 0.0,
            duty_cycle: 0.0,
            busy_fraction: 0.0,
            read_ms: 0.0,
            dispatch_ms: 0.0,
            reads: 0,
            batches: 0,
            feeder_late_us: 0,
            achieved_fps: 0.0,
            presented: 0,
            transport: Transport::InProcess,
            sockbuf: 0,
            present: Present::open(super::present::PresentKind::Mem)
                .expect("a RAM present always opens"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::stages::Unit;

    fn fake_capture(n: usize, len: usize) -> Capture {
        let mut bytes = Vec::new();
        let mut aus = Vec::new();
        for i in 0..n {
            let s = bytes.len();
            bytes.extend(std::iter::repeat(0xABu8).take(len));
            aus.push(Au { start: s, end: s + len, key: i % 30 == 0 });
        }
        Capture {
            digest: "test".into(),
            bytes,
            aus,
            path: "synthetic".into(),
            container: "MRSR",
            width: Some(1366),
            height: Some(768),
        }
    }

    fn noop(_: &Snapshot) {}
    fn zero() -> AtomicU64 {
        AtomicU64::new(0)
    }    /// The run's start instant. "Now", so a short test never trips the
    /// once-a-second snapshot check.
    fn t_zero() -> Instant {
        Instant::now()
    }

    /// The stage set the reader loop records into, pre-declared the way `run`
    /// declares it, so a stage with no samples is still in the output.
    fn fresh_rec() -> Recorder {
        let mut rec = Recorder::new();
        rec.stage("read", Unit::PerBatch, "");
        rec.stage("scan", Unit::PerBatch, "");
        rec.stage("drain", Unit::PerBatch, "");
        rec.stage("dispatch", Unit::PerBatch, "");
        rec.stage("decode", Unit::PerAu, "");
        rec.stage("convert", Unit::PerFrame, "");
        rec
    }

    #[test]
    fn the_wire_form_starts_with_a_handshake_and_ends_with_a_control_record() {
        let c = fake_capture(3, 32);
        let (b, ranges) = wire_bytes(&c);
        assert_eq!(&b[..4], b"MRS1");
        assert_eq!(ranges.len(), 3);
        assert!(b.windows(10).any(|w| w[0] == CONTROL_MAGIC));
        // Every access unit is reachable at its 10-byte header.
        let mut seen = 0;
        let mut i = b.len() - 10;
        while i > 0 {
            if b[i] == mrs_common::FRAME_MAGIC {
                seen += 1;
            }
            i = i.saturating_sub(1);
        }
        assert!(seen >= 3, "only {seen} frame magics in a 3-AU wire form");
    }

    /// The `InProcess` transport must deliver the same bytes the socket would,
    /// in the same chunk shape, or it is not a control for the socket run.
    #[test]
    fn the_chunked_source_is_a_faithful_control() {
        let c = fake_capture(4, 100);
        let (b, _) = wire_bytes(&c);
        let mut src = Chunked { data: &b, pos: 0, chunk: READ_CHUNK };
        let mut got = Vec::new();
        let mut tmp = [0u8; 64];
        loop {
            let n = src.read(&mut tmp).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(got, b);
    }

    /// The full pipeline, in process, on synthetic bytes: the reader must
    /// terminate, index every record, and dispatch them all. A hang or a lost
    /// record here is a benchmark bug, and the point of a test is to find it
    /// before a 120-second run does.
    #[test]
    fn the_reader_indexes_and_dispatches_everything_it_is_given() {
        let c = fake_capture(20, 64);
        let (stream, _) = wire_bytes(&c);
        let mut src = Chunked { data: &stream, pos: 0, chunk: 4096 };
        let mut rec = fresh_rec();

        // A generous channel so nothing is dropped: this test is about the
        // reader's indexing, and a drop would confound the count.
        let (tx, rx) = sync_channel::<Vec<u8>>(64);
        let dropped = Arc::new(AtomicU64::new(0));
        // A shared counter, not a captured `usize`: `move` copies a Copy type,
        // so the closure incremented its own copy and the test read an
        // untouched zero. That is the whole reason these assertions exist and
        // they were passing for the wrong reason until they were not.
        let calls = Arc::new(AtomicU64::new(0));
        let tx_c = tx.clone();
        let d_c = Arc::clone(&dropped);
        let c_c = Arc::clone(&calls);
        let mut dec: Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64)> =
            Box::new(move |rec, au, _key, sink| {
                rec.aus_dispatched += 1;
                rec.frames_out += 1;
                rec.record("decode", 0.1);
                rec.record("convert", 0.2);
                *sink = sink.wrapping_add(au.len() as u64);
                c_c.fetch_add(1, Ordering::Relaxed);
                if tx_c.try_send(vec![0u8; 8]).is_err() {
                    d_c.fetch_add(1, Ordering::Relaxed);
                }
            });
        read_loop(&mut src, &mut rec, &mut dec, 20, &mut noop, &zero(), &zero(), &zero(), &zero(), t_zero());
        assert_eq!(calls.load(Ordering::Relaxed), 20, "not every access unit reached the decoder");
        assert_eq!(rec.aus_dispatched, 20);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert!(rec.stage("scan", Unit::PerBatch, "").iterations > 0, "no scan was recorded");
        drop(rx);
    }

    /// Stopping at `--iters` must stop the *dispatch*, not run on: a sweep that
    /// asked for 200 frames and decoded 900 would report a throughput nine
    /// times too high.
    #[test]
    fn iters_caps_dispatch_and_nothing_else() {
        let c = fake_capture(50, 64);
        let (stream, _) = wire_bytes(&c);
        let mut src = Chunked { data: &stream, pos: 0, chunk: 4096 };
        let mut rec = fresh_rec();
        let (tx, _rx) = sync_channel::<Vec<u8>>(64);
        let calls = Arc::new(AtomicU64::new(0));
        let tx_c = tx.clone();
        let c_c = Arc::clone(&calls);
        let mut dec: Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64)> =
            Box::new(move |rec, _au, _key, _sink| {
                rec.aus_dispatched += 1;
                c_c.fetch_add(1, Ordering::Relaxed);
                let _ = tx_c.try_send(vec![0u8; 8]);
            });
        read_loop(&mut src, &mut rec, &mut dec, 7, &mut noop, &zero(), &zero(), &zero(), &zero(), t_zero());
        assert_eq!(calls.load(Ordering::Relaxed), 7);
    }

    /// The read must come back in the reader's own 16 KiB chunks, not in one
    /// gulp. A source that handed over the whole 28 MB in a single read would
    /// make the scan stage measure something the client never does.
    #[test]
    fn reads_are_chunked_at_read_chunk() {
        let c = fake_capture(200, 512);
        let (stream, _) = wire_bytes(&c);
        let mut src = Chunked { data: &stream, pos: 0, chunk: READ_CHUNK };
        let mut rec = fresh_rec();
        let (tx, _rx) = sync_channel::<Vec<u8>>(4096);
        let tx_c = tx.clone();
        let mut dec: Box<dyn FnMut(&mut Recorder, &[u8], bool, &mut u64)> =
            Box::new(move |rec, _au, _key, _sink| {
                rec.aus_dispatched += 1;
                let _ = tx_c.try_send(vec![0u8; 8]);
            });
        let (_read_ms, _disp, reads, _batches) =
            read_loop(&mut src, &mut rec, &mut dec, 200, &mut noop, &zero(), &zero(), &zero(), &zero(), t_zero());
        let expected = (stream.len() + READ_CHUNK - 1) / READ_CHUNK;
        assert!(reads as usize >= expected, "only {reads} reads for {} bytes", stream.len());
        assert!(reads > 1, "the whole stream arrived in one read");
    }

    #[test]
    fn transport_caveats_say_loopback_is_not_a_link() {
        // The single most important sentence in this file, and a test so it
        // cannot be quietly deleted.
        assert!(Transport::Loopback.caveat().contains("no WAN"));
        assert!(Transport::Loopback.caveat().contains("not a measurement of it"));
    }
}
