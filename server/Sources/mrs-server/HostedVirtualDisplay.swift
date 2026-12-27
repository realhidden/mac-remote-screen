import CoreGraphics
import Foundation

/// A virtual display that lives in its own `mrs-vdhost` process.
///
/// macOS gives a process one usable virtual display (docs/VIRTUAL-DISPLAY.md, hazard 6), so a
/// display created in the app could never be removed and brought back: once destroyed, the app
/// could not make another. In a helper process, `stop()` removes the screen from the Mac for
/// real (windows move back to the built-in display) and the next start gets a fresh one. It
/// also means every screen can have its own display at its own resolution.
public final class HostedVirtualDisplay {
    public let displayID: CGDirectDisplayID
    public let identity: VirtualDisplayIdentity
    private let process: Process
    private let stdinPipe: Pipe
    private var restoredPointerOrigin: CGPoint?

    /// The helper next to the running executable: Contents/MacOS in the app bundle, the
    /// build directory under `swift run`.
    public static var helperURL: URL {
        URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath()
            .deletingLastPathComponent().appendingPathComponent("mrs-vdhost")
    }

    public init(identity: VirtualDisplayIdentity, refreshRate: Double = 60,
                helper: URL = HostedVirtualDisplay.helperURL, timeout: TimeInterval = 10) throws {
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            throw VirtualDisplayError.unsupported("helper missing at \(helper.path)")
        }
        let p = Process()
        p.executableURL = helper
        p.arguments = [String(identity.width), String(identity.height), String(refreshRate),
                       identity.name, identity.serial]
        let input = Pipe(), output = Pipe()
        p.standardInput = input
        p.standardOutput = output
        try p.run()

        // First line: "display <id>" or "error <why>".
        var line = ""
        let got = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            var data = Data()
            let h = output.fileHandleForReading
            while !data.contains(0x0A) {
                let chunk = h.availableData
                if chunk.isEmpty { break }
                data.append(chunk)
            }
            line = String(decoding: data, as: UTF8.self).components(separatedBy: "\n")[0]
            got.signal()
        }
        if got.wait(timeout: .now() + timeout) == .timedOut {
            p.terminate()
            throw VirtualDisplayError.unsupported("display helper did not answer in \(Int(timeout)) s")
        }
        guard line.hasPrefix("display "), let id = CGDirectDisplayID(line.dropFirst(8)) else {
            p.terminate()
            p.waitUntilExit()
            throw VirtualDisplayError.unsupported(line.hasPrefix("error ")
                ? String(line.dropFirst(6)) : "display helper failed (\(line))")
        }
        displayID = id
        self.identity = identity
        process = p
        stdinPipe = input
        // The helper has verified its mode, but this process sees the new display a little
        // later; wait for it so capture and pointer moves find it.
        let listed = Date().addingTimeInterval(3)
        while !VirtualDisplay.isListed(id) && Date() < listed {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
        }
    }

    deinit { stop() }

    /// Remove the display: the helper withdraws its modes and exits. Waits up to 5 s.
    public func stop() {
        guard process.isRunning else { return }
        try? stdinPipe.fileHandleForWriting.close()
        let deadline = Date().addingTimeInterval(5)
        while process.isRunning && Date() < deadline { usleep(20_000) }
        if process.isRunning { process.terminate() }
    }

    /// Move the pointer onto this display, so the captured image has a cursor (see
    /// `VirtualDisplay.movePointerHere`).
    public func movePointerHere() {
        let bounds = CGDisplayBounds(displayID)
        guard bounds.width > 0, bounds.height > 0 else { return }
        if restoredPointerOrigin == nil { restoredPointerOrigin = CGEvent(source: nil)?.location }
        CGWarpMouseCursorPosition(CGPoint(x: bounds.midX, y: bounds.midY))
        CGAssociateMouseAndMouseCursorPosition(1)
    }

    public func restorePointer() {
        guard let origin = restoredPointerOrigin else { return }
        restoredPointerOrigin = nil
        CGWarpMouseCursorPosition(origin)
    }
}
