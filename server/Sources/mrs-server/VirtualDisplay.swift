import CoreGraphics
import Foundation
import MRSCGShim

/// The stable identity of a virtual display, and the key it is pooled under.
///
/// This is the *single* implementation for the whole app: the library, the CLI
/// and the menu bar app all create displays through this. It used to exist
/// twice, with different vendorIDs and different maxPixels headroom, and
/// macOS treats displays as unrelated unless vendor/product/serial match — so
/// the two copies showed up as two unrelated families of monitor in Displays
/// settings. Unifying them is what makes pooling and removal predictable.
public struct VirtualDisplayIdentity: Hashable {
    public let width: Int
    public let height: Int
    /// Stable across reconnects. Derived from the target, not from a counter.
    public let serial: String
    /// Shown in System Settings.
    public let name: String

    public init(width: Int, height: Int, serial: String, name: String = VirtualDisplayIdentity.defaultName) {
        self.width = width
        self.height = height
        self.serial = serial
        self.name = name
    }

    /// A mode change makes a display un-removable (docs/VIRTUAL-DISPLAY.md
    /// hazard 1), so a different mode is a *different identity* and must never
    /// be served from the same pool entry.
    /// A named screen (an appliance's machine name) is shown as just that name; the
    /// generic one carries the mode and serial so several can be told apart.
    public var displayName: String {
        name == Self.defaultName ? "\(name) \(width)×\(height) (#\(serial))" : name
    }
    public static let defaultName = "MacRemoteScreen"

    /// Non-zero, because macOS 14 rejects a zero vendorID.
    public var vendorID: UInt32 { 0x4D52 } // 'MR'

    /// Distinct per mode, so the window server does not merge two differently
    /// sized virtual displays into one remembered display.
    public var productID: UInt32 {
        UInt32(0x1000 &+ ((width &* 7 &+ height &* 13) & 0xFFF))
    }
}

/// A virtual display created at a chosen mode, so the desktop can be rendered
/// natively at the appliance's panel size instead of being captured large and
/// squashed down.
///
/// Why this exists: the appliance framebuffer is 1366x768 while the Mac's own
/// display is 1728x1116. Streaming the Mac's display and scaling on the client
/// costs receiver CPU, resamples text at a non-integer ratio, and leaves the UI
/// laid out for a panel the appliance does not have. Driving a real display at
/// 1366x768 fixes all three, and makes the client's frame an exact match for its
/// framebuffer so no scaling happens there at all.
///
/// The API is private (see docs/VIRTUAL-DISPLAY.md for the full analysis and
/// the alternatives). Because that means Apple can remove it in any release,
/// everything here is built to fail *visibly* rather than crash: probe first,
/// and let the caller fall back to plain scaled streaming.
public enum VirtualDisplayError: LocalizedError {
    case unsupported(String)
    case creationFailed
    case modeRejected(String)
    /// This process already created and destroyed a virtual display, and
    /// macOS will not give it a second usable one.
    case alreadyDestroyed
    /// The broadcast stream already created this process's one display.
    case heldByBroadcast

    public var errorDescription: String? {
        switch self {
        case .unsupported(let missing):
            return "virtual display is unavailable on this macOS (\(missing) missing); "
                + "falling back to scaled streaming"
        case .creationFailed:
            return "virtual display could not be created"
        case .alreadyDestroyed:
            return "this app process already created and destroyed a virtual display, "
                + "and macOS allows only one per process. Streaming is stopped rather "
                + "than risk a display with no readable mode. Restart the app to "
                + "stream again."
        case .heldByBroadcast:
            return "the broadcast stream already owns this app's one virtual display, "
                + "and macOS allows only one per process. Quit and relaunch, or "
                + "broadcast without a virtual display, to connect this machine."
        case .modeRejected(let got):
            return "virtual display came up at \(got) instead of the requested mode; "
                + "macOS remembered a different mode for this display"
        }
    }
}

/// Creates and owns a virtual display.
///
/// Two things learned the hard way and encoded here:
/// - The mode must be read back, not assumed. Creation succeeding is not
///   evidence the mode was applied; macOS restores a remembered mode per monitor
///   identity and will happily give you something else.
/// - `hiDPI` must be false. A HiDPI display is sized in *points* backed by a
///   larger framebuffer, so asking for 1366x768 pixels with hiDPI on yields a
///   683x384-point desktop and unusably small UI. One point per pixel is what
///   "native" has to mean here.
public final class VirtualDisplay {
    /// Set the first time a display is destroyed in this process, and never
    /// cleared. macOS gives a process exactly one usable virtual display, and
    /// after it is destroyed that process cannot make another that gets a
    /// mode - so the fact is a property of the process, not of an instance.
    ///
    /// Process-wide rather than per-instance on purpose: an instance is
    /// released long before the next one is built, so an instance-level flag
    /// would be false again exactly when it matters.
    private static let destroyedLock = NSLock()
    private static var _destroyedInThisProcess = false

    static var destroyedInThisProcess: Bool {
        destroyedLock.lock()
        defer { destroyedLock.unlock() }
        return _destroyedInThisProcess
    }

    private static func noteDestroyed() {
        destroyedLock.lock()
        _destroyedInThisProcess = true
        destroyedLock.unlock()
    }
    /// Held only to keep the CGVirtualDisplay alive. Releasing it is half of
    /// the removal path; see destroy() for the other half.
    private var display: CGVirtualDisplay?

    public let identity: VirtualDisplayIdentity

    /// Read from the display *after* applySettings. The value available before
    /// the display is configured can be stale or zero; caching that would leave
    /// us verifying - and later streaming - a displayID that belongs to
    /// something else, which is how a display ends up "in the display list"
    /// while reporting no mode at all.
    public private(set) var displayID: CGDirectDisplayID = 0
    public let width: Int
    public let height: Int
    public let refreshRate: Double

    /// Set when the window server tears this display down on its own, as
    /// opposed to us asking it to. Distinguishing the two matters: the pool
    /// wants to know whether a quarantined display is still real.
    public private(set) var terminatedByOS = false

    /// Where the pointer was before `movePointerHere()` first moved it, so
    /// `restorePointer()` can hand it back. Nil when we have not moved it.
    private var restoredPointerOrigin: CGPoint?

    /// True when this macOS still carries the private classes in the shape we
    /// need. Checked before allocating anything, so an OS update that removes
    /// them degrades instead of crashing.
    public static var isAvailable: Bool { missingClass == nil }

    /// The first required class that is absent, or nil when all are present.
    public static var missingClass: String? {
        let required = ["CGVirtualDisplay", "CGVirtualDisplayDescriptor",
                        "CGVirtualDisplaySettings", "CGVirtualDisplayMode"]
        return required.first { NSClassFromString($0) == nil }
    }

    public static var unsupportedReason: String { missingClass ?? "" }

    /// - Parameters:
    ///   - identity: mode plus the vendor/product/serial triple. Also the pool key.
    ///   - refreshRate: only used at creation. A live display cannot be
    ///     reconfigured, so changing this means creating a new display.
    public convenience init(identity: VirtualDisplayIdentity, refreshRate: Double = 60) throws {
        try self.init(width: identity.width, height: identity.height,
                      name: identity.displayName, serial: identity.serial,
                      refreshRate: refreshRate)
    }

    /// - Parameters:
    ///   - width: pixel width, which is also the point width (hiDPI is off).
    ///   - height: pixel height, which is also the point height.
    ///   - name: shown in System Settings.
    ///   - serial: stable identity. macOS remembers a mode per identity, so this
    ///     must be deterministic for a given mode or the remembered mode will
    ///     drift. Distinct displays need distinct serials on macOS 14+.
    public init(width: Int, height: Int, name: String, serial: String,
                refreshRate: Double = 60) throws {
        if let missing = Self.missingClass {
            throw VirtualDisplayError.unsupported(missing)
        }
        // Refuse rather than attempt, if this process already destroyed one.
        //
        // macOS allows one usable virtual display per process. After a destroy
        // this process cannot make another that gets a readable mode, and that
        // is not merely inconvenient: attempting it in a loop is what froze
        // this machine. Five create/destroy cycles of mrs-vdlife wedged the
        // window server hard enough to need a reboot, with the whole desktop
        // unresponsive rather than one app hanging.
        //
        // So the futile call is turned into a clear error at the point of the
        // decision, where a caller can react, instead of a display that comes
        // up with no mode - or a system that stops responding.
        if Self.destroyedInThisProcess {
            throw VirtualDisplayError.alreadyDestroyed
        }
        guard width > 0, height > 0 else {
            throw VirtualDisplayError.creationFailed
        }
        guard let mode = CGVirtualDisplayMode(width: UInt(width),
                                              height: UInt(height),
                                              refreshRate: refreshRate) else {
            throw VirtualDisplayError.creationFailed
        }

        let identity = VirtualDisplayIdentity(width: width, height: height,
                                              serial: serial, name: name)

        let descriptor = CGVirtualDisplayDescriptor()
        descriptor.dispatchQueue = DispatchQueue(label: "hu.hidden.macremotescreen.virtualdisplay")
        // Cosmetic, but a zero size is not always accepted. 96dpi keeps the
        // reported physical size consistent with the pixel count.
        descriptor.sizeInMillimeters = CGSize(width: Double(width) * 25.4 / 96.0,
                                              height: Double(height) * 25.4 / 96.0)
        descriptor.maxPixelsWide = UInt64(width)
        descriptor.maxPixelsHigh = UInt64(height)
        descriptor.vendorID = identity.vendorID
        descriptor.productID = identity.productID
        descriptor.serialNum = serial
        descriptor.name = name

        guard let created = CGVirtualDisplay(descriptor: descriptor) else {
            throw VirtualDisplayError.creationFailed
        }

        // Stored properties first: the termination handler captures self.
        self.display = created
        self.identity = identity
        self.width = width
        self.height = height
        self.refreshRate = refreshRate

        // Installed before applySettings, so a display macOS drops during
        // configuration is never mistaken for a live one.
        Self.setTerminationHandler(created) { [weak self] in
            self?.terminatedByOS = true
        }

        let settings = CGVirtualDisplaySettings()
        settings.hiDPI = false
        settings.modes = [mode]
        guard created.apply(settings) else {
            throw VirtualDisplayError.creationFailed
        }
        // Read after applySettings (see `displayID`). It used to be left at 0 here, so the
        // first verify asked about display 0: nil on a Mac with a panel (the retry below then
        // read the real id), but on a headless Mac mini the new display becomes the main one,
        // display 0 answered with its mode, verify passed, and 0 was handed out as the id.
        self.displayID = created.displayID
        guard displayID != 0 else { throw VirtualDisplayError.creationFailed }

        // Trust nothing: verify the mode actually took.
        //
        // And if it did not, re-assert it before giving up. macOS keys a
        // remembered mode to the monitor identity, and destroy() withdraws every
        // mode -- so a display recreated with a previously used serial comes
        // back up remembering "no modes" and reads back nil. Re-applying the
        // settings is the documented mitigation (docs/VIRTUAL-DISPLAY.md
        // hazard 2) and turns that hard failure into a working display.
        do {
            try Self.verify(displayID: displayID, width: width, height: height)
        } catch {
            guard created.apply(settings) else { throw error }
            // applySettings can hand the display a different id, so re-read it
            // before deciding the mode never took.
            self.displayID = created.displayID
            try Self.verify(displayID: displayID, width: width, height: height)
        }
    }

    /// Install the termination handler only if this macOS actually implements
    /// it.
    ///
    /// The selector is declared in our shim header, but a declaration is not
    /// evidence the runtime class has it: on the macOS this was written against,
    /// `-[CGVirtualDisplay setTerminationHandler:]` is an unrecognized selector,
    /// and sending it raises NSInvalidArgumentException and kills the process.
    /// The crash is in an unattended app, so the check is mandatory. Calling the
    /// property directly would dispatch through our own declaration and blow up,
    /// hence the KVC call behind a responds(to:) guard.
    private static func setTerminationHandler(_ display: CGVirtualDisplay,
                                              _ handler: (() -> Void)?) {
        guard display.responds(to: NSSelectorFromString("setTerminationHandler:")) else { return }
        display.setValue(handler, forKey: "terminationHandler")
    }

    /// True if this macOS supports the termination callback. Reported so the
    /// absence is visible rather than silently degrading the pool.
    public static var supportsTerminationHandler: Bool {
        guard let cls = NSClassFromString("CGVirtualDisplay") else { return false }
        return cls.instancesRespond(to: NSSelectorFromString("setTerminationHandler:"))
    }

    /// Read the live mode back and confirm it is what we asked for.
    ///
    /// Retried rather than sampled once, because the window server does not
    /// necessarily have the mode readable the instant applySettings returns.
    /// Measured here: creating a display while a previous one is still being
    /// torn down reliably yields a nil mode for the first few hundred
    /// milliseconds, which is indistinguishable from a rejected mode. Deciding
    /// on a single sample would reject a perfectly good display.
    private static func verify(displayID: CGDirectDisplayID,
                               width: Int, height: Int,
                               timeout: TimeInterval = 2.0) throws {
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            if let mode = CGDisplayCopyDisplayMode(displayID) {
                // Pixel dimensions are the ones that matter: they decide what the
                // encoder sends and therefore whether the client has to scale.
                let got = "\(mode.pixelWidth)×\(mode.pixelHeight)"
                guard mode.pixelWidth == width, mode.pixelHeight == height else {
                    throw VirtualDisplayError.modeRejected(got)
                }
                if mode.pixelWidth != mode.width || mode.pixelHeight != mode.height {
                    // HiDPI slipped in: the framebuffer is right but the desktop is
                    // laid out at half size, which is the trap this whole class avoids.
                    throw VirtualDisplayError.modeRejected("\(got) (HiDPI: desktop is "
                        + "\(mode.width)×\(mode.height) points)")
                }
                return
            }
            // No mode readable. Give the window server a moment: it does not
            // necessarily have the mode the instant applySettings returns, and
            // creating a display while a previous one is still being torn down
            // reliably yields nil for a few hundred milliseconds.
            if Date() >= deadline {
                // "no mode" and "no display" are different bugs, so say which.
                let ids = activeIDs()
                let where_ = isListed(displayID)
                    ? "still in the display list" : "absent from the display list"
                throw VirtualDisplayError.modeRejected(
                    "no mode readable for displayID \(displayID) (\(where_)); active: \(ids)")
            }
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
        }
    }

    /// Move the pointer onto this display.
    ///
    /// Without this there is no cursor on the streamed image at all, and the
    /// reason is not that capture is misconfigured: `showsCursor` can only
    /// composite a cursor that *exists on the captured display*, and macOS draws
    /// the pointer on whichever display it is over. With the virtual display
    /// placed to the side of the built-in one - it measured at -1366,0 while the
    /// pointer sat at 523,432 on the built-in - the captured display simply has
    /// no pointer on it, so `showsCursor` has nothing to draw and the image
    /// comes out cursorless while every flag says it should be there.
    ///
    /// This is the cheap fix, and it is also arguably the correct one: the
    /// desktop being streamed is the one the pointer belongs on, so pointing at
    /// it is what "this is your screen now" means. The cost is that it moves the
    /// user's real mouse, which is why it is opt-in and undone on stop.
    ///
    /// The proper fix is a separate cursor channel - position plus shape, drawn
    /// by the client - which is also what input injection needs. That is the
    /// right long-term answer and it is on the list; this is what makes the
    /// cursor visible today without touching the wire format.
    public func movePointerHere() {
        let bounds = CGDisplayBounds(displayID)
        guard bounds.width > 0, bounds.height > 0 else { return }
        // Remember where the pointer came from, so it can be handed back.
        // Every display in this process is the same object (the registry shares
        // one), so the first warp wins and later warps to a different display
        // keep that original origin rather than overwriting it with a position
        // we ourselves moved it to.
        if restoredPointerOrigin == nil {
            restoredPointerOrigin = CGEvent(source: nil)?.location
        }
        CGWarpMouseCursorPosition(CGPoint(x: bounds.midX, y: bounds.midY))
        CGAssociateMouseAndMouseCursorPosition(1)
    }

    /// Put the pointer back where it was before `movePointerHere()`.
    ///
    /// The doc comment on `movePointerHere()` has always said the move is
    /// "undone on stop". Nothing undid it. Moving someone's mouse off their own
    /// screen and leaving it there is the kind of thing that makes an app feel
    /// broken, so both teardown paths call this.
    public func restorePointer() {
        guard let origin = restoredPointerOrigin else { return }
        restoredPointerOrigin = nil
        CGWarpMouseCursorPosition(origin)
    }

    /// Whether the window server still lists this display.
    ///
    /// Deliberately *not* `CGDisplayIsActive`: that answers a different question
    /// (is the display drawing) and stays true for a virtual display that has
    /// already been dropped, so it reports a false leak after a perfectly good
    /// removal. Enumerating the active list is what "still on screen" means.
    public var isActive: Bool { Self.isListed(displayID) }

    static func activeIDs() -> [CGDirectDisplayID] {
        var ids = [CGDirectDisplayID](repeating: 0, count: 64)
        var count: UInt32 = 0
        CGGetActiveDisplayList(64, &ids, &count)
        return Array(ids.prefix(Int(count)))
    }

    public static func isListed(_ id: CGDirectDisplayID) -> Bool {
        var ids = [CGDirectDisplayID](repeating: 0, count: 64)
        var count: UInt32 = 0
        CGGetActiveDisplayList(64, &ids, &count)
        return ids.prefix(Int(count)).contains(id)
    }

    /// Turn this display off, and report whether it actually went away.
    ///
    /// This has two halves, and the second is the one that was missing.
    /// Releasing the CGVirtualDisplay is not sufficient on its own: macOS
    /// usually keeps the monitor present, which is the leak that made a
    /// display appear for every connection and never leave. The window server
    /// needs to be told the display has no modes left, which is what the empty
    /// settings object does. Order matters: withdraw the modes, then release.
    ///
    /// Even so the result is not guaranteed, so it is verified and reported
    /// rather than assumed (docs/VIRTUAL-DISPLAY.md hazard 4).
    @discardableResult
    public func destroy(timeout: TimeInterval = 4.0) -> Bool {
        guard self.display != nil else { return true }
        let id = displayID

        // Scoped deliberately. The window server only drops a virtual display
        // when the CGVirtualDisplay is genuinely deallocated, so the last strong
        // reference has to go *before* we start polling. Holding it in a local
        // across the wait -- which is the obvious way to write this -- keeps the
        // object alive until the function returns, so the poll can never succeed
        // and every removal looks like a leak.
        do {
            let display = self.display!
            // Withdraw every mode. This is what makes the window server drop the
            // display; a bare release often leaves it listed.
            let empty = CGVirtualDisplaySettings()
            empty.hiDPI = false
            empty.modes = []
            display.apply(empty)
            // Stop caring about the termination now that we know the outcome, or
            // the handler would flag this as the OS removing it.
            Self.setTerminationHandler(display, nil)
            self.display = nil
            // Past this point the process can never produce a working virtual
            // display again, so every later creation fails fast rather than
            // coming up without a mode.
            Self.noteDestroyed()
        }

        // Teardown is asynchronous: the window server drops the display some
        // time after the modes are withdrawn, and measured on this macOS that
        // can be a few hundred milliseconds. Poll the active list until it is
        // gone rather than sampling once.
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if !Self.isListed(id) { return true }
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
        }
        return !Self.isListed(id)
    }

    /// The mode actually in effect, for diagnostics.
    public var actualMode: String {
        guard let mode = CGDisplayCopyDisplayMode(displayID) else { return "unknown" }
        return "\(mode.width)×\(mode.height) points, \(mode.pixelWidth)×\(mode.pixelHeight) pixels"
    }
}
