import CoreGraphics
import Foundation
import MRSServerPayload
import Network

/// One connected remote display: virtual display + capture + H.264 encode +
/// a dedicated TCP stream to that client. Frames flow unicast, not broadcast, and never
/// touch the main actor (FramePipe.swift); this class is the state around them.
/// Resolution comes from the display itself (native), never from the server.
@MainActor
final class DisplaySession: ObservableObject, Identifiable {
    enum State: String {
        case connecting, creatingDisplay, streaming, failed
    }

    let id = UUID()
    let display: DiscoveredDisplay

    @Published var state: State = .connecting
    @Published var statusDetail: String = ""
    /// macOS delivers no picture of the display: why, for the menu. The session goes on.
    @Published private(set) var captureProblem: String?

    private let fps: Int
    private let bitrate: Int
    /// Whether the screen's keyboard and trackpad may drive this Mac.
    private let allowInput: Bool
    /// Sent in the handshake when set; 0 = the screen keeps its own.
    private let pointerPermille: Int
    private let wantAudio: Bool
    private let wantMic: Bool
    private let micDevice: String
    private let wantCamera: Bool
    private var audioCapture: SystemAudioCapture?
    /// With our own driver: any mode, only while an app records.
    private var micFeed: MicFeed?
    /// With another loopback device: for as long as the screen mirrors a display.
    private var micPlayback: MicPlayback?
    private var cameraFeed: CameraFeed?
    private let injector = InputInjector()
    private var modeTimer: Timer?
    /// Called when the session ends by itself; whether it had been streaming for a while.
    var onFail: ((_ lasted: Bool, _ unreachable: Bool) -> Void)?
    private var streamingSince: Date?
    /// The stream mirrors a real display right now (input then drives that display, and the
    /// Mac's sound goes to the screen).
    @Published private(set) var isClone = false
    private var virtualDisplay: HostedVirtualDisplay?
    private var capture: DisplayCapture?
    private var pipe: FramePipe?
    private var connection: NWConnection?
    /// The connection's callbacks, the capture's frames and the pipe all run here.
    private let queue: DispatchQueue
    /// Keeps App Nap away from a menu bar app that is streaming.
    private var activity: NSObjectProtocol?

    var label: String { display.displayName }
    var width: Int { display.width > 0 ? display.width : 1920 }
    var height: Int { display.height > 0 ? display.height : 1080 }
    var resolutionLabel: String { "\(width)×\(height)@\(fps)" }

    /// Fixed at creation: a live display cannot be reconfigured.
    private let refreshRate: Double

    init(display: DiscoveredDisplay, fps: Int, bitrate: Int, allowInput: Bool = true,
         invertScroll: Bool = false, pointerPermille: Int = 0, audio: Bool = true, mic: Bool = true, micDevice: String = "",
         camera: Bool = true,
         refreshRate: Double = 60) {
        self.display = display
        queue = DispatchQueue(label: "mrs.session.\(display.id)", qos: .userInteractive)
        self.fps = fps
        self.bitrate = bitrate
        self.allowInput = allowInput
        injector.invertScroll = invertScroll
        self.pointerPermille = pointerPermille
        self.wantAudio = audio && allowInput
        self.wantMic = mic
        self.micDevice = micDevice
        self.wantCamera = camera
        self.refreshRate = refreshRate
    }

    // MARK: lifecycle

    func start() {
        statusDetail = "resolving \(display.displayName)…"
        let endpoint = NWEndpoint.hostPort(
            host: NWEndpoint.Host(display.host),
            port: NWEndpoint.Port(rawValue: display.port)!
        )
        let tcp = NWProtocolTCP.Options()
        // Every record is complete when it is sent; Nagle would hold the tail of a frame back
        // until the screen has acknowledged the rest.
        tcp.noDelay = true
        let parameters = NWParameters(tls: nil, tcp: tcp)
        // WiFi's video queue: ahead of downloads on the same network.
        parameters.serviceClass = .interactiveVideo
        let connection = NWConnection(to: endpoint, using: parameters)
        self.connection = connection

        connection.stateUpdateHandler = { [weak self] state in
            Task { @MainActor in self?.handleConnectionState(state) }
        }
        connection.start(queue: queue)
    }

    private func handleConnectionState(_ state: NWConnection.State) {
        switch state {
        case .ready:
            print("[session \(label)] connected to client")
            createDisplayAndStream()
        case .failed(let error):
            fail("connection failed: \(error)", unreachable: true)
        case .waiting(let error):
            // Nobody listening (the screen is restarting its client). The connection would wait for
            // a network change, not for the screen; failing it lets the manager try again.
            fail("cannot reach it yet, trying again (\(error.localizedDescription))", unreachable: true)
        case .cancelled:
            break
        default:
            break
        }
    }

    private func createDisplayAndStream() {
        guard let connection else { return }
        activity = ProcessInfo.processInfo.beginActivity(
            options: .userInitiatedAllowingIdleSystemSleep, reason: "streaming to \(label)")
        state = .creatingDisplay
        statusDetail = "creating \(width)×\(height) virtual display…"

        let identity = VirtualDisplayIdentity(
            width: width,
            height: height,
            serial: "mrs-\(display.id.suffix(8))",
            // The appliance's machine name ("Violet Shark"), so Displays settings and the
            // menu call the screen what the appliance itself shows.
            name: display.name
        )
        // Each screen's display lives in its own helper process, so turning the screen off
        // (or the appliance closing its lid) removes it from the Mac for real.
        let virtual: HostedVirtualDisplay
        do {
            virtual = try HostedVirtualDisplay(identity: identity, refreshRate: refreshRate)
        } catch {
            fail("\(error.localizedDescription)")
            return
        }
        virtualDisplay = virtual
        print("[session \(label)] virtual display \(virtual.displayID) (\(width)×\(height))")
        // `showsCursor` can only composite a cursor that exists on the captured
        // display. A virtual display placed beside the built-in one has none, so
        // without this the streamed image is cursorless - which reads as a
        // broken remote desktop rather than as a missing glyph. The broadcast
        // path has always done this (StreamServer.swift:186); this path did not.
        virtual.movePointerHere()

        // Handshake: describe the stream the client is about to receive.
        // The screen may be dragged into a mirror set at any time (System Settings >
        // Displays): while it mirrors a real display its input drives that display, and the
        // appliance is told whenever that changes.
        isClone = Self.controlTarget(of: virtual.displayID) != nil
        // Prepared up front so the handshake can say what it will carry; sound only flows while
        // the stream is a clone (see syncAudio).
        let micOnDemand = wantMic && micDevice.isEmpty && MicDriver.installed
        if wantMic && !micOnDemand && wantAudio { micPlayback = MicPlayback(deviceHint: micDevice) }
        // The address the stream really goes to: the screen gives its camera to no other.
        var cameraToken: String?
        if wantCamera, OBSCamera.installed, case .hostPort(let host, _)? = connection.currentPath?.remoteEndpoint {
            let token = CameraFeed.newToken()
            cameraToken = token
            cameraFeed = CameraFeed(host: host, pushPort: display.port, token: token, label: label)
        }
        let handshake = buildHandshake(
            res: "\(width)x\(height)",
            fps: UInt(fps),
            kind: "screen",
            codec: "h264-annexb",
            mode: isClone && allowInput ? "clone" : "extended",
            audio: wantAudio, mic: micOnDemand || micPlayback != nil,
            micOnDemand: micOnDemand, cameraToken: cameraToken,
            pointerPermille: pointerPermille > 0 ? pointerPermille : nil
        )
        let pipe = FramePipe(label: label, connection: connection, queue: queue,
                             width: width, height: height, fps: fps, bitrate: bitrate, easy: display.slow)
        self.pipe = pipe
        pipe.send(handshake)
        Self.receive(on: connection, pipe: pipe, label: label, parser: ControlRecordParser(),
                     onMessages: { [weak self] messages in for m in messages { self?.handle(m) } },
                     onClosed: { [weak self] why in
                         guard let self, self.connection === connection else { return }
                         self.fail(why)
                     })
        syncAudio()
        if micOnDemand {
            let feed = MicFeed { [weak pipe] want in
                pipe?.send(encodeControl(flags: Wire.flagWant, tsMs: 0, payload: [want ? Wire.wantMic : 0]))
            }
            feed.start()
            micFeed = feed
        }
        cameraFeed?.start()
        let virtualID = virtual.displayID
        modeTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            Task { @MainActor in
                self?.checkMode(virtualID)
                self?.checkRest()
            }
        }

        // Encode + stream the virtual display's content.
        let firstFrame = OnceFlag()
        let capture = DisplayCapture(
            displayID: virtual.displayID, width: width, height: height, fps: fps, queue: queue,
            onFrame: { [weak self, weak pipe] frame in
                pipe?.submit(frame)
                if firstFrame.testAndSet() { Task { @MainActor in self?.didStartStreaming() } }
            },
            onError: { [weak self] message in Task { @MainActor in self?.fail(message) } },
            onSilent: { [weak self] message in Task { @MainActor in self?.captureProblem = message } })
        capture.start()
        self.capture = capture
    }

    private func didStartStreaming() {
        guard state == .creatingDisplay else { return }
        state = .streaming
        statusDetail = "streaming"
        streamingSince = Date()
    }

    func disconnect() {
        print("[session \(label)] disconnecting")
        teardown()
        state = .failed
        statusDetail = "disconnected"
    }

    private func fail(_ message: String, unreachable: Bool = false) {
        guard state != .failed else { return }
        NSLog("[session %@] FAILED: %@", label, message)
        teardown()
        state = .failed
        statusDetail = message
        onFail?(streamingSince.map { Date().timeIntervalSince($0) > 30 } ?? false, unreachable)
    }

    private func teardown() {
        modeTimer?.invalidate()
        modeTimer = nil
        injector.releaseAll()
        audioCapture?.stop()
        audioCapture = nil
        micPlayback?.stop()
        micPlayback = nil
        micFeed?.stop()
        micFeed = nil
        cameraFeed?.stop()
        cameraFeed = nil
        capture?.stop()
        capture = nil
        pipe?.stop()
        pipe = nil
        if let activity { ProcessInfo.processInfo.endActivity(activity) }
        activity = nil
        connection?.cancel()
        connection = nil
        // Give the user's mouse back before anything else: it was moved onto
        // the virtual display to make the cursor capturable, and leaving it
        // there after a disconnect is exactly the "this app is broken"
        // feeling we are trying to avoid.
        virtualDisplay?.restorePointer()
        // Remove the screen from the Mac: its helper process withdraws the display and exits.
        virtualDisplay?.stop()
        virtualDisplay = nil
    }

    // MARK: mirror mode and input

    /// The display this one mirrors, if it is in a mirror set as a secondary.
    private static func mirrorMaster(of id: CGDirectDisplayID) -> CGDirectDisplayID? {
        let master = CGDisplayMirrorsDisplay(id)
        return master == kCGNullDirectDisplay ? nil : master
    }

    /// Where the screen's keyboard and trackpad should land, or nil while it is only an extra
    /// display beside the Mac's own. The screen drives the Mac when it shows what the user works
    /// on: it mirrors a real display (input goes to that one), it is the main display, or other
    /// displays mirror it (moving the main display to the screen means using the Mac from there).
    private static func controlTarget(of id: CGDirectDisplayID) -> CGDirectDisplayID? {
        if let master = mirrorMaster(of: id) { return master }
        if CGMainDisplayID() == id { return id }
        var count: UInt32 = 0
        guard CGGetOnlineDisplayList(0, nil, &count) == .success, count > 0 else { return nil }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetOnlineDisplayList(count, &ids, &count) == .success else { return nil }
        return ids.prefix(Int(count)).contains { $0 != id && CGDisplayMirrorsDisplay($0) == id } ? id : nil
    }

    private func checkMode(_ virtualID: CGDirectDisplayID) {
        let clone = Self.controlTarget(of: virtualID) != nil
        guard clone != isClone else { return }
        isClone = clone
        print("[session \(label)] now \(clone ? "a mirror of the screen in use" : "an extended display (its input stays on it)")")
        pipe?.send(encodeControl(flags: clone && allowInput ? Wire.flagModeClone : Wire.flagModeExtended, tsMs: 0))
        if !clone { injector.releaseAll() }
        syncAudio()
    }

    /// Any input, the screen's own included, ends the rest within a second.
    private func checkRest() {
        guard let pipe else { return }
        let idle = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: CGEventType(rawValue: ~0)!)
        let session = idle < 10 ? nil : CGSessionCopyCurrentDictionary() as? [String: Any]
        let rest = session?["CGSSessionScreenIsLocked"] as? Bool ?? false
        queue.async { pipe.rest(rest) }
    }

    /// The Mac's sound goes to the screen exactly while the screen mirrors a real display.
    private func syncAudio() {
        guard wantAudio, let pipe else { return }
        if isClone && audioCapture == nil {
            let capture = SystemAudioCapture { [weak pipe] pcm in pipe?.sound(pcm) }
            capture.start()
            audioCapture = capture
        } else if !isClone, let capture = audioCapture {
            capture.stop()
            audioCapture = nil
        }
    }

    /// Read what the screen sends, on the connection's queue. Acknowledgements and brightness go
    /// straight to the pipe; the rest goes to the main thread, in order.
    private nonisolated static func receive(
        on connection: NWConnection, pipe: FramePipe, label: String, parser: ControlRecordParser,
        onMessages: @escaping @MainActor ([ClientMessage]) -> Void,
        onClosed: @escaping @MainActor (String) -> Void
    ) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { data, _, done, error in
            var parser = parser
            if let data, !data.isEmpty {
                if let messages = parser.feed(data) {
                    var rest: [ClientMessage] = []
                    for message in messages {
                        switch message {
                        case .frameAck(let ts): pipe.acked(ts)
                        case .brightness(let level): pipe.setBrightness(level)
                        case .slow: pipe.makeEasy()
                        case .sound(let bits): pipe.wantsSound(bits)
                        case .clientFPS, .keepalive: break
                        default: rest.append(message)
                        }
                    }
                    if !rest.isEmpty {
                        DispatchQueue.main.async { MainActor.assumeIsolated { onMessages(rest) } }
                    }
                } else {
                    print("[session \(label)] malformed control data from the screen; ignored")
                }
            }
            if error != nil || done {
                let why = error.map { "receive failed: \($0)" } ?? "the screen closed the connection"
                DispatchQueue.main.async { MainActor.assumeIsolated { onClosed(why) } }
                return
            }
            receive(on: connection, pipe: pipe, label: label, parser: parser,
                    onMessages: onMessages, onClosed: onClosed)
        }
    }

    private func handle(_ message: ClientMessage) {
        switch message {
        case .input(let events):
            guard allowInput, let virtual = virtualDisplay else { return }
            // A clone drives the display it mirrors; an extended display drives itself, the
            // pointer starting on it and kept there.
            let target = Self.controlTarget(of: virtual.displayID) ?? virtual.displayID
            injector.bounds = { CGDisplayBounds(target) }
            injector.handle(events)
        case .mic(let pcm):
            if let micFeed { micFeed.write(pcm) } else if isClone { micPlayback?.write(pcm) }
        case .frameAck, .brightness, .clientFPS, .keepalive, .slow, .sound, .unhandled:
            break // most are FramePipe's, see `receive`
        }
    }
}

/// True once, for the first caller; confined to one queue.
private final class OnceFlag: @unchecked Sendable {
    private var fired = false
    func testAndSet() -> Bool {
        defer { fired = true }
        return !fired
    }
}
