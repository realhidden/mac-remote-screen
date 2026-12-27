import Combine
import CoreGraphics
import Foundation

/// Owns the app's single virtual display.
///
/// ## Why there is only one
///
/// This started as a pool keyed by mode, on the assumption that a display could
/// be created per connected machine and destroyed on disconnect. Measurement
/// says that is impossible on this macOS, and the constraint is worth stating
/// plainly because it is not documented anywhere:
///
///   **A process gets exactly one usable virtual display.** Creating a second
///   CGVirtualDisplay in the same process succeeds - the display really is
///   registered, it shows up in CGGetActiveDisplayList - but it never receives a
///   readable mode. CGDisplayCopyDisplayMode returns nil for it indefinitely,
///   while the first display keeps working. A fresh process gets a working
///   display again, so it is a per-process limit and not a stale-state problem.
///
/// Verified with mrs-vdlife: creating a second display while the first is still
/// alive produces "no mode readable" for the second, and the same thing happens
/// after a successful destroy, at the same mode and at a different one.
///
/// So the display is created once, kept for the lifetime of the process, and
/// handed to whichever session is streaming. That is what makes the original
/// symptom - a monitor appearing for every connection and never leaving -
/// impossible: there is only ever one.
///
/// The cost is real and is surfaced in the UI rather than hidden: two machines
/// connected at once cannot both have a native-resolution display. The second
/// gets a scaled stream from the shared display instead, which is the fallback
/// the app already had before any of this.
@MainActor
public final class VirtualDisplayRegistry: ObservableObject {
    /// The one display, if it has been created.
    @Published public private(set) var display: VirtualDisplay?

    /// Set once the broadcast stream has created its own display, which it
    /// keeps outside this registry for the rest of the process. From then on
    /// creating one here would be a second display in the process - which
    /// comes up registered with no readable mode.
    public var claimedByBroadcast = false

    /// Whether any session is currently streaming from it.
    @Published public private(set) var inUse = false

    /// How many sessions hold the display.
    ///
    /// This was a Bool, which is wrong as soon as two machines are connected:
    /// both got the same display, and the first one to disconnect set the flag
    /// to false while the other was still streaming from it. The UI then said
    /// the display was idle, the broadcast path was allowed to start against
    /// it, and the surviving session had no claim on anything.
    ///
    /// A count makes release() correct regardless of who disconnects first, and
    /// makes the "already in use" refusal in ServerController true rather than
    /// a race.
    private var holders = 0

    /// Set when a session asked for a mode the shared display is not in. The
    /// mode cannot be changed on a live display, so the request is refused and
    /// the mismatch is reported rather than silently ignored.
    @Published public private(set) var modeMismatch: String?

    public init() {}

    /// The mode currently on the shared display, for the UI.
    public var modeLabel: String {
        guard let display else { return "none" }
        return "\(display.width)×\(display.height)"
    }

    /// True when this macOS can do virtual displays at all.
    public var isSupported: Bool { VirtualDisplay.missingClass == nil }

    public var unsupportedReason: String? {
        VirtualDisplay.missingClass.map {
            "This macOS does not provide \($0), so no virtual display is available. "
            + "Streaming falls back to capturing the Mac's own display."
        }
    }

    /// Returns the shared display, creating it on first use.
    ///
    /// A second call returns the same display even if `identity` asks for a
    /// different mode: a live display cannot be reconfigured, and a second one
    /// would come up without a mode at all. The mismatch is recorded in
    /// `modeMismatch` so the user is told why the resolution is not what they
    /// picked.
    public func acquire(identity: VirtualDisplayIdentity,
                        refreshRate: Double = 60) throws -> VirtualDisplay {
        if let display {
            if display.identity.width != identity.width
                || display.identity.height != identity.height {
                let wanted = "\(identity.width)×\(identity.height)"
                let actual = "\(display.width)×\(display.height)"
                let note = "Another display is already using \(actual); macOS allows only "
                    + "one virtual display per app, so \(wanted) was not created. "
                    + "The stream is scaled to \(wanted) instead."
                if modeMismatch != note { modeMismatch = note }
                print("[vd] \(note)")
            } else if display.refreshRate != refreshRate {
                print("[vd] reusing \(display.actualMode) at \(display.refreshRate)Hz; "
                      + "refresh rate is fixed at creation")
            }
            holders += 1
            inUse = true
            return display
        }

        if claimedByBroadcast { throw VirtualDisplayError.heldByBroadcast }
        let created = try VirtualDisplay(identity: identity, refreshRate: refreshRate)
        display = created
        holders = 1
        inUse = true
        modeMismatch = nil
        print("[vd] created display \(created.displayID): \(created.actualMode)")
        return created
    }

    /// A session has finished with the display.
    ///
    /// The display is deliberately *not* destroyed. Releasing it here is what
    /// caused the original leak, and recreating it does not work anyway - a
    /// process that has already made a virtual display cannot make another one
    /// that gets a mode. So disconnect returns it to the pool, where the next
    /// connect picks it up.
    public func release() {
        // Never go below zero: release() can be reached from a teardown that
        // runs after a failed start, and a negative count would make the next
        // acquire() not set inUse at all.
        if holders > 0 { holders -= 1 }
        inUse = holders > 0
        print("[vd] display \(modeLabel) returned to the pool "
              + "(\(holders) session(s) still holding)")
    }

    /// How many sessions currently hold the display.
    public var holderCount: Int { holders }

    /// Remove the display. Only safe when the process is ending: afterwards this
    /// process can never create another one that works.
    public func releaseAll() {
        display?.destroy()
        display = nil
        holders = 0
        inUse = false
        modeMismatch = nil
    }
}
