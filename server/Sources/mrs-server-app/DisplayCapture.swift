import CoreGraphics
import CoreVideo
import Foundation
import os
import ScreenCaptureKit

/// Captures one display (the virtual one) and hands its frames to a callback on `queue`.
///
/// `SCStream`: the window server delivers a frame when the display changed, as a 4:2:0 surface
/// the H.264 encoder takes as it is, so nothing is converted or copied and a still screen costs
/// nothing. If it stays silent it is started again until it delivers; `onSilent` says so meanwhile.
/// (Screenshots instead, 15 a second at most, only hid that macOS's capture service was stuck.)
final class DisplayCapture: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private static let log = Logger(subsystem: "mrs.pipe", category: "capture")
    private let displayID: CGDirectDisplayID
    private let width: Int
    private let height: Int
    private let fps: Int
    private let queue: DispatchQueue
    private let onFrame: (CVPixelBuffer) -> Void
    private let onError: (String) -> Void
    private let onSilent: (String?) -> Void
    private var task: Task<Void, Never>?

    private let lock = NSLock()
    // Under `lock`: written by ScreenCaptureKit's callbacks, read by the capture task.
    private var frames = 0
    private var stopError: Error?

    /// `onFrame` runs on `queue`, the others anywhere. `onError` is the end, `onSilent` is not:
    /// what is wrong, nil once a picture came.
    init(displayID: CGDirectDisplayID, width: Int, height: Int, fps: Int, queue: DispatchQueue,
         onFrame: @escaping (CVPixelBuffer) -> Void, onError: @escaping (String) -> Void,
         onSilent: @escaping (String?) -> Void) {
        self.displayID = displayID
        self.width = width
        self.height = height
        self.fps = max(fps, 1)
        self.queue = queue
        self.onFrame = onFrame
        self.onError = onError
        self.onSilent = onSilent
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
        var silent = 0
        while !Task.isCancelled {
            guard let display = try await findDisplay() else {
                if !Task.isCancelled { onError("display \(displayID) never became capturable") }
                return
            }
            let filter = SCContentFilter(display: display, excludingWindows: [])
            let started = Date()
            guard try await stream(filter) else {
                guard !Task.isCancelled else { return }
                let error = locked { stopError }
                if let error, (error as? SCStreamError)?.code == .userDeclined { throw error }
                silent += 1
                Self.log.error("display \(self.displayID): no picture, try \(silent) (\(error?.localizedDescription ?? "silent", privacy: .public))")
                onSilent(silent < 3 ? "waiting for the screen capture of macOS"
                    : "macOS's screen capture does not answer. Restart this Mac, or type in Terminal: killall replayd")
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                continue
            }
            silent = 0
            // The stream ran and was then stopped by the system (the display was reconfigured,
            // the Mac slept). Start over, unless it was the user's doing or keeps happening.
            guard !Task.isCancelled else { return }
            if let error = locked({ stopError }) {
                if (error as? SCStreamError)?.code == .userStopped || Date().timeIntervalSince(started) < 5 {
                    throw error
                }
                Self.log.error("display \(self.displayID): stream stopped (\(error.localizedDescription, privacy: .public)), restarting")
            }
        }
    }

    /// The display is made by a helper process (HostedVirtualDisplay), and this process's view
    /// of the display list catches up a moment later; asking once, straight away, missed it and
    /// the session sat connected with no frames.
    private func findDisplay() async throws -> SCDisplay? {
        let deadline = Date().addingTimeInterval(10)
        while !Task.isCancelled {
            if let found = try await Self.content()?.displays.first(where: { $0.displayID == displayID }) { return found }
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
        } catch {
            locked { stopError = error }
            return false
        }
        // Not awaited, here and below: an answer may never come (replayd ended meanwhile).
        stream.startCapture { [weak self] error in
            guard let self, let error else { return }
            self.locked { self.stopError = error }
        }
        // A display is always delivered once at the start, however still it is.
        let deadline = Date().addingTimeInterval(3)
        var hidden = Set<CGWindowID>()
        var look = Date()
        while !Task.isCancelled && locked({ stopError }) == nil {
            if locked({ frames }) == 0 && Date() > deadline { break }
            // The dot only appears once the stream runs.
            if locked({ frames }) > 0 && Date() > look {
                look = Date().addingTimeInterval(2)
                await hideIndicators(in: stream, &hidden)
            }
            try? await Task.sleep(nanoseconds: 200_000_000)
        }
        stream.stopCapture { _ in _ = stream }
        return locked { frames > 0 } || Task.isCancelled
    }

    /// macOS marks a captured display with a dot in its corner. It stays on this Mac's own displays; the picture
    /// that is sent goes without. The dot comes after the capture has started, and anew with each app that captures.
    private func hideIndicators(in stream: SCStream, _ hidden: inout Set<CGWindowID>) async {
        let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[CFString: Any]] ?? []
        let dots = Set(windows.filter { $0[kCGWindowName] as? String == "StatusIndicator" }.compactMap { $0[kCGWindowNumber] as? CGWindowID })
        guard dots != hidden,
              let content = try? await Self.content(),
              let display = content.displays.first(where: { $0.displayID == displayID }) else { return }
        let found = content.windows.filter { dots.contains($0.windowID) }
        do {
            let filter = SCContentFilter(display: display, excludingWindows: found)
            _ = try await Self.reply { done in stream.updateContentFilter(filter) { done((), $0) } }
            hidden = dots
            Self.log.info("display \(self.displayID): \(found.count) of \(dots.count) recording dots left out")
        } catch {
            Self.log.error("recording dots: \(error.localizedDescription, privacy: .public)")
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        // Idle and blank notifications come without a picture.
        guard type == .screen, sample.isValid, let buffer = CMSampleBufferGetImageBuffer(sample) else { return }
        let first = locked { frames += 1; return frames == 1 }
        if first {
            Self.log.notice("display \(self.displayID): streaming")
            onSilent(nil)
        }
        onFrame(buffer)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        locked { stopError = error }
    }

    /// What there is to capture. nil: no answer.
    private static func content() async throws -> SCShareableContent? {
        try await reply { SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true, completionHandler: $0) }
    }

    /// nil: no answer in 3 s. macOS never answers what was open when its capture service (replayd) ended.
    private static func reply<T>(_ ask: (@escaping (T?, Error?) -> Void) -> Void) async throws -> T? {
        try await withCheckedThrowingContinuation { continuation in
            let waiting = OSAllocatedUnfairLock(initialState: true)
            let finish: (Result<T?, Error>) -> Void = { result in
                if waiting.withLock({ was in defer { was = false }; return was }) { continuation.resume(with: result) }
            }
            ask { answer, error in finish(error.map { .failure($0) } ?? .success(answer)) }
            DispatchQueue.global().asyncAfter(deadline: .now() + 3) { finish(.success(nil)) }
        }
    }

    private func locked<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }
}
