import Accelerate
import CoreGraphics
import Foundation
import ScreenCaptureKit

// ─── Configuration ──────────────────────────────────────────────────────────────

/// What the server puts on the wire.
public enum StreamSource: String, CaseIterable, Equatable, Sendable {
    case screen
    case testPattern
    /// Renders one frame and then holds still, so the keepalive path is the
    /// only thing that goes out. The animated pattern can never exercise it,
    /// which made the cost of the keepalive impossible to measure.
    case frozenPattern

    public var label: String {
        switch self {
        case .screen: return "Screen"
        case .testPattern: return "Test Pattern"
        case .frozenPattern: return "Test Pattern (frozen)"
        }
    }
}

public struct StreamConfig: Equatable, Sendable {
    public var port: UInt16 = 4918
    public var width: Int = 1920
    public var height: Int = 1080
    public var fps: Int = 30
    public var bitrate: Int = 8_000_000
    public var source: StreamSource = .screen
    public var useH264: Bool = true
    /// nil captures the first (main) display.
    public var displayID: CGDirectDisplayID?
    public var advertise: Bool = true
    public var showCursor: Bool = true
    /// Drive a virtual display at exactly `width`x`height` rather than capturing
    /// this Mac's own display. The point is that the client's frame then
    /// matches its framebuffer exactly, so nothing is scaled on either side and
    /// the desktop is laid out for the appliance's real panel.
    public var useVirtualDisplay: Bool = false

    /// Let a client drive this Mac (keyboard, touchpad, mouse). Only ever
    /// honoured when the stream *clones* a real display; a virtual display is
    /// the client's own screen and gets no input path.
    ///
    /// There is no authentication on this channel (trusted LAN, by design), so
    /// anything that can reach the port could type on this Mac while a cloned
    /// stream is up. macOS still requires the Accessibility grant, and this is
    /// the switch that turns the whole path off.
    public var allowInput: Bool = true

    /// Send the Mac's sound to the screen's speakers, and accept its microphone. Like input,
    /// only while the stream clones a real display. The microphone additionally needs a
    /// virtual loopback output device to play into (see MicPlayback).
    public var audio: Bool = true
    public var mic: Bool = true

    /// Screenshots allowed in flight at once. Higher raises throughput on a
    /// multi-core Mac; past the core count it just adds latency and memory.
    public var captureConcurrency: Int = 3

    /// Software brightness for the streamed image, 0.0 ... 2.0. Initial value
    /// only: the client owns this at runtime over the control channel, because
    /// the person who wants a dimmer screen is the one in front of the
    /// appliance, not the one in front of the Mac.
    ///
    /// Applied to pixels on the way to the encoder, never to a display. See
    /// Brightness.swift for why there is no display to apply it to.
    public var brightness: Double = 1.0

    public init() {}

    /// The codec token. It is advertised in the Bonjour TXT record *and* sent in
    /// the handshake, so it must match what is actually encoded.
    public var wireCodec: String { useH264 ? "h264-annexb" : "raw-bgra" }
    public var resolutionLabel: String { "\(width)×\(height)" }

    public var cliModeName: String { source == .screen ? "capture" : "test" }
    public var cliCodecName: String { useH264 ? "h264" : "raw-bgra" }
}

// ─── Observability ──────────────────────────────────────────────────────────────

public struct StreamStats: Equatable, Sendable {
    public var clients: Int = 0
    public var framesSent: Int = 0
    public var bytesSent: Int = 0
    public var uptime: TimeInterval = 0
    /// Frames per second actually delivered over the interval.
    public var measuredFPS: Double = 0
    public var measuredMbps: Double = 0
    /// The virtual display that actually exists right now, if any.
    ///
    /// Reported as fact rather than as the setting that asked for one. The
    /// difference matters: creation can fail, and can be refused outright when
    /// a remote-display session already owns the app's single allowance - in
    /// which case the toggle still reads on while nothing is on screen.
    public var virtualDisplayMode: String?

    public init() {}

    public var uptimeLabel: String {
        let total = Int(uptime)
        let h = total / 3600, m = (total % 3600) / 60, s = total % 60
        return h > 0 ? String(format: "%d:%02d:%02d", h, m, s) : String(format: "%d:%02d", m, s)
    }
}

public enum StreamServerError: LocalizedError {
    case listenFailed(UInt16, String)
    case noDisplay
    case alreadyRunning
    /// A virtual display already exists in this process at a different mode.
    case virtualDisplayModeMismatch(requested: String, actual: String)

    public var errorDescription: String? {
        switch self {
        case .listenFailed(let port, let why):
            return "Could not listen on TCP port \(port): \(why)"
        case .noDisplay:
            return "No display available to capture."
        case .alreadyRunning:
            return "The stream server is already running."
        case .virtualDisplayModeMismatch(let requested, let actual):
            return "A virtual display is already up at \(actual) and macOS allows "
                + "only one per app, so it cannot be changed to \(requested). "
                + "Stop the app, then start it again to pick the new size."
        }
    }
}

public protocol StreamServerDelegate: AnyObject {
    func streamServerDidStart(_ server: StreamServer)
    func streamServer(_ server: StreamServer, didUpdate stats: StreamStats)
    /// A recoverable runtime problem (capture permission lost, encoder died).
    /// The server keeps listening; clients reconnect.
    func streamServer(_ server: StreamServer, didFailWith message: String)
}

// ─── Server ─────────────────────────────────────────────────────────────────────

/// Public entry point for display enumeration, so callers outside this module
/// do not need to import ScreenCaptureKit.
public enum ScreenCaptureDisplays {
    public static func available() async throws -> [StreamDisplay] {
        try await ScreenCapture.availableDisplays()
    }
}

/// The one send path: accept TCP clients, put frames on the wire, advertise.
///
/// Both the `mrs-server` CLI and the menu bar app drive this type, so the
/// headless service and the top bar control cannot drift apart.
public final class StreamServer {
    public weak var delegate: StreamServerDelegate?

    public private(set) var config = StreamConfig()
    public private(set) var isRunning = false
    public private(set) var stats = StreamStats()
    private var audioCapture: SystemAudioCapture?
    private var toneSource: ToneSource?
    private var micPlayback: MicPlayback?

    /// Frames the client asked for, applied to every frame that goes out.
    ///
    /// Held here rather than on the encoder because the encoder is created and
    /// destroyed every time a client connects: `setPipelineRunning` tears the
    /// whole pipeline down when the last client leaves and builds it again on
    /// the next connect. Storing the value on the server means the setting
    /// survives that cycle - the replacement encoder is handed this same object
    /// in `startPipeline` and picks the current value up on its first frame -
    /// instead of silently reverting to full brightness every reconnect and
    /// needing the client to re-send it.
    private let brightnessControl = BrightnessControl()

    /// Current software brightness, 0.0 ... 2.0.
    public var brightness: Double {
        get { brightnessControl.scale }
        set { setBrightness(newValue) }
    }

    private let work = DispatchQueue(label: "mrs.streamserver", qos: .userInitiated)
    private var broadcaster: TCPBroadcaster?
    /// Held for as long as we stream. A virtual display is not reliably
    /// removable, so it is created once and simply kept alive.
    private var virtualDisplay: VirtualDisplay?
    private var injector: InputInjector?
    private var bonjour: BonjourAdvertiser?
    private var capture: ScreenCapture?
    private var encoder: H264Encoder?
    /// Fed by the control channel; see AdaptiveQuality for why this reacts to
    /// the client's rate and not to anything measured here.
    private var quality: AdaptiveQuality?
    private var statsTimer: DispatchSourceTimer?
    private var patternThread: Thread?
    private let startedAt = Date()

    // Guards the counters that capture/encoder callbacks bump from their own
    // queues.
    private let counterLock = NSLock()
    private var framesSent = 0
    private var bytesSent = 0
    private var lastSampleAt = Date()
    private var lastSampleFrames = 0
    private var lastSampleBytes = 0
    private var lastBroadcastAt = Date()
    private var warnedRawFormat = false

    /// How long the stream may be silent before a cached keyframe is re-sent.
    /// H.264 produces nothing when the screen is static, which a client cannot
    /// distinguish from a dead server.
    private let keepaliveInterval: TimeInterval = 2.0

    /// Whether capture and encoding are currently running.
    ///
    /// Driven by the client count rather than a timer. Everything expensive -
    /// `SCStream`, the 4.2MB-per-frame copy out of the window server, the
    /// VideoToolbox session - is behind this. With nobody connected there is
    /// nothing to send, so it is all pure heat on a Mac that is also running a
    /// menu bar app and, in this case, an appliance's worth of Backblaze.
    private var pipelineRunning = false
    private let pipelineLock = NSLock()
    /// Bumped on every pattern start. The running thread checks it to know
    /// whether it is still the current one, because dropping a Foundation
    /// `Thread` reference does not stop it.
    private var patternGeneration: UInt64 = 0

    public init() {}

    // MARK: lifecycle

    public func start(_ requested: StreamConfig) throws {
        guard !isRunning else { throw StreamServerError.alreadyRunning }
        // Shadowed so the virtual-display resolution below can retarget the
        // capture without threading a second config value through the function.
        var config = requested
        // Applied before the pipeline can exist, so the very first frame a
        // client sees is already at the configured brightness rather than
        // jumping to it a moment later.
        brightnessControl.set(scale: config.brightness)

        // Resolve the capture target before anything else: either our own
        // virtual display at the client's exact mode, or whatever the config
        // names. Getting this right is what removes scaling from both sides.
        if config.useVirtualDisplay {
            if !VirtualDisplay.isAvailable {
                // Degrade rather than fail: a rescaled image is worse, but a
                // missing stream is worse still.
                print("[stream] virtual display unavailable "
                      + "(\(VirtualDisplay.unsupportedReason)); "
                      + "capturing this Mac's display instead")
            } else {
                do {
                    // Reuse the display this process already made, if any.
                    // stop() keeps it alive precisely so that restarting the
                    // stream does not destroy the app's one allowance and then
                    // ask for a second - which macOS will not give, and which
                    // is unsafe to keep trying for. See stop().
                    if let existing = virtualDisplay {
                        if existing.width == config.width, existing.height == config.height {
                            print("[stream] reusing virtual display \(existing.displayID) at "
                                  + "\(existing.actualMode)")
                            config.displayID = existing.displayID
                            existing.movePointerHere()
                        } else {
                            // A live display cannot be reconfigured, and a
                            // second one would come up with no readable mode.
                            // Refuse with the reason rather than streaming
                            // something other than what was asked for.
                            throw StreamServerError.virtualDisplayModeMismatch(
                                requested: "\(config.width)×\(config.height)",
                                actual: "\(existing.width)×\(existing.height)"
                            )
                        }
                    } else {
                        let display = try VirtualDisplay(
                            width: config.width,
                            height: config.height,
                            name: "MacRemoteScreen",
                            // Deterministic per mode on purpose: macOS remembers a
                            // mode per monitor identity, so a varying serial would
                            // let a stale remembered mode come back.
                            serial: "mrs-\(config.width)x\(config.height)"
                        )
                        virtualDisplay = display
                        config.displayID = display.displayID
                        print("[stream] virtual display \(display.displayID) at "
                              + "\(display.actualMode)")
                        display.movePointerHere()
                    }
                } catch let e as StreamServerError {
                    throw e
                } catch {
                    // Surface this rather than quietly streaming a rescaled
                    // image: it would look almost right while costing the
                    // client CPU and resampling the text.
                    print("[stream] virtual display failed: "
                          + "\(error.localizedDescription)")
                    throw error
                }
            }
        }


        let broadcaster = TCPBroadcaster(port: config.port)
        // The handshake and the message handler are installed *before* the
        // listener starts. They used to be set after `start()`, and a client
        // retrying every 2 s could land in that gap: it was accepted with an
        // empty handshake, got frames it could not interpret, and waited for a
        // handshake that never came (observed on the appliance 2026-09-30).
        // `clone` means the client is looking at a real display of this Mac, so
        // its input may drive it. A virtual display (or the test pattern) is
        // the client's own screen: `extended`, no input.
        let capturesVirtual = virtualDisplay != nil && config.displayID == virtualDisplay?.displayID
        // MRS_FORCE_CLONE=1 lets the test pattern stand in for a real display so
        // the input path can be exercised end to end without screen capture.
        let pretendClone = ProcessInfo.processInfo.environment["MRS_FORCE_CLONE"] == "1"
        let isClone = (config.source == .screen || pretendClone) && !capturesVirtual
        let acceptInput = isClone && config.allowInput
        // Sound follows the same rule as input. MRS_AUDIO_TONE=1 sends a test tone instead of
        // the Mac's real sound; MRS_MIC_DRYRUN=1 counts the microphone bytes instead of playing.
        let env = ProcessInfo.processInfo.environment
        let audioOn = acceptInput && config.audio
        let micDry = env["MRS_MIC_DRYRUN"] == "1"
        if audioOn && config.mic && !micDry {
            micPlayback = MicPlayback(deviceHint: env["MRS_MIC_DEVICE"] ?? "")
        }
        let micOn = audioOn && config.mic && (micDry || micPlayback != nil)
        broadcaster.setHandshake(
            buildHandshake(res: config.resolutionLabel, fps: UInt(config.fps),
                           kind: "screen", codec: config.wireCodec,
                           mode: acceptInput ? "clone" : "extended",
                           audio: audioOn, mic: micOn)
        )
        if audioOn {
            let send: ([UInt8]) -> Void = { [weak broadcaster] pcm in
                for r in AudioWire.records(pcm) { broadcaster?.broadcast(r) }
            }
            if env["MRS_AUDIO_TONE"] == "1" {
                let tone = ToneSource(onPCM: send)
                tone.start()
                toneSource = tone
            } else {
                let capture = SystemAudioCapture(onPCM: send)
                capture.start()
                audioCapture = capture
            }
        }
        let injector = InputInjector()
        let targetDisplay = config.displayID
        injector.bounds = { CGDisplayBounds(targetDisplay ?? CGMainDisplayID()) }
        self.injector = injector
        if acceptInput {
            print("[stream] clone mode: client input is accepted "
                  + "(needs Accessibility access; MRS_INPUT_DRYRUN=1 logs instead)")
        }

        // Hand control records to the governor. This is the first consumer of
        // the return channel, which is what it was added for.
        broadcaster.onClientMessage = { [weak self] message in
            guard let self else { return }
            switch message {
            case .clientFPS(let fps):
                self.handleClientFPS(fps)
            case .brightness(let level):
                self.setBrightness(level)
            case .input(let events):
                if acceptInput { self.injector?.handle(events) }
            case .mic(let pcm):
                if micDry { print("[audio] mic \(pcm.count) bytes") } else { self.micPlayback?.write(pcm) }
            case .keepalive, .frameAck, .slow, .sound, .unhandled:
                // Acknowledgements bound the delay for one pushed screen (DisplaySession). The
                // broadcaster serves any number of clients and keeps its rate governor instead.
                break
            }
        }
        self.config = config
        do {
            try broadcaster.start()
        } catch {
            throw StreamServerError.listenFailed(config.port, "\(error)")
        }
        self.broadcaster = broadcaster

        if config.advertise {
            let bonjour = BonjourAdvertiser()
            bonjour.start(host: Self.localIPv4Address(), port: config.port,
                          res: config.resolutionLabel, fps: UInt(config.fps),
                          codec: config.wireCodec)
            self.bonjour = bonjour
        }

        // Capture and encoding start on the first client, not here. What is
        // built below - the listener, the advertisement, the handshake, the
        // virtual display - is the cheap part and stays up so that a client
        // connecting to an idle server is answered immediately.
        broadcaster.onClientCountChanged = { [weak self] count in
            guard let self else { return }
            if count == 0 { self.injector?.releaseAll() }
            self.setPipelineRunning(count > 0, reason: count > 0 ? "client connected" : "last client left")
            // One more viewer of a running stream: the cached keyframe is not what the frames
            // now going out refer to.
            if count > 1 { self.encoder?.requestKeyFrame() }
        }

        isRunning = true
        startStatsTimer()
        print("[stream] serving \(config.resolutionLabel)@\(config.fps) "
              + "codec=\(config.wireCodec) port=\(config.port) "
              + "(idle until a client connects)")
        delegate?.streamServerDidStart(self)
    }

    // MARK: pipeline gating

    /// Start or stop capture and encoding to follow the client count.
    ///
    /// The transitions are latched through `pipelineRunning` so a redundant
    /// count change (a second client joining, or a duplicate zero on shutdown)
    /// does not tear the stream down and build it back up again. Restarting
    /// `SCStream` is not free, and doing it on a flap would show up as exactly
    /// the stutter this is meant to remove.
    private func setPipelineRunning(_ wanted: Bool, reason: String) {
        pipelineLock.lock()
        let changed = wanted != pipelineRunning
        pipelineRunning = wanted
        pipelineLock.unlock()
        guard changed, isRunning else { return }

        if wanted {
            startPipeline()
            print("[stream] pipeline up (\(reason))")
        } else {
            stopPipeline()
            print("[stream] pipeline down (\(reason)) - capture and encode stopped")
        }
    }

    private func startPipeline() {
        // Forget the learned rate on start. A new client on a link that may now
        // be better should not inherit a floor from the last one.
        rateLock.lock()
        targetFPS = 0
        sentFPS = 0
        secondsBehind = 0
        secondsKeepingUp = 0
        lastSubmittedAt = .distantPast
        rateLock.unlock()

        let config = self.config
        quality = AdaptiveQuality(ceiling: config.bitrate)
        if config.useH264 {
            let encoder = H264Encoder(
                width: Int32(config.width), height: Int32(config.height),
                fps: Int32(config.fps), bitrate: config.bitrate,
                // The shared control, not a copy of its current value: this
                // encoder may be torn down and rebuilt several times while the
                // server runs, and each one has to encode at whatever the user
                // last asked for rather than at the value that happened to be
                // current when it was constructed.
                brightness: brightnessControl
            )
            encoder.start { [weak self] annexB, isKeyFrame in
                guard let self else { return }
                let flags: UInt8 = isKeyFrame ? Wire.flagKeyframe : 0
                if isKeyFrame { self.rememberKeyframe(annexB, flags: flags) }
                self.deliver(annexB, flags: flags)
            }
            self.encoder = encoder
            // The next client gets a decodable stream straight away rather than
            // waiting out MaxKeyFrameInterval on a possibly static screen.
            encoder.requestKeyFrame()
        }

        switch config.source {
        case .screen:
            let capture = ScreenCapture(width: config.width, height: config.height,
                                        fps: config.fps, displayID: config.displayID,
                                        showCursor: config.showCursor,
                                        captureConcurrency: config.captureConcurrency)
            capture.start(
                onFrame: { [weak self] pixels in self?.submit(pixels) },
                onError: { [weak self] message in
                    guard let self else { return }
                    print("[stream] capture error: \(message)")
                    self.delegate?.streamServer(self, didFailWith: message)
                }
            )
            self.capture = capture
        case .testPattern:
            startPatternThread(frozen: false)
        case .frozenPattern:
            startPatternThread(frozen: true)
        }
    }

    /// Tear down the expensive half of the server, keeping the listener, the
    /// advertisement, the handshake and the cached keyframe up.
    private func stopPipeline() {
        // Ordering matters less here than in stop(): a frame still in flight
        // finds no broadcaster session to write to and is dropped, which is the
        // correct outcome when nobody is listening.
        //
        // Bump the generation so the pattern thread stops on its own. Clearing
        // `patternThread` alone only drops the reference - the thread keeps
        // running and, because it captured `self` weakly but `isRunning` is
        // still true, it went on generating, encoding and broadcasting frames
        // to nobody. `stop()` has the same line and the same latent bug; it is
        // masked only because the process usually exits immediately after.
        pipelineLock.lock()
        patternGeneration &+= 1
        pipelineLock.unlock()
        patternThread = nil
        audioCapture?.stop(); audioCapture = nil
        toneSource?.stop(); toneSource = nil
        micPlayback?.stop(); micPlayback = nil
        capture?.stop()
        capture = nil
        encoder?.stop()
        encoder = nil
        quality = nil
        lastBroadcastAt = Date()
    }

    /// A client told us what rate it is managing. Hand it to the governor and
    /// apply whatever comes back.
    private func handleClientFPS(_ fps: Double) {
        // The frame-rate governor runs first and independently of the quality
        // governor, because the two answer different questions: one asks "how
        // many pictures can this link actually carry", the other asks "how many
        // bits should each cost". A refused bitrate change must not stop the
        // rate being adapted.
        adaptToClientRate(fps)
        rateLock.lock()
        let sent = sentFPS
        rateLock.unlock()
        guard let wanted = quality?.report(clientFPS: fps, sentFPS: sent) else { return }
        // A refused change is not fatal: the governor keeps its own idea of the
        // current bitrate, so it will simply try a smaller step next time
        // rather than assuming a change that did not happen.
        if encoder?.setBitrate(wanted) == true {
            config.bitrate = wanted
        }
    }

    public func stop() {
        guard isRunning else { return }
        isRunning = false

        statsTimer?.cancel()
        statsTimer = nil
        // Same generation bump as stopPipeline: `isRunning = false` above stops
        // the pattern thread anyway, but a thread already inside its body can
        // loop once more, and this is the path where a frame sent after the
        // end-of-stream record would be the one a client sees.
        pipelineLock.lock()
        patternGeneration &+= 1
        pipelineLock.unlock()
        patternThread = nil
        capture?.stop()
        capture = nil
        encoder?.stop()
        encoder = nil
        quality = nil
        pipelineLock.lock()
        pipelineRunning = false
        pipelineLock.unlock()
        bonjour?.stop()
        bonjour = nil
        // Order matters: the encoder and capture are already down, so the
        // end-of-stream record is the last thing a client sees. Closing
        // politely lets it exit 0 with a real reason instead of timing out.
        if let b = broadcaster {
            b.endStreamAndStop()
        }
        broadcaster = nil
        // The virtual display is deliberately KEPT, not destroyed.
        //
        // It used to be destroyed here, because a start/stop cycle used to
        // leave a ghost monitor behind each time. But the ghost fix belongs in
        // the create path - a stable per-mode serial, which StreamServer.start
        // already does - and destroying here bought that fix at a price that
        // turned out to be much higher.
        //
        // macOS allows one usable virtual display per process, and once
        // destroyed this process cannot make another that gets a readable
        // mode. This is a long-lived menu bar app, so "stop streaming" followed
        // by "start streaming" is an ordinary thing to do, and that pair used
        // to destroy a display and immediately try to build one - the exact
        // pattern that froze this machine when tried five times in a row in
        // mrs-vdlife, hard enough to need a reboot with the whole desktop
        // unresponsive.
        //
        // So the display outlives the stream, exactly as VirtualDisplayRegistry
        // already pools its one. It is the app's single allowance; spending it
        // on a stop would be spending it on nothing.
        if let virtualDisplay {
            // Hand the user's mouse back. start() warps it onto the virtual
            // display to make the cursor capturable, and the doc on
            // movePointerHere() has always claimed that is undone on stop -
            // which nothing did.
            virtualDisplay.restorePointer()
        }

        counterLock.lock()
        framesSent = 0
        bytesSent = 0
        lastSampleFrames = 0
        lastSampleBytes = 0
        lastSampleAt = Date()
        counterLock.unlock()
        publishStats()
        print("[stream] stopped")
    }

    /// Release the virtual display, for real, when the process is ending.
    ///
    /// `stop()` deliberately keeps it, so this is the only path that spends the
    /// app's single allowance on a teardown. Call it on app quit, where the
    /// process is not coming back and a leftover display would be a ghost for
    /// the rest of the login.
    ///
    /// After this, the process cannot make another working virtual display -
    /// that is macOS's rule, not a policy here - so nothing may call it while
    /// streaming is still possible.
    public func shutdown() {
        stop()
        guard let display = virtualDisplay else { return }
        display.restorePointer()
        if !display.destroy() {
            print("[stream] macOS kept the virtual display; it may still be listed")
        }
        virtualDisplay = nil
        print("[stream] virtual display released")
    }

    /// Set the software brightness on the streamed image.
    ///
    /// Works with no client attached and with the pipeline down: the value
    /// lives on the server, not on the encoder, so it is a plain field write and
    /// the next frame at any point picks it up. That is the whole reason the
    /// control is not an encoder method.
    ///
    /// A keyframe is requested when the value actually moves, for one specific
    /// reason. H.264 is inter-frame coded, so dimming changes every pixel - but
    /// the *encoder* only emits output when it decides a picture is worth
    /// sending, and this server is built to stay quiet on a static screen
    /// (`lastBroadcastAt` and the ten-byte keepalive exist for exactly that).
    /// Without a forced keyframe, a brightness change made over a static
    /// desktop could sit unapplied and then be applied at the next unrelated
    /// screen change, which reads as the control being ignored.
    public func setBrightness(_ value: Double) {
        guard value >= 0, value <= BrightnessLUT.most, value.isFinite else {
            print("[stream] ignoring out-of-range brightness \(value)")
            return
        }
        guard brightnessControl.set(scale: value) else { return }
        print(String(format: "[stream] brightness -> %.3f (applies to the streamed image; "
                          + "the Mac's own display is untouched)", value))
        // Safe to call on every step of a slider drag: the encoder's request is
        // a boolean, not a counter, so a burst of these collapses into one
        // forced keyframe on the next picture it actually emits.
        encoder?.requestKeyFrame()
    }

    /// Apply the current brightness to a tightly packed BGRA frame, for the
    /// raw-passthrough path.
    ///
    /// Needed because `--codec raw-bgra` has no encoder, and without this the
    /// control would appear to do nothing in exactly the mode a developer is
    /// most likely to be testing in. Returns the input untouched at full
    /// brightness, so the common case allocates nothing.
    ///
    /// Same primitive as the encoder uses, deliberately: a byte-at-a-time loop
    /// over 4.2MB measured 3.5ms per frame at 1366x768 against vImage's
    /// 0.525ms. This path ships all 4.2MB per frame on the wire regardless, so
    /// nothing here saves that, but there is no reason to make the server the
    /// bottleneck too.
    private func applyBrightness(_ packed: [UInt8], width: Int, height: Int) -> [UInt8] {
        guard let table = brightnessControl.snapshot().rgb,
              width > 0, height > 0, packed.count == width * height * 4 else { return packed }
        var out = [UInt8](repeating: 0, count: packed.count)
        let bpr = width * 4
        packed.withUnsafeBufferPointer { src in
            out.withUnsafeMutableBufferPointer { dst in
                var s = vImage_Buffer(data: UnsafeMutableRawPointer(mutating: src.baseAddress!),
                                      height: vImagePixelCount(height), width: vImagePixelCount(width),
                                      rowBytes: bpr)
                var d = vImage_Buffer(data: UnsafeMutableRawPointer(dst.baseAddress!),
                                      height: vImagePixelCount(height), width: vImagePixelCount(width),
                                      rowBytes: bpr)
                table.withUnsafeBufferPointer { t in
                    _ = vImageTableLookUp_ARGB8888(&s, &d, t.baseAddress!, t.baseAddress!,
                                                   t.baseAddress!, t.baseAddress!,
                                                   vImage_Flags(kvImageNoFlags))
                }
            }
        }
        return out
    }

    // MARK: frame submission

    /// A captured frame in; encoded or verbatim on the wire.
    private func submit(_ frame: CapturedFrame) {
        // Frame-rate governor, applied to the frames going INTO the encoder.
        //
        // Not applied to encoded output on the way out: dropping an encoded
        // frame leaves the next P-frame referencing a picture the client never
        // received, and the client then loses everything up to the next IDR.
        // That is the same mistake the client made when it dropped late frames,
        // and it cost more than it saved. Throttling here means the encoder
        // simply never sees the skipped frames, so the stream it produces is
        // self-consistent and the client's reference chain stays intact.
        //
        // Why throttle at all, when the client is the one that is slow: the
        // link delivers about 5 fps while the encoder produces 25-29. The rest
        // does not disappear, it queues in TCP and arrives after the picture it
        // depicts has been superseded - the client counted 47-62 such frames
        // per 10s window as "late". Sending what the link can actually carry
        // turns that backlog into throughput.
        //
        // The condition used to be the other way round - `if elapsed { return }`
        // - which dropped the one frame that arrived on time and encoded the
        // ones that arrived early. Against a 30 fps capture that discards about
        // every other frame, and it is why the stream sat at ~15 fps whatever
        // the target said.
        if let interval = currentFrameInterval, !frameIntervalElapsed(interval) {
            return
        }

        if let encoder {
            encoder.encodeFrame(frame)
        } else if let packed = frame.tightlyPacked {
            // Raw BGRA frames are self-contained, so every one is a keyframe.
            // Brightness has to be applied here rather than in the encoder,
            // because this path has no encoder.
            deliver(applyBrightness(packed, width: frame.width, height: frame.height),
                    flags: Wire.flagKeyframe)
        } else {
            // Biplanar 4:2:0 has no raw wire format - the client expects BGRA,
            // and shipping the planes would decode as noise. Say so once
            // rather than dropping frames silently forever.
            reportUnsupportedRawFormat()
        }
    }

    // MARK: frame rate governor

    private let rateLock = NSLock()
    private var lastSubmittedAt = Date.distantPast
    /// 0 means no limit.
    private var targetFPS: Double = 0
    /// Frames actually broadcast in the last stats second, for the governors.
    private var sentFPS: Double = 0
    private var secondsBehind = 0
    private var secondsKeepingUp = 0

    /// Minimum gap between frames handed to the encoder, or nil for no limit.
    private var currentFrameInterval: TimeInterval? {
        rateLock.lock()
        defer { rateLock.unlock() }
        guard targetFPS >= 1 else { return nil }
        return 1.0 / targetFPS
    }

    /// True when enough time has passed since the last frame we encoded.
    ///
    /// 15% early is accepted: capture timestamps jitter, and a strict `>=`
    /// against a target equal to the capture rate would drop every frame that
    /// arrived a millisecond early.
    private func frameIntervalElapsed(_ interval: TimeInterval) -> Bool {
        let now = Date()
        rateLock.lock()
        defer { rateLock.unlock() }
        guard now.timeIntervalSince(lastSubmittedAt) >= interval * 0.85 else { return false }
        lastSubmittedAt = now
        return true
    }

    /// The client told us the rate it is managing. Follow it, with headroom.
    ///
    /// Aimed slightly above the client's reported rate rather than exactly at
    /// it: the client can only report a rate it has achieved, so matching it
    /// exactly would pin the server at the floor and make recovery impossible
    /// when the link improves. 1.5x gives it somewhere to climb from, and the
    /// ceiling keeps this from ever exceeding what was asked for.
    ///
    /// The client's rate on its own is not evidence of anything: ScreenCaptureKit
    /// only delivers a frame when the screen changes, so an idle desktop makes a
    /// perfectly healthy client report 1-3 fps. Following that (`target = 1.5 x
    /// client`, which this used to be) ratcheted the stream down to ~1.5 fps
    /// whenever the user stopped moving, and then took several seconds of
    /// x1.5 steps to climb back once they started again - the sluggishness.
    ///
    /// So the signal is the client's rate *against what was sent* in the same
    /// second. Only a client that renders well under what it is given is behind,
    /// and only then is the rate held down. Otherwise the limit is lifted.
    private func adaptToClientRate(_ clientFPS: Double) {
        let ceiling = Double(max(config.fps, 1))
        rateLock.lock()
        let sent = sentFPS
        let behind = RateSignal.isBehind(clientFPS: clientFPS, sentFPS: sent)
        if behind { secondsBehind += 1; secondsKeepingUp = 0 } else { secondsKeepingUp += 1; secondsBehind = 0 }
        var wanted = targetFPS
        if secondsBehind >= 3 {
            // Aim a little above what it managed, never below a usable rate.
            wanted = min(ceiling, max(10, clientFPS * 1.25))
            secondsBehind = 0
        } else if secondsKeepingUp >= 2, targetFPS > 0 {
            wanted = targetFPS * 1.5 >= ceiling ? 0 : targetFPS * 1.5
            secondsKeepingUp = 0
        }
        let changed = wanted != targetFPS
        targetFPS = wanted
        rateLock.unlock()
        if changed {
            print(String(format: "[stream] frame rate limit -> %@ (client %.1f fps, sent %.1f)",
                         wanted == 0 ? "none" : String(format: "%.1f fps", wanted),
                         clientFPS, sent))
        }
    }

    private func reportUnsupportedRawFormat() {
        guard !warnedRawFormat else { return }
        warnedRawFormat = true
        print("[stream] raw mode cannot carry biplanar 4:2:0 frames; "
              + "use --codec h264 (the capture gives 4:2:0, which VideoToolbox "
              + "encodes natively)")
    }

    /// Wrap a keyframe as a wire record and cache it for new clients.
    private func rememberKeyframe(_ payload: [UInt8], flags: UInt8) {
        guard let broadcaster else { return }
        let ts = UInt32(Date().timeIntervalSince(startedAt) * 1000)
        broadcaster.noteKeyframe(encodeFrame(flags: flags, tsMs: ts, payload: payload))
    }

    private func deliver(_ payload: [UInt8], flags: UInt8) {
        guard let broadcaster else { return }
        let ts = UInt32(Date().timeIntervalSince(startedAt) * 1000)
        let frame = encodeFrame(flags: flags, tsMs: ts, payload: payload)
        broadcaster.broadcast(frame)
        lastBroadcastAt = Date()
        count(bytes: frame.count)
    }

    private func count(bytes: Int) {
        counterLock.lock()
        framesSent += 1
        bytesSent += bytes
        counterLock.unlock()
    }

    // MARK: test pattern

    private func startPatternThread(frozen: Bool) {
        let width = config.width
        let height = config.height
        let fps = max(config.fps, 1)
        let interval = 1.0 / Double(fps)
        pipelineLock.lock()
        patternGeneration &+= 1
        let generation = patternGeneration
        pipelineLock.unlock()
        let thread = Thread { [weak self] in
            var generator = TestPatternGenerator(width: width, height: height)
            var sentFrozenFrame = false
            // `patternGeneration` and not `isRunning`. A Foundation `Thread` is
            // not stopped by dropping the reference to it, and `isRunning`
            // stays true while the server is up, so testing it meant the
            // pattern kept generating frames after the pipeline was torn down:
            // measured at 27fps and 19% CPU with zero clients connected, and
            // every one of those frames encoded and broadcast into nothing.
            while let self, self.isPatternRunning(generation) {
                let t0 = Date()
                // A frozen pattern submits its single frame exactly once and
                // then goes quiet, so the keepalive is the only thing that
                // goes out. Re-submitting the same frame every tick would keep
                // lastBroadcastAt fresh and hide the keepalive entirely.
                if frozen {
                    if !sentFrozenFrame {
                        sentFrozenFrame = true
                        self.submit(CapturedFrame.bgra(width: width, height: height, generator.next()))
                    }
                } else {
                    self.submit(CapturedFrame.bgra(width: width, height: height, generator.next()))
                }
                let sleep = interval - Date().timeIntervalSince(t0)
                if sleep > 0 { Thread.sleep(forTimeInterval: sleep) }
            }
        }
        thread.name = "mrs.testpattern"
        thread.stackSize = 1 << 20
        patternThread = thread
        thread.start()
    }

    /// Whether the pattern thread belonging to `generation` should keep going.
    ///
    /// Generational rather than a plain boolean so a thread from a previous
    /// pipeline cannot resume if the pattern is started again: the counter moves
    /// forward on every start, and the old thread is looking at a stale value.
    private func isPatternRunning(_ generation: UInt64) -> Bool {
        pipelineLock.lock()
        defer { pipelineLock.unlock() }
        return isRunning && patternGeneration == generation
    }

    // MARK: stats

    private func startStatsTimer() {
        let timer = DispatchSource.makeTimerSource(queue: work)
        timer.schedule(deadline: .now() + 1, repeating: 1)
        timer.setEventHandler { [weak self] in self?.publishStats() }
        statsTimer = timer
        timer.resume()
    }

    private func publishStats() {
        let now = Date()
        counterLock.lock()
        let frames = framesSent
        let bytes = bytesSent
        let elapsed = now.timeIntervalSince(lastSampleAt)
        let dFrames = frames - lastSampleFrames
        let dBytes = bytes - lastSampleBytes
        if elapsed > 0 {
            lastSampleAt = now
            lastSampleFrames = frames
            lastSampleBytes = bytes
        }
        counterLock.unlock()

        // Keep the stream warm: if nothing has gone out for a couple of
        // seconds, send a ten-byte liveness ping so an idle screen does not
        // look like a dead server. A new client still gets a real keyframe on
        // connect, which is the case that actually needs to be decodable.
        //
        // Only while someone is listening. With zero clients the pipeline is
        // down, `lastBroadcastAt` is never otherwise touched, and this would
        // fire on every tick forever - broadcasting into a socket list that is
        // empty and then reporting the resulting bytes as sent.
        if broadcaster?.clientCount ?? 0 > 0,
           now.timeIntervalSince(lastBroadcastAt) > keepaliveInterval {
            broadcaster?.sendUnchanged()
            lastBroadcastAt = now
        }

        guard elapsed > 0 else { return }
        var snapshot = StreamStats()
        snapshot.clients = broadcaster?.clientCount ?? 0
        snapshot.framesSent = frames
        snapshot.bytesSent = bytes
        snapshot.uptime = now.timeIntervalSince(startedAt)
        snapshot.measuredFPS = Double(dFrames) / elapsed
        rateLock.lock()
        sentFPS = snapshot.measuredFPS
        rateLock.unlock()
        snapshot.measuredMbps = Double(dBytes) * 8 / elapsed / 1_000_000
        snapshot.virtualDisplayMode = virtualDisplay?.actualMode
        stats = snapshot
        delegate?.streamServer(self, didUpdate: snapshot)
    }

    // MARK: helpers

    /// IPv4 address of the primary interface, used for the Bonjour TXT record.
    ///
    /// This has to be the address the client can actually reach. It was
    /// 127.0.0.1 for a long time, which made the appliance discover the
    /// service, resolve it, and then connect to itself - so the WiFi path
    /// looked broken at the last step for reasons that had nothing to do
    /// with the WiFi.
    ///
    /// Written as nested statements rather than one `if let a, cond`, and
    /// the interface flags are actually used: written as a single condition
    /// with an unused `flags` binding, the body did not run at all and the
    /// function returned its 127.0.0.1 default while the interface list
    /// plainly contained en0. Skipping interfaces that are down also keeps
    /// a stale address off the wire.
    static func localIPv4Address() -> String {
        let loopback = "127.0.0.1"
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return loopback }
        defer { freeifaddrs(ifaddr) }

        var fallback: String?
        var ptr: UnsafeMutablePointer<ifaddrs>? = first
        while let current = ptr {
            if let sa = current.pointee.ifa_addr {
                if sa.pointee.sa_family == sa_family_t(AF_INET) {
                    let flags = Int32(current.pointee.ifa_flags)
                    if flags & IFF_UP != 0, flags & IFF_LOOPBACK == 0 {
                        let name = String(cString: current.pointee.ifa_name!)
                        var sin = sa.withMemoryRebound(
                            to: sockaddr_in.self, capacity: 1) { $0.pointee }
                        var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
                        if inet_ntop(AF_INET, &sin.sin_addr, &buf,
                                     socklen_t(INET_ADDRSTRLEN)) != nil {
                            let text = String(cString: buf)
                            if text != loopback {
                                // WiFi first: the appliance reaches the Mac
                                // over the LAN, not over the USB link.
                                if name == "en0" { return text }
                                if fallback == nil { fallback = text }
                            }
                        }
                    }
                }
            }
            ptr = current.pointee.ifa_next
        }
        return fallback ?? loopback
    }
}
