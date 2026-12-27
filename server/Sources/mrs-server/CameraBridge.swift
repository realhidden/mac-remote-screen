import CoreMedia
import CoreMediaIO
import CoreVideo
import Foundation
import Network
import os
import VideoToolbox

/// Where the screen's camera pictures go: 1920x1080 BGRA.
public protocol CameraSink: AnyObject {
    /// An app is looking at it now. While it is open this may disturb the picture for a moment.
    func watched() -> Bool
    func open() -> Bool
    func show(_ picture: CVPixelBuffer)
    func close()
}

/// The virtual camera of OBS, whose extension stays installed and working without OBS running. A
/// camera extension of our own would need a paid developer account. It has a stream apps read and
/// one ("sink") that takes pictures.
public final class OBSCamera: CameraSink {
    private var device: CMIOObjectID = 0
    private var stream: CMIOStreamID = 0
    private var queue: CMSimpleQueue?
    private var last: CVPixelBuffer?

    public init() {}

    public static var installed: Bool { find() != nil }

    public func watched() -> Bool {
        guard let (device, _) = Self.find() else { return false }
        func inUse() -> Bool { Self.u32(device, kCMIODevicePropertyDeviceIsRunningSomewhere) == 1 }
        guard queue != nil else { return inUse() }
        // Feeding it counts as using it. Pause: without anybody else the signal goes within 4 ms.
        // Watchers may get one picture of OBS's placeholder, so this is not for every second.
        CMIODeviceStopStream(self.device, stream)
        let until = Date().addingTimeInterval(0.008)
        while inUse() {
            if Date() > until {
                guard CMIODeviceStartStream(self.device, stream) == noErr else { break }
                if let last { show(last) }
                return true
            }
            usleep(500)
        }
        (queue, last) = (nil, nil)
        return false
    }

    public func open() -> Bool {
        guard let (device, stream) = Self.find() else { return false }
        var q: Unmanaged<CMSimpleQueue>?
        guard CMIOStreamCopyBufferQueue(stream, { _, _, _ in }, nil, &q) == noErr, let queue = q?.takeRetainedValue(),
              CMIODeviceStartStream(device, stream) == noErr else { return false }
        (self.device, self.stream, self.queue) = (device, stream, queue)
        return true
    }

    public func show(_ picture: CVPixelBuffer) {
        last = picture
        guard let queue, CMSimpleQueueGetCount(queue) < CMSimpleQueueGetCapacity(queue) else { return }
        var format: CMFormatDescription?
        CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: picture, formatDescriptionOut: &format)
        guard let format else { return }
        var timing = CMSampleTimingInfo(duration: .invalid,
                                        presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
                                        decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: picture, formatDescription: format,
                                                 sampleTiming: &timing, sampleBufferOut: &sample)
        guard let sample else { return }
        let p = Unmanaged.passRetained(sample) // the reader of the queue releases it
        if CMSimpleQueueEnqueue(queue, element: p.toOpaque()) != noErr { p.release() }
    }

    public func close() {
        guard queue != nil else { return }
        CMIODeviceStopStream(device, stream)
        (queue, last) = (nil, nil)
    }

    // MARK: CoreMediaIO

    private static func address(_ selector: Int) -> CMIOObjectPropertyAddress {
        CMIOObjectPropertyAddress(mSelector: UInt32(selector), mScope: UInt32(kCMIOObjectPropertyScopeGlobal),
                                  mElement: UInt32(kCMIOObjectPropertyElementMain))
    }

    private static func u32(_ object: CMIOObjectID, _ selector: Int) -> UInt32? {
        var a = address(selector), used: UInt32 = 0, v: UInt32 = 0
        return CMIOObjectGetPropertyData(object, &a, 0, nil, 4, &used, &v) == noErr ? v : nil
    }

    private static func ids(_ object: CMIOObjectID, _ selector: Int) -> [UInt32] {
        var a = address(selector), size: UInt32 = 0, used: UInt32 = 0
        guard CMIOObjectGetPropertyDataSize(object, &a, 0, nil, &size) == noErr, size > 0 else { return [] }
        var v = [UInt32](repeating: 0, count: Int(size) / 4)
        guard CMIOObjectGetPropertyData(object, &a, 0, nil, size, &used, &v) == noErr else { return [] }
        return Array(v.prefix(Int(used) / 4))
    }

    private static func name(_ object: CMIOObjectID) -> String {
        var a = address(kCMIOObjectPropertyName), used: UInt32 = 0
        var s: Unmanaged<CFString>?
        let size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        guard CMIOObjectGetPropertyData(object, &a, 0, nil, size, &used, &s) == noErr else { return "" }
        return (s?.takeRetainedValue() as String?) ?? ""
    }

    private static func find() -> (CMIOObjectID, CMIOStreamID)? {
        for d in ids(CMIOObjectID(kCMIOObjectSystemObject), kCMIOHardwarePropertyDevices) where name(d).hasPrefix("OBS") {
            // Direction 0 takes pictures, 1 gives them.
            if let s = ids(d, kCMIODevicePropertyStreams).first(where: { u32($0, kCMIOStreamPropertyDirection) == 0 }) {
                return (d, s)
            }
        }
        return nil
    }
}

/// The camera's H.264 to 1920x1080 BGRA pictures, with black bars where the shape differs.
final class CameraDecoder {
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var parameters: [Data] = []
    private var scaler: VTPixelTransferSession?
    private var pool: CVPixelBufferPool?

    init() {
        let out: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey: 1920, kCVPixelBufferHeightKey: 1080,
            kCVPixelBufferIOSurfacePropertiesKey: [CFString: Any](),
        ]
        CVPixelBufferPoolCreate(nil, nil, out as CFDictionary, &pool)
        VTPixelTransferSessionCreate(allocator: nil, pixelTransferSessionOut: &scaler)
        if let scaler {
            VTSessionSetProperty(scaler, key: kVTPixelTransferPropertyKey_ScalingMode, value: kVTScalingMode_Letterbox)
        }
    }

    deinit { if let session { VTDecompressionSessionInvalidate(session) } }

    /// The NAL units of an Annex B access unit.
    static func units(_ d: Data) -> [Data] {
        let b = [UInt8](d)
        var out: [Data] = [], start: Int?, i = 0
        while i + 3 <= b.count {
            if b[i] == 0, b[i + 1] == 0, b[i + 2] == 1 {
                if let s = start { out.append(Data(b[s..<(i > s && b[i - 1] == 0 ? i - 1 : i)])) }
                start = i + 3
                i += 3
            } else { i += 1 }
        }
        if let s = start, s < b.count { out.append(Data(b[s...])) }
        return out.filter { !$0.isEmpty }
    }

    func decode(_ annexB: Data) -> CVPixelBuffer? {
        let units = Self.units(annexB)
        let sets = units.filter { [7, 8].contains($0[0] & 0x1F) }
        if sets.count == 2, sets != parameters { open(sets) }
        guard let session, let format else { return nil }
        // VideoToolbox wants lengths where Annex B has start codes.
        var picture = Data()
        for u in units where [1, 5].contains(u[0] & 0x1F) {
            withUnsafeBytes(of: UInt32(u.count).bigEndian) { picture.append(contentsOf: $0) }
            picture.append(u)
        }
        guard !picture.isEmpty else { return nil }
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: nil, memoryBlock: nil, blockLength: picture.count, blockAllocator: nil, customBlockSource: nil,
            offsetToData: 0, dataLength: picture.count, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block) == noErr, let block,
            picture.withUnsafeBytes({ CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block,
                                                                    offsetIntoDestination: 0, dataLength: picture.count) }) == noErr
        else { return nil }
        var sample: CMSampleBuffer?
        var bytes = picture.count
        CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                  sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1,
                                  sampleSizeArray: &bytes, sampleBufferOut: &sample)
        guard let sample else { return nil }
        // Without the asynchronous flag the handler has run when this returns.
        var small: CVPixelBuffer?
        VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], infoFlagsOut: nil) { status, _, image, _, _ in
            if status == noErr { small = image }
        }
        var big: CVPixelBuffer?
        guard let small, let pool, let scaler, CVPixelBufferPoolCreatePixelBuffer(nil, pool, &big) == kCVReturnSuccess,
              let big, VTPixelTransferSessionTransferImage(scaler, from: small, to: big) == noErr else { return nil }
        return big
    }

    private func open(_ sets: [Data]) {
        if let session { VTDecompressionSessionInvalidate(session) }
        (session, format, parameters) = (nil, nil, sets)
        let (a, b) = ([UInt8](sets[0]), [UInt8](sets[1]))
        a.withUnsafeBufferPointer { a in
            b.withUnsafeBufferPointer { b in
                _ = CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: nil, parameterSetCount: 2, parameterSetPointers: [a.baseAddress!, b.baseAddress!],
                    parameterSetSizes: [a.count, b.count], nalUnitHeaderLength: 4, formatDescriptionOut: &format)
            }
        }
        guard let format else { return }
        VTDecompressionSessionCreate(allocator: nil, formatDescription: format, decoderSpecification: nil,
                                     imageBufferAttributes: nil, outputCallback: nil, decompressionSessionOut: &session)
    }
}

/// Says when some app began or stopped using a camera, microphone or screen recording: Control
/// Center logs it. There is no notification for it.
final class SensorLog {
    private let process = Process()

    init?(onChange: @escaping () -> Void) {
        let out = Pipe()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/log")
        process.arguments = ["stream", "--style", "compact", "--predicate",
                             "subsystem == 'com.apple.controlcenter' AND category == 'sensor-indicators'"
                                 + " AND eventMessage BEGINSWITH 'Sorted active'"]
        process.standardOutput = out
        process.standardError = FileHandle.nullDevice
        out.fileHandleForReading.readabilityHandler = { h in
            if h.availableData.isEmpty { h.readabilityHandler = nil } else { onChange() }
        }
        do { try process.run() } catch { return nil }
    }

    deinit { process.terminate() }
}

/// The screen's camera as a camera of this Mac: fetched over a connection of its own while an app
/// looks at the virtual camera, and only then (common/src/lib.rs `camera`).
public final class CameraFeed: @unchecked Sendable {
    public static let portOffset: UInt16 = 2
    private static let hello = Array("MRSC".utf8)
    private static let maxPicture = 1 << 20
    private static let log = Logger(subsystem: "mrs.camera", category: "camera")
    /// How often to see whether anybody still watches, without a sign that this changed.
    private static let checkInterval = 120.0

    /// Several screens, one virtual camera: the first with a camera has it until it stops.
    private static let ownerLock = NSLock()
    private nonisolated(unsafe) static var owner: ObjectIdentifier?

    private let endpoint: NWEndpoint
    private let token: String
    private let label: String
    private let sink: CameraSink
    private let queue = DispatchQueue(label: "hu.hidden.mrs.camera", qos: .userInitiated)
    private var timer: DispatchSourceTimer?
    private var connection: NWConnection?
    private var decoder = CameraDecoder()
    private var received = Data()
    private var pictures = 0
    /// After a failure: not before this. The screen without a camera is not asked again until
    /// the app has let go of the virtual camera.
    private var retryAt = Date.distantPast
    private var noCamera = false
    private var sensors: SensorLog?
    private var nextCheck = Date.distantPast

    public init(host: NWEndpoint.Host, pushPort: UInt16, token: String, label: String, sink: CameraSink = OBSCamera()) {
        endpoint = .hostPort(host: host, port: NWEndpoint.Port(rawValue: pushPort &+ Self.portOffset) ?? 1)
        self.token = token
        self.label = label
        self.sink = sink
    }

    /// 32 hex digits; the screen gives its camera only to who knows them.
    public static func newToken() -> String {
        var g = SystemRandomNumberGenerator()
        return (0..<16).map { _ in String(format: "%02x", UInt8.random(in: 0...255, using: &g)) }.joined()
    }

    public func start() {
        queue.async { [self] in
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now(), repeating: 1, leeway: .milliseconds(100))
            t.setEventHandler { [weak self] in self?.check() }
            t.resume()
            timer = t
        }
    }

    public func stop() {
        queue.sync {
            timer?.cancel()
            timer = nil
            hangUp()
        }
    }

    private func check() {
        if pictures > 0 {
            guard Date() >= nextCheck else { return }
            nextCheck = Date().addingTimeInterval(Self.checkInterval)
        }
        if !sink.watched() {
            noCamera = false
            if connection != nil { say("off after \(pictures) pictures") }
            hangUp()
        } else if connection == nil, !noCamera, Date() >= retryAt, claim() {
            dial()
        }
    }

    /// An app may have let go of a camera. It logs it a moment before it is done.
    func viewersMayHaveChanged() {
        queue.async { self.nextCheck = min(self.nextCheck, Date().addingTimeInterval(0.5)) }
    }

    private func say(_ what: String) { Self.log.notice("[\(self.label, privacy: .public)] \(what, privacy: .public)") }

    private func claim() -> Bool {
        Self.ownerLock.withLock {
            if Self.owner == nil { Self.owner = ObjectIdentifier(self) }
            return Self.owner == ObjectIdentifier(self)
        }
    }

    private func hangUp() {
        connection?.stateUpdateHandler = nil
        connection?.cancel()
        connection = nil
        sensors = nil
        received = Data()
        if pictures > 0 { sink.close() }
        pictures = 0
        Self.ownerLock.withLock { if Self.owner == ObjectIdentifier(self) { Self.owner = nil } }
    }

    private func fail(_ why: String) {
        say(why)
        retryAt = Date().addingTimeInterval(3)
        hangUp()
    }

    private func dial() {
        decoder = CameraDecoder()
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        tcp.connectionTimeout = 5
        let c = NWConnection(to: endpoint, using: NWParameters(tls: nil, tcp: tcp))
        connection = c
        c.stateUpdateHandler = { [weak self, weak c] state in
            guard let self, let c, c === self.connection else { return }
            switch state {
            case .failed(let e), .waiting(let e): self.fail("cannot reach the camera: \(e)")
            default: break
            }
        }
        c.start(queue: queue)
        c.send(content: Data(Self.hello + Array(token.utf8)), completion: .contentProcessed { _ in })
        receive(c)
    }

    private func receive(_ c: NWConnection) {
        c.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { [weak self] data, _, done, error in
            guard let self, c === self.connection else { return }
            if let data {
                self.received.append(data)
                self.parse()
            }
            guard c === self.connection else { return } // parse() hung up
            if done || error != nil { return self.fail("the screen closed the camera") }
            self.receive(c)
        }
    }

    private func parse() {
        var newest: CVPixelBuffer?
        while received.count >= Wire.frameHeaderLen {
            let h = [UInt8](received.prefix(Wire.frameHeaderLen))
            let length = h[6...].reduce(0) { $0 << 8 | Int($1) }
            guard h[0] == Wire.frameMagic, length <= Self.maxPicture else { return fail("malformed camera data") }
            if h[1] & Wire.flagEndOfStream != 0 {
                noCamera = true
                return fail("this screen has no camera")
            }
            guard received.count >= Wire.frameHeaderLen + length else { break }
            // Each builds on the one before, so all are decoded and the last is shown.
            newest = decoder.decode(Data(received.dropFirst(Wire.frameHeaderLen).prefix(length))) ?? newest
            received = Data(received.dropFirst(Wire.frameHeaderLen + length))
        }
        guard let picture = newest else { return }
        if pictures == 0 {
            guard sink.open() else { return fail("the virtual camera takes no pictures") }
            say("on")
            nextCheck = Date().addingTimeInterval(Self.checkInterval)
            sensors = SensorLog { [weak self] in self?.viewersMayHaveChanged() }
        }
        pictures += 1
        sink.show(picture)
    }
}
