import CoreGraphics
import ApplicationServices
import Foundation

/// Input from the client, decoded from a `flagInput` control record.
/// Wire format: see common/src/input.rs.
public enum InputEvent: Equatable {
    case mouseRel(dx: Int16, dy: Int16)
    /// 0 left, 1 right, 2 middle.
    case button(button: UInt8, down: Bool)
    /// Lines; positive = up / left (macOS convention).
    case scroll(dx: Int16, dy: Int16)
    /// USB HID usage, page 0x07.
    case key(usage: UInt16, down: Bool)
}

/// Decode a payload into events, stopping at the first malformed record.
public func decodeInputEvents(_ b: [UInt8]) -> [InputEvent] {
    var out: [InputEvent] = []
    var i = 0
    func i16(_ o: Int) -> Int16 { Int16(bitPattern: UInt16(b[o]) << 8 | UInt16(b[o + 1])) }
    while i < b.count {
        switch b[i] {
        case 0x01 where i + 5 <= b.count:
            out.append(.mouseRel(dx: i16(i + 1), dy: i16(i + 3))); i += 5
        case 0x02 where i + 3 <= b.count:
            out.append(.button(button: b[i + 1], down: b[i + 2] != 0)); i += 3
        case 0x03 where i + 5 <= b.count:
            out.append(.scroll(dx: i16(i + 1), dy: i16(i + 3))); i += 5
        case 0x04 where i + 4 <= b.count:
            out.append(.key(usage: UInt16(b[i + 2]) << 8 | UInt16(b[i + 3]), down: b[i + 1] != 0)); i += 4
        default:
            return out
        }
    }
    return out
}

/// HID usage (page 0x07) -> macOS virtual key code (ANSI layout).
public enum HIDKeymap {
    static let letters: [UInt16] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6,
    ]  // a...z
    static let digits: [UInt16] = [18, 19, 20, 21, 23, 22, 26, 28, 25, 29]  // 1...9, 0
    static let fkeys: [UInt16] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111]  // F1...F12

    public static func keyCode(forUsage u: UInt16) -> UInt16? {
        switch u {
        case 0x04...0x1d: return letters[Int(u - 0x04)]
        case 0x1e...0x27: return digits[Int(u - 0x1e)]
        case 0x28: return 36   // return
        case 0x29: return 53   // escape
        case 0x2a: return 51   // delete (backspace)
        case 0x2b: return 48   // tab
        case 0x2c: return 49   // space
        case 0x2d: return 27   // -
        case 0x2e: return 24   // =
        case 0x2f: return 33   // [
        case 0x30: return 30   // ]
        case 0x31, 0x32: return 42  // backslash
        case 0x33: return 41   // ;
        case 0x34: return 39   // '
        case 0x35: return 50   // `
        case 0x36: return 43   // ,
        case 0x37: return 47   // .
        case 0x38: return 44   // /
        case 0x39: return 57   // caps lock
        case 0x3a...0x45: return fkeys[Int(u - 0x3a)]
        case 0x49: return 114  // insert -> help
        case 0x4a: return 115  // home
        case 0x4b: return 116  // page up
        case 0x4c: return 117  // forward delete
        case 0x4d: return 119  // end
        case 0x4e: return 121  // page down
        case 0x4f: return 124  // right
        case 0x50: return 123  // left
        case 0x51: return 125  // down
        case 0x52: return 126  // up
        case 0xe0: return 59   // left control
        case 0xe1: return 56   // left shift
        case 0xe2: return 58   // left option
        case 0xe3: return 55   // left command
        case 0xe4: return 62   // right control
        case 0xe5: return 60   // right shift
        case 0xe6: return 61   // right option
        case 0xe7: return 54   // right command
        default: return nil
        }
    }

    /// What a real keyboard adds to the flags of these keys. The Mac's own shortcuts ask for it:
    /// Mission Control is Control + Fn + up, not Control + up.
    public static func intrinsicFlags(forUsage u: UInt16) -> CGEventFlags {
        switch u {
        case 0x4f...0x52: return [.maskSecondaryFn, .maskNumericPad]  // arrows
        case 0x3a...0x45, 0x49...0x4e: return .maskSecondaryFn  // F1...F12, insert ... page down
        default: return []
        }
    }

    /// The `CGEventFlags` bit a modifier usage controls, if it is one.
    static func flag(forUsage u: UInt16) -> CGEventFlags? {
        switch u {
        case 0xe0, 0xe4: return .maskControl
        case 0xe1, 0xe5: return .maskShift
        case 0xe2, 0xe6: return .maskAlternate
        case 0xe3, 0xe7: return .maskCommand
        case 0x39: return .maskAlphaShift
        default: return nil
        }
    }
}

/// Turns client input into real events on this Mac.
///
/// Needs the Accessibility grant (`AXIsProcessTrusted`); without it `post` does
/// nothing, so the injector says so once instead of failing silently. Set
/// `MRS_INPUT_DRYRUN=1` to log events without posting them (tests, and trying
/// the client without taking over the pointer).
public final class InputInjector {
    private let dryRun: Bool
    private let source = CGEventSource(stateID: .hidSystemState)
    private let lock = NSLock()
    private var flags: CGEventFlags = []
    private var buttons: Set<UInt8> = []
    /// Keys currently down (HID usages), to tell a repeat from a new press.
    private var heldKeys: Set<UInt16> = []
    private var position: CGPoint?
    private var lastClick: (time: TimeInterval, count: Int64, button: UInt8)?
    private var warnedUntrusted = false
    /// The display the pointer is confined to: the one a clone mirrors, or the extended
    /// display itself.
    public var bounds: () -> CGRect = { CGDisplayBounds(CGMainDisplayID()) }
    /// Flip both scroll axes. Injected wheel events bypass the Mac's own "natural scrolling"
    /// handling of the appliance's trackpad, so the direction is set per screen instead.
    public var invertScroll = false
    public private(set) var injected = 0

    public init(dryRun: Bool = ProcessInfo.processInfo.environment["MRS_INPUT_DRYRUN"] == "1") {
        self.dryRun = dryRun
    }

    /// Ask for the Accessibility grant (shows the system prompt once).
    @discardableResult
    public static func requestTrust() -> Bool {
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        return AXIsProcessTrustedWithOptions(opts)
    }

    public func handle(_ events: [InputEvent]) {
        lock.lock()
        defer { lock.unlock() }
        if !dryRun && !AXIsProcessTrusted() {
            if !warnedUntrusted {
                warnedUntrusted = true
                print("[input] Accessibility access is not granted; client input is ignored. "
                      + "Grant it in System Settings > Privacy & Security > Accessibility.")
                _ = Self.requestTrust()
            }
            return
        }
        for e in events {
            injected += 1
            if dryRun {
                print("[input] (dry run) \(e)")
                continue
            }
            switch e {
            case .mouseRel(let dx, let dy): move(dx: Double(dx), dy: Double(dy))
            case .button(let b, let down): click(button: b, down: down)
            case .scroll(let dx, let dy): scroll(dx: dx, dy: dy)
            case .key(let u, let down): key(usage: u, down: down)
            }
        }
    }

    /// Where the next event lands: the pointer as last placed or as the Mac has it, as long as
    /// that is on the screen's display; otherwise the middle of it (the screen's input starts
    /// on the screen, not wherever the Mac's own trackpad left the pointer).
    private func current() -> CGPoint {
        let b = bounds()
        if let p = position, b.contains(p) { return p }
        if let p = CGEvent(source: nil)?.location, b.contains(p) { return p }
        return CGPoint(x: b.midX, y: b.midY)
    }

    private func move(dx: Double, dy: Double) {
        let b = bounds()
        var p = current()
        p.x = min(max(p.x + dx, b.minX), b.maxX - 1)
        p.y = min(max(p.y + dy, b.minY), b.maxY - 1)
        position = p
        let (type, button): (CGEventType, CGMouseButton) =
            buttons.contains(0) ? (.leftMouseDragged, .left)
            : buttons.contains(1) ? (.rightMouseDragged, .right)
            : buttons.contains(2) ? (.otherMouseDragged, .center)
            : (.mouseMoved, .left)
        guard let ev = CGEvent(mouseEventSource: source, mouseType: type,
                               mouseCursorPosition: p, mouseButton: button) else { return }
        ev.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx))
        ev.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
        ev.flags = flags
        ev.post(tap: .cghidEventTap)
    }

    private func click(button b: UInt8, down: Bool) {
        let p = current()
        position = p
        let (type, button): (CGEventType, CGMouseButton)
        switch b {
        case 0: (type, button) = (down ? .leftMouseDown : .leftMouseUp, .left)
        case 1: (type, button) = (down ? .rightMouseDown : .rightMouseUp, .right)
        default: (type, button) = (down ? .otherMouseDown : .otherMouseUp, .center)
        }
        if down { buttons.insert(b) } else { buttons.remove(b) }
        guard let ev = CGEvent(mouseEventSource: source, mouseType: type,
                               mouseCursorPosition: p, mouseButton: button) else { return }
        // Double/triple click: same button again within the system interval.
        let now = ProcessInfo.processInfo.systemUptime
        var count: Int64 = 1
        if down {
            if let l = lastClick, l.button == b, now - l.time < NSEvent_doubleClickInterval {
                count = min(l.count + 1, 3)
            }
            lastClick = (now, count, b)
        } else if let l = lastClick {
            count = l.count
        }
        ev.setIntegerValueField(.mouseEventClickState, value: count)
        ev.flags = flags
        ev.post(tap: .cghidEventTap)
    }

    private func scroll(dx: Int16, dy: Int16) {
        let sign: Int32 = invertScroll ? -1 : 1
        guard let ev = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2,
                               wheel1: sign * Int32(dy), wheel2: sign * Int32(dx), wheel3: 0) else { return }
        ev.flags = flags
        ev.post(tap: .cghidEventTap)
    }

    /// The pinch gesture's usage (client/src/input.rs `APPS`).
    private static let appsUsage: UInt16 = 0xf4

    private func openApps() {
        let dir = "/System/Applications/"
        guard let app = ["Apps.app", "Launchpad.app"].map({ dir + $0 })
            .first(where: { FileManager.default.fileExists(atPath: $0) }) else { return }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        p.arguments = [app]
        try? p.run()
    }

    private func key(usage: UInt16, down: Bool) {
        if usage == Self.appsUsage {
            if down { openApps() }
            return
        }
        guard let code = HIDKeymap.keyCode(forUsage: usage) else { return }
        if let f = HIDKeymap.flag(forUsage: usage) {
            // Modifiers are state, not characters: track them and emit
            // flagsChanged. Caps Lock toggles on each press.
            if f == .maskAlphaShift {
                if down { flags.formSymmetricDifference(f) }
            } else if down {
                flags.insert(f)
            } else {
                flags.remove(f)
            }
            guard let ev = CGEvent(source: source) else { return }
            ev.type = .flagsChanged
            ev.setIntegerValueField(.keyboardEventKeycode, value: Int64(code))
            ev.flags = flags
            ev.post(tap: .cghidEventTap)
            return
        }
        guard let ev = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(code), keyDown: down) else { return }
        ev.flags = flags.union(HIDKeymap.intrinsicFlags(forUsage: usage))
        // The screen repeats a held key by sending the same key-down again (its keyboard cannot
        // autorepeat); mark those, so the Mac treats them like its own autorepeat.
        if down {
            if !heldKeys.insert(usage).inserted {
                ev.setIntegerValueField(.keyboardEventAutorepeat, value: 1)
            }
        } else {
            heldKeys.remove(usage)
        }
        ev.post(tap: .cghidEventTap)
    }

    /// Let go of everything held: a client that vanishes mid-drag or with a
    /// modifier down must not leave the Mac stuck in that state.
    public func releaseAll() {
        lock.lock()
        defer { lock.unlock() }
        heldKeys.removeAll()
        for b in buttons { click(button: b, down: false) }
        buttons.removeAll()
        if flags.contains(.maskShift) || flags.contains(.maskControl)
            || flags.contains(.maskAlternate) || flags.contains(.maskCommand) {
            flags.subtract([.maskShift, .maskControl, .maskAlternate, .maskCommand])
            if let ev = CGEvent(source: source) {
                ev.type = .flagsChanged
                ev.flags = flags
                ev.post(tap: .cghidEventTap)
            }
        }
    }
}

/// `NSEvent.doubleClickInterval` without importing AppKit into the library.
private let NSEvent_doubleClickInterval: TimeInterval = 0.5
