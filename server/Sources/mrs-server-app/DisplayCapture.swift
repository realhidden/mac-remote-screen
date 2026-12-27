import CoreGraphics
import CoreVideo
import Foundation
import ScreenCaptureKit

/// Captures one display (the virtual one) and hands its frames to a callback on `queue`.
///
/// `SCStream`: the window server delivers a frame when the display changed, as a 4:2:0 surface
/// the H.264 encoder takes as it is, so nothing is converted or copied and a still screen costs
/// nothing. If the stream cannot start or stays silent, it falls back to polling screenshots,
/// which tops out around 17 fps (this used to be the only path, on the main actor).
final class DisplayCapture: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let displayID: CGDirectDisplayID
    private let width: Int
    private let height: Int
    private let fps: Int
    private let queue: DispatchQueue
    private let onFrame: (CVPixelBuffer) -> Void
    private let onError: (String) -> Void
    private var task: Task<Void, Never>?

    private let lock = NSLock()
    // Under `lock`: written by ScreenCaptureKit's callbacks, read by the capture task.
    private var frames = 0
    private var stopError: Error?

    /// `onFrame` runs on `queue`, `onError` anywhere.
    init(displayID: CGDirectDisplayID, width: Int, height: Int, fps: Int, queue: DispatchQueue,
         onFrame: @escaping (CVPixelBuffer) -> Void, onError: @escaping (String) -> Void) {
        self.displayID = displayID
        self.width = width
        self.height = height
        self.fps = max(fps, 1)
        self.queue = queue
        self.onFrame = onFrame
        self.onError = onError
    }

    func start() {
        task = Task.detached(priority: .userInitiated) { [self] in
            do {
                try await run()
            } catch {
                guard !Task.isCancelled else { return }
                NSLog("[capture] failed for display %u: %@", displayID, String(describing: error))
                onError("capture failed: \(error.localizedDescription)")
            }
        }
    }

    func stop() {
        task?.cancel()
        task = nil
    }

    private func run() async throws {
        while !Task.isCancelled {
            guard let display = try await findDisplay() else {
                if !Task.isCancelled { onError("display \(displayID) never became capturable") }
                return
            }
            let filter = SCContentFilter(display: display, excludingWindows: [])
            let started = Date()
            guard try await stream(filter) else {
                NSLog("[capture] no stream from display %u; polling", displayID)
                try await poll(filter)
                return
            }
            // The stream ran and was then stopped by the system (the display was reconfigured,
            // the Mac slept). Start over, unless it was the user's doing or keeps happening.
            guard !Task.isCancelled else { return }
            if let error = locked({ stopError }) {
                if (error as? SCStreamError)?.code == .userStopped || Date().timeIntervalSince(started) < 5 {
                    throw error
                }
                NSLog("[capture] stream of display %u stopped (%@); restarting", displayID, error.localizedDescription)
            }
        }
    }

    /// The display is made by a helper process (HostedVirtualDisplay), and this process's view
    /// of the display list catches up a moment later; asking once, straight away, missed it and
    /// the session sat connected with no frames.
    private func findDisplay() async throws -> SCDisplay? {
        let deadline = Date().addingTimeInterval(10)
        while !Task.isCancelled {
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            if let found = content.displays.first(where: { $0.displayID == displayID }) { return found }
            if Date() > deadline { break }
            try await Task.sleep(nanoseconds: 250_000_000)
        }
        return nil
    }

    private func configuration() -> SCStreamConfiguration {
        let config = SCStreamConfiguration()
        config.width = width
        config.height = height
        config.showsCursor = true
        // A little under the frame time: at exactly 1/60 a refresh that comes a hair early is
        // skipped, and a 60 Hz display was captured at 57.
        config.minimumFrameInterval = CMTime(value: 9, timescale: CMTimeScale(fps * 10))
        // Room for the surfaces held outside the capture: one or two in the encoder, the last
        // frame and a held one in FramePipe.
        config.queueDepth = 6
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        config.colorMatrix = CGDisplayStream.yCbCrMatrix_ITU_R_601_4 // what the screens decode
        config.colorSpaceName = CGColorSpace.sRGB // else the display's own gamut, undersaturated on a screen
        return config
    }

    /// Runs until the stream stops or the task is cancelled. False: it never delivered a frame.
    private func stream(_ filter: SCContentFilter) async throws -> Bool {
        locked { frames = 0; stopError = nil }
        let stream = SCStream(filter: filter, configuration: configuration(), delegate: self)
        do {
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
            try await stream.startCapture()
        } catch {
            NSLog("[capture] SCStream: %@", String(describing: error))
            return false
        }
        // A display is always delivered once at the start, however still it is.
        let deadline = Date().addingTimeInterval(3)
        while !Task.isCancelled && locked({ stopError }) == nil {
            if locked({ frames }) == 0 && Date() > deadline { break }
            try? await Task.sleep(nanoseconds: 200_000_000)
        }
        try? await stream.stopCapture()
        return locked { frames > 0 } || Task.isCancelled
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        // Idle and blank notifications come without a picture.
        guard type == .screen, sample.isValid, let buffer = CMSampleBufferGetImageBuffer(sample) else { return }
        let first = locked { frames += 1; return frames == 1 }
        if first { NSLog("[capture] streaming display %u", displayID) }
        onFrame(buffer)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        locked { stopError = error }
    }

    private func poll(_ filter: SCContentFilter) async throws {
        let config = configuration()
        while !Task.isCancelled {
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
            if let buffer = Self.pixelBuffer(from: image, width: width, height: height) {
                queue.async { [onFrame] in onFrame(buffer) }
            }
            try? await Task.sleep(nanoseconds: UInt64(1_000_000_000 / fps))
        }
    }

    private static func pixelBuffer(from image: CGImage, width: Int, height: Int) -> CVPixelBuffer? {
        var out: CVPixelBuffer?
        let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary
        guard CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA, attrs, &out) == kCVReturnSuccess,
              let buffer = out else { return nil }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        guard let ctx = CGContext(
            data: CVPixelBufferGetBaseAddress(buffer), width: width, height: height, bitsPerComponent: 8,
            bytesPerRow: CVPixelBufferGetBytesPerRow(buffer), space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        ) else { return nil }
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return buffer
    }

    private func locked<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }
}
