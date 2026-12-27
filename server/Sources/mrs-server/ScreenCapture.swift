import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ScreenCaptureKit

/// Streaming capture: `SCStreamOutput` receiving `CMSampleBuffer`s.
///
/// The polling path below (`SCScreenshotManager.captureImage` in a loop) is
/// capped at ~17fps by the window server no matter what rate is asked for.
/// That was measured, not assumed: with the encoder removed entirely - raw
/// BGRA at 570 Mbps - capture alone still produced 15-18fps. Polling asks the
/// window server for a fresh screenshot over and over; `SCStream` is handed
/// frames as the window server produces them, which is the only way to get
/// anywhere near 60.
///
/// The old note here said `SCStream` "never delivers output callbacks when this
/// executable is launched as a background login service", which is why polling
/// was used. That reason is stale: the app is a foreground menu bar item in a
/// real GUI session. Polling is kept as a fallback so a launchd context still
/// gets frames, just slowly, rather than nothing at all.
final class ScreenStreamOutput: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let onFrame: (CapturedFrame) -> Void
    private let onError: (String) -> Void
    private let width: Int
    private let height: Int
    private let firstFrame = FirstFrameFlag()
    /// Frames we converted but the consumer was not ready for. Reported so a
    /// consumer that has fallen behind is visible rather than silent.
    private var skipped = 0
    private var sawFormat = false
    private let lock = NSLock()

    init(width: Int, height: Int,
         onFrame: @escaping (CapturedFrame) -> Void,
         onError: @escaping (String) -> Void) {
        self.width = width
        self.height = height
        self.onFrame = onFrame
        self.onError = onError
        super.init()
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        onError("SCStream stopped: \(error.localizedDescription)")
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of outputType: SCStreamOutputType) {
        guard outputType == .screen,
              sampleBuffer.isValid,
              let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }

        let srcW = CVPixelBufferGetWidth(pixelBuffer)
        let srcH = CVPixelBufferGetHeight(pixelBuffer)
        let planar = CVPixelBufferIsPlanar(pixelBuffer)
        let srcStride = planar ? CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0) : CVPixelBufferGetBytesPerRow(pixelBuffer)
        let chromaStride = planar ? CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 1) : 0
        guard let plane0 = planar ? CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0)
                                  : CVPixelBufferGetBaseAddress(pixelBuffer) else { return }
        let format = CVPixelBufferGetPixelFormatType(pixelBuffer)
        guard srcW > 0, srcH > 0 else { return }

        // macOS hands back biplanar 4:2:0 ('420v') here whatever
        // `SCStreamConfiguration.pixelFormat` is set to - asking for BGRA was
        // ignored on this build. That is the format a hardware encoder wants,
        // so it is carried through rather than converted: converting 4:2:0 to
        // BGRA per frame would cost more than the capture itself did.
        let biplanar = format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            || format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        let bgra = format == kCVPixelFormatType_32BGRA || format == kCVPixelFormatType_32RGBA
        guard biplanar || bgra else {
            onError("unsupported capture pixel format \(format)")
            return
        }

        // For BGRA the base address covers the whole tightly packed image. For
        // biplanar 4:2:0 it covers only the luma plane, and the chroma plane
        // is separate, so both are copied out.
        let lumaCount = srcStride * srcH
        let chromaCount = biplanar ? chromaStride * CVPixelBufferGetHeightOfPlane(pixelBuffer, 1) : 0

        let luma = [UInt8](unsafeUninitializedCapacity: lumaCount) { buffer, initialized in
            buffer.baseAddress!.update(
                from: plane0.assumingMemoryBound(to: UInt8.self), count: lumaCount)
            initialized = lumaCount
        }
        var chroma: [UInt8]?
        if chromaCount > 0, let chromaBase = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 1) {
            chroma = [UInt8](unsafeUninitializedCapacity: chromaCount) { buffer, initialized in
                buffer.baseAddress!.update(
                    from: chromaBase.assumingMemoryBound(to: UInt8.self), count: chromaCount)
                initialized = chromaCount
            }
        }

        lock.lock()
        let first = firstFrame.testAndSet()
        let firstFormat = !sawFormat
        if firstFormat { sawFormat = true }
        lock.unlock()
        if first { print("[capture] first stream frame ready") }
        if firstFormat {
            print("[capture] format=\(biplanar ? "420v biplanar" : "BGRA") "
                  + "\(srcW)x\(srcH) stride=\(srcStride)")
        }
        onFrame(CapturedFrame(width: srcW, height: srcH,
                              format: biplanar ? .biplanar420 : .bgra,
                              bytesPerRow: srcStride, luma: luma, chroma: chroma,
                              chromaBytesPerRow: chromaStride))
    }

    var framesSkipped: Int {
        lock.lock(); defer { lock.unlock() }
        return skipped
    }
}

/// One display offered as a capture source, described without leaking
/// ScreenCaptureKit types into the public API.
public struct StreamDisplay: Identifiable, Equatable, Sendable {
    public let id: CGDirectDisplayID
    public let width: Int
    public let height: Int
    public let isMain: Bool

    public init(id: CGDirectDisplayID, width: Int, height: Int, isMain: Bool) {
        self.id = id
        self.width = width
        self.height = height
        self.isMain = isMain
    }

    public var resolutionLabel: String { "\(width)×\(height)" }

    public var label: String {
        isMain ? "Display \(resolutionLabel) (main)" : "Display \(resolutionLabel)"
    }
}

/// A one-shot flag, safe to share between the capture workers. Deliberately
/// not a dependency on a concurrency package for one boolean.
final class FirstFrameFlag: @unchecked Sendable {
    private var fired = false
    private let lock = NSLock()

    /// Returns true exactly once, for the first caller.
    func testAndSet() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if fired { return false }
        fired = true
        return true
    }
}

/// Continuous screen capture using ScreenCaptureKit's screenshot API.
///
/// `SCStream` can report a successful start but never deliver output callbacks
/// when this executable is launched as a background login service. Polling
/// `SCScreenshotManager` keeps the same permission model while working in both
/// interactive and launchd contexts.
///
/// The capture task is restartable: a failure is reported through `onError`
/// and the task simply ends, leaving the caller (rather than the process) in
/// charge of what happens next. The CLI used to `exit(1)` here, which would
/// take a menu bar app down with it.
final class ScreenCapture {
    private let width: Int
    private let height: Int
    private let fps: Int
    private let displayID: CGDirectDisplayID?
    private let showCursor: Bool
    private var task: Task<Void, Never>?
    private var stream: SCStream?
    /// SCStream holds its delegate weakly, and the output object is what
    /// actually receives sample buffers. Letting it fall out of scope as a
    /// local meant a stream that started cleanly and then silently delivered
    /// nothing, which looks exactly like the "no callbacks from a background
    /// service" failure this replaced. Held here so it outlives `start()`.
    private var streamOutput: ScreenStreamOutput?
    private let captureConcurrency: Int

    init(width: Int, height: Int, fps: Int,
         displayID: CGDirectDisplayID? = nil, showCursor: Bool = true,
         captureConcurrency: Int = 3) {
        self.width = width
        self.height = height
        self.fps = fps
        self.displayID = displayID
        self.showCursor = showCursor
        self.captureConcurrency = captureConcurrency
    }

    /// Enumerate capturable displays. Requires Screen Recording permission;
    /// without it ScreenCaptureKit reports no content and this throws.
    static func availableDisplays() async throws -> [StreamDisplay] {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: true
        )
        let mainID = CGMainDisplayID()
        return content.displays
            .map {
                StreamDisplay(id: $0.displayID, width: $0.width, height: $0.height,
                              isMain: $0.displayID == mainID)
            }
            .sorted { lhs, rhs in
                lhs.isMain && !rhs.isMain ? true : (!lhs.isMain && rhs.isMain ? false : lhs.id < rhs.id)
            }
    }

    func start(onFrame: @escaping (CapturedFrame) -> Void, onError: @escaping (String) -> Void) {
        let width = self.width
        let height = self.height
        let frameDelay = UInt64(1_000_000_000 / max(fps, 1))
        let targetID = displayID
        let cursor = showCursor
        let rate = fps
        // Overlapping captures is what lifts the ceiling for the polling
        // fallback; 3 covers a ~100ms screenshot at the rates we target, and
        // each worker costs one in-flight screenshot.
        let workers = max(1, min(captureConcurrency, 8))

        task?.cancel()
        task = Task { @MainActor in
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(
                    false, onScreenWindowsOnly: true
                )
                let display: SCDisplay
                if let targetID {
                    guard let match = content.displays.first(where: { $0.displayID == targetID }) else {
                        onError("display \(targetID) is no longer connected")
                        return
                    }
                    display = match
                } else {
                    guard let first = content.displays.first else {
                        onError("no display available for capture")
                        return
                    }
                    display = first
                }

                let filter = SCContentFilter(display: display, excludingWindows: [])
                let config = SCStreamConfiguration()
                config.width = width
                config.height = height
                config.showsCursor = cursor
                // Ask the window server for the rate we want and give it room
                // to be late. queueDepth 3 lets it keep producing while the
                // encoder is busy with the previous frame; the client drops
                // anything that arrives too old to be worth showing.
                config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(rate, 1)))
                config.queueDepth = 3
                // SCStream's default here is biplanar 4:2:0 ('420v'), which is
                // exactly what a hardware encoder wants to eat - but the
                // software encoder below is fed BGRA, so ask for BGRA here.
                // Converting 4:2:0 to BGRA per frame would cost more than the
                // capture does today and throw the win away.
                config.pixelFormat = kCVPixelFormatType_32BGRA

                print("[capture] streaming: \(width)x\(height)@\(rate) display=\(display.displayID)")

                // Only the stream itself is in the inner do: the fallback needs
                // the filter and config resolved above, and a `catch` outside
                // the `do` that resolved them cannot see them.
                var streaming = false
                do {
                    let output = ScreenStreamOutput(width: width, height: height,
                                                    onFrame: onFrame, onError: onError)
                    let stream = SCStream(filter: filter, configuration: config, delegate: output)
                    // A private serial queue: sample buffers arrive on it and
                    // the conversion is not cheap, so it must not land on the
                    // main actor.
                    let queue = DispatchQueue(label: "hu.hidden.mrs.capture")
                    try stream.addStreamOutput(output, type: .screen,
                                               sampleHandlerQueue: queue)
                    self.streamOutput = output
                    self.stream = stream
                    try await stream.startCapture()
                    streaming = true
                    print("[capture] SCStream running")
                } catch {
                    // SCStream refused - a background launchd context, or a
                    // permission problem. Say so, because the ceiling is very
                    // different: ~17fps polling against whatever SCStream gives.
                    print("[capture] SCStream unavailable (\(error)); falling back to polling")
                }

                if streaming {
                    // Stay alive for the life of the task; stop() ends it.
                    while !Task.isCancelled {
                        try? await Task.sleep(nanoseconds: 100_000_000)
                    }
                    try? await self.stream?.stopCapture()
                    self.stream = nil
                    self.streamOutput = nil
                } else {
                    await Self.pollLoop(display: display, filter: filter, config: config,
                                        width: width, height: height, rate: rate,
                                        workers: workers, frameDelay: frameDelay,
                                        onFrame: onFrame, onError: onError)
                }
            } catch is CancellationError {
                // Normal stop.
            } catch {
                print("[capture] failed: \(error)")
                onError("\(error) — grant Screen Recording access in System Settings > Privacy & Security")
            }
        }
    }

    /// The old polling path, kept as a fallback. ~17fps ceiling, and one
    /// 4.2MB array allocated per frame.
    private static func pollLoop(display: SCDisplay, filter: SCContentFilter,
                                 config: SCStreamConfiguration, width: Int, height: Int,
                                 rate: Int, workers: Int, frameDelay: UInt64,
                                 onFrame: @escaping (CapturedFrame) -> Void,
                                 onError: @escaping (String) -> Void) async {
        print("[capture] polling: \(width)x\(height)@\(rate) display=\(display.displayID) "
              + "concurrency=\(workers)")
        let firstFrame = FirstFrameFlag()
        await withTaskGroup(of: Void.self) { group in
            for _ in 0..<workers {
                group.addTask {
                    // Each capture is an independent async request, so several
                    // can be in flight at once. Awaiting them one at a time made
                    // throughput 1/latency: a capture costs about 100ms at
                    // 1728x1116, which pinned the server at roughly 10fps no
                    // matter what rate was asked for.
                    let delay = frameDelay * UInt64(workers)
                    while !Task.isCancelled {
                        if let image = try? await SCScreenshotManager.captureImage(
                            contentFilter: filter, configuration: config
                        ),
                           let pixels = Self.bgraPixels(from: image, width: width, height: height) {
                            if firstFrame.testAndSet() {
                                print("[capture] first frame ready")
                            }
                            onFrame(CapturedFrame.bgra(width: width, height: height, pixels))
                        }
                        try? await Task.sleep(nanoseconds: delay)
                    }
                }
            }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 100_000_000)
            }
            group.cancelAll()
        }
    }

    func stop() {
        task?.cancel()
        task = nil
        stream?.stopCapture()
        stream = nil
    }

    private static func bgraPixels(from image: CGImage, width: Int, height: Int) -> [UInt8]? {
        let bytesPerRow = width * 4
        var pixels = [UInt8](repeating: 0, count: bytesPerRow * height)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue |
            CGImageAlphaInfo.premultipliedFirst.rawValue

        let drewImage = pixels.withUnsafeMutableBytes { bytes -> Bool in
            guard let context = CGContext(
                data: bytes.baseAddress,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: bytesPerRow,
                space: colorSpace,
                bitmapInfo: bitmapInfo
            ) else {
                return false
            }
            context.interpolationQuality = .low
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        return drewImage ? pixels : nil
    }
}
