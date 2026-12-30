import CoreVideo
import Foundation
import MRSServerPayload
import Network
import os

/// The path of a frame: capture -> encoder -> the screen's socket, and its acknowledgement back.
///
/// Everything here runs on `queue`, which is also the connection's and the capture's queue. It
/// used to run on the main actor, where opening a menu or tearing another screen down (up to
/// 5 s) stopped every stream.
final class FramePipe: @unchecked Sendable {
    let queue: DispatchQueue
    private let label: String
    private let connection: NWConnection
    private var encoder: H264Encoder
    private var easy: Bool
    private let width: Int, height: Int, fps: Int, bitrate: Int
    private let brightness = BrightnessControl()
    private let started = Date()

    /// Bounds the delay on a screen that decodes slower than capture delivers (FrameWindow.swift).
    private var window = FrameWindow()
    /// The newest frame, and whether it still has to be encoded because the window was full when
    /// it came: the last change on screen is never the one left out.
    private var last: CVPixelBuffer?
    private var lastPending = false
    private var lastAcked: UInt32?
    private var sent: UInt = 0
    private var skipped: UInt = 0
    private var stopped = false
    private var stats = PipeStats()
    private var pace: StreamPace
    /// The Mac is locked and nobody is at it: its lock screen's moving wallpaper goes out at a few
    /// frames a second instead of keeping both machines busy all night.
    private var resting = false
    private var lastEncode = Date.distantPast
    private static let restingInterval = 0.2
    private var holding: Bool { resting && Date().timeIntervalSince(lastEncode) < Self.restingInterval }

    private let repeats = Repeats()
    private var lastSkip = Date.distantPast
    private var soundChoice = SoundChoice()
    private var soundForm = SoundChoice.Form.pcm
    private var adpcm = Adpcm()
    /// Sound handed to the connection that has not left yet, in records of 20 ms.
    private var soundWaiting = 0
    private static let soundBacklog = 5

    /// Capture only delivers changes, so a quiet screen needs two things from a timer: a few more
    /// passes over the last frame (rate control leaves the frame after a big change soft; the
    /// repeats sharpen it, at next to no bitrate), then a sign of life, because the screen drops
    /// a connection that is silent for 20 s.
    private let timer: DispatchSourceTimer
    private var quietTicks = 0
    private static let settlePasses = 6
    private static let settleInterval = 0.1
    private static let keepaliveInterval = 2.0

    init(label: String, connection: NWConnection, queue: DispatchQueue,
         width: Int, height: Int, fps: Int, bitrate: Int, easy: Bool) {
        self.label = label
        self.connection = connection
        self.queue = queue
        self.easy = easy
        (self.width, self.height, self.fps, self.bitrate) = (width, height, fps, bitrate)
        pace = StreamPace(bitrate: bitrate, fps: fps, enough: easy ? 30 : fps)
        encoder = H264Encoder(width: Int32(width), height: Int32(height), fps: Int32(fps),
                              bitrate: bitrate, brightness: brightness, easy: easy)
        timer = DispatchSource.makeTimerSource(queue: queue)
        timer.setEventHandler { [weak self] in self?.tick() }
        timer.schedule(deadline: .now() + Self.keepaliveInterval)
        timer.resume()
        startEncoder()
    }

    private func startEncoder() {
        encoder.start { [weak self] annexB, isKeyFrame in
            guard let self else { return }
            self.queue.async { self.sendFrame(annexB, isKeyFrame) }
        }
    }

    /// The screen says its CPU is slow. Known beforehand from its announcement on the network, but not
    /// for a screen added by address. The new encoder begins with a keyframe. On `queue`.
    func makeEasy() {
        guard !easy, !stopped else { return }
        easy = true
        print("[session \(label)] a slow screen: sending what is easy to decode")
        encoder.stop()
        pace = StreamPace(bitrate: bitrate, fps: fps, enough: 30)
        encoder = H264Encoder(width: Int32(width), height: Int32(height), fps: Int32(fps),
                              bitrate: bitrate, brightness: brightness, easy: true)
        startEncoder()
        lastPending = last != nil
        encodePending()
    }

    /// A captured frame. On `queue`.
    func submit(_ frame: CVPixelBuffer) {
        guard !stopped else { return }
        stats.captured()
        // Next to nothing new to see, and the screen just missed a picture for lack of time. One that keeps up gets it: a
        // slow scene changes no more than that. If the picture now stays as it is, the timer sends it all the same.
        if easy, !lastPending, Date().timeIntervalSince(lastSkip) < 1, repeats.isRepeat(frame) {
            stats.repeated(repeats.difference)
            last = frame
            quietTicks = 0
            timer.schedule(deadline: .now() + Self.settleInterval)
            return
        }
        // Frames held back on purpose say nothing about the screen's speed.
        if !holding {
            if pace.didCapture() { encoder.setBitrate(pace.bitrate) }
            if lastPending && !resting { skipped += 1; stats.skipped += 1; lastSkip = Date() }
        }
        last = frame
        lastPending = true
        quietTicks = 0
        timer.schedule(deadline: .now() + Self.settleInterval)
        encodePending()
    }

    /// The screen has decoded everything up to `ts`. On `queue`.
    func acked(_ ts: UInt32) {
        guard ts != lastAcked else { return } // a repeat, in case the first got lost
        lastAcked = ts
        window.didAck(ts: ts)
        stats.acked(ts, now: UInt32(Date().timeIntervalSince(started) * 1000))
        encodePending()
    }

    /// On `queue`.
    func rest(_ on: Bool) {
        guard on != resting else { return }
        resting = on
        print("[session \(label)] \(on ? "the Mac is locked and idle: a few frames a second" : "full frame rate")")
        encodePending()
    }

    /// The picture's brightness, set with the screen's own keys. On `queue`.
    func setBrightness(_ level: Double) {
        guard brightness.set(scale: level) else { return }
        lastPending = last != nil
        encodePending()
    }

    /// The screen was muted or not, and says whether it understands compressed sound. On `queue`.
    func wantsSound(_ bits: UInt8) { soundChoice.wanted = bits }

    /// The Mac's sound. Any thread.
    func sound(_ pcm: [UInt8]) {
        queue.async { [weak self] in self?.sendSound(pcm) }
    }

    /// Tight: the screen does not get all pictures, or the sound itself piles up on the way.
    private func sendSound(_ pcm: [UInt8]) {
        guard !stopped else { return }
        let form = soundChoice.form(slow: easy, tight: pace.bitrate < bitrate || soundWaiting >= Self.soundBacklog)
        if form != soundForm {
            soundForm = form
            print("[session \(label)] sound: \(form)")
        }
        guard form != .none else { return }
        for r in form == .adpcm ? adpcm.records(pcm) : AudioWire.records(pcm) {
            soundWaiting += 1
            stats.sound(bytes: r.count)
            connection.send(content: Data(r), completion: .contentProcessed { [weak self] _ in self?.soundWaiting -= 1 })
        }
    }

    /// Send a control record or a picture. Any thread.
    func send(_ record: [UInt8]) {
        connection.send(content: Data(record), completion: .contentProcessed { [label] error in
            if let error { print("[session \(label)] send error: \(error)") }
        })
    }

    /// Any thread but `queue`; nothing is encoded or sent afterwards.
    func stop() {
        queue.sync {
            guard !stopped else { return }
            stopped = true
            timer.cancel()
            encoder.stop()
            last = nil
        }
    }

    private func encodePending() {
        guard !stopped, lastPending, let frame = last, !holding, window.isOpen() else { return }
        lastPending = false
        lastEncode = Date()
        if easy { repeats.willSend(frame) }
        pace.didEncode()
        stats.encoding()
        encoder.encode(frame)
    }

    private func sendFrame(_ annexB: [UInt8], _ isKeyFrame: Bool) {
        guard !stopped else { return }
        let ts = UInt32(Date().timeIntervalSince(started) * 1000)
        send(encodeFrame(flags: isKeyFrame ? Wire.flagKeyframe : 0, tsMs: ts, payload: annexB))
        window.didSend(ts: ts)
        stats.sent(bytes: annexB.count)
        stats.report(label)
        sent += 1
        if sent % 1000 == 0 { print("[session \(label)] \(sent) frames sent, \(skipped) skipped for a slow screen") }
    }

    private func tick() {
        guard !stopped else { return }
        if last != nil, lastPending || quietTicks < Self.settlePasses {
            // A pending frame goes out here too when the screen has stopped acknowledging.
            if !lastPending { quietTicks += 1 }
            if quietTicks == 3, pace.calm() { encoder.setBitrate(pace.bitrate) }
            lastPending = true
            encodePending()
            timer.schedule(deadline: .now() + Self.settleInterval)
        } else {
            send(encodeControl(flags: Wire.flagUnchanged, tsMs: 0))
            timer.schedule(deadline: .now() + Self.keepaliveInterval)
        }
    }
}

/// Where the Mac's share of a frame's time goes, logged every 10 s while a picture moves:
/// `log show --last 5m --info --predicate 'subsystem == "mrs.pipe"'`. The screen logs its own share.
struct PipeStats {
    private static let log = Logger(subsystem: "mrs.pipe", category: "stream")
    private var since = Date()
    private var lastCapture: Date?
    private var encodeStarted: [Date] = []
    private var gaps: [Double] = [], encodes: [Double] = [], acks: [Double] = []
    private var frames = 0, bytes = 0, soundBytes = 0
    private var repeats = 0, repeatMean = 0, repeatMost = 0
    var skipped = 0

    mutating func captured() {
        let now = Date()
        // A longer gap is a still picture, not a stutter (the same limit as the screen's).
        if let last = lastCapture, now.timeIntervalSince(last) <= 0.25 { gaps.append(now.timeIntervalSince(last) * 1000) }
        lastCapture = now
    }

    mutating func repeated(_ difference: (mean: Int, most: Int)) {
        repeats += 1
        repeatMean = max(repeatMean, difference.mean)
        repeatMost = max(repeatMost, difference.most)
    }

    mutating func encoding() { encodeStarted.append(Date()) }

    mutating func sent(bytes n: Int) {
        frames += 1
        bytes += n
        // No reordering, so frames come out in the order they went in.
        if !encodeStarted.isEmpty { encodes.append(Date().timeIntervalSince(encodeStarted.removeFirst()) * 1000) }
    }

    mutating func sound(bytes n: Int) { soundBytes += n }

    mutating func acked(_ ts: UInt32, now: UInt32) { acks.append(Double(now &- ts)) }

    mutating func report(_ label: String) {
        let seconds = Date().timeIntervalSince(since)
        guard seconds >= 10 else { return }
        func s(_ v: [Double]) -> String {
            let v = v.sorted()
            guard let max = v.last else { return "-" }
            return String(format: "%.1f/%.1f/%.1f", v[v.count / 2], v[Swift.min(v.count * 95 / 100, v.count - 1)], max)
        }
        let line = String(format: "%.1f fps, skipped %d, repeats %d (%d/16, %d), %.1f Mbit/s, sound %.2f; ms median/p95/max: ", Double(frames) / seconds,
                          skipped, repeats, repeatMean, repeatMost, Double(bytes) * 8 / seconds / 1e6, Double(soundBytes) * 8 / seconds / 1e6)
            + "capture gap \(s(gaps)), encode \(s(encodes)), sent to decoded \(s(acks))"
        Self.log.info("[\(label, privacy: .public)] \(line, privacy: .public)")
        let (last, pending) = (lastCapture, encodeStarted)
        self = PipeStats()
        lastCapture = last
        encodeStarted = pending
    }
}
