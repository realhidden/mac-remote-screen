import Accelerate
import Foundation

/// A software brightness applied to the frames this server puts on the wire.
///
/// Why this exists rather than a display brightness, and why the reasoning in
/// docs/PLAN.md needed correcting: the display being streamed is one
/// `CGVirtualDisplay` created by VirtualDisplay.swift, and a synthetic display
/// has no backlight. There is nothing to dim. The user is also not looking at
/// the Mac - they are looking at a remote appliance - so the Mac's own panel
/// brightness is not what they are asking to change either.
///
/// What they are actually asking for is "the picture arriving on the appliance
/// screen is too bright / too dark". That is a function of the pixel data, so
/// it is applied to the pixel data, on the way to the encoder. Nothing about
/// the Mac's real display is touched: the user's own screen is unaffected,
/// which is the property that makes this safe to do at all.
///
/// Measured on the 4:2:0 luma plane at 1366x768, folding the table lookup
/// into the copy the encoder already performs costs 0.123ms against 0.029ms
/// for the bare `memcpy` it replaces - one pass over the plane either way,
/// ~0.09ms, about 0.3% of one core at 30fps. A separate scaling pass over the
/// 4.2MB frame would have been a second full pass; this is not that.
///
/// On the BGRA path the same substitution is 0.525ms against 0.151ms.
public final class BrightnessLUT: @unchecked Sendable {
    /// 0.0 ... `most`, as the user set it.
    public let scale: Double

    /// Per-channel tables for the ARGB8888 path. Nil when unscaled, which is the
    /// default and the case the fast path exists for.
    ///
    /// One table, not four: vImage applies `alphaTable` to memory byte 0,
    /// `redTable` to byte 1, `greenTable` to byte 2 and `blueTable` to byte 3 -
    /// verified by giving each a distinct value and reading back which memory
    /// byte changed. A 32-bit little-endian BGRA frame is B,G,R,A in memory, so
    /// byte 0 is blue and byte 3 is alpha. Passing the same table for all four
    /// therefore scales all four bytes uniformly, which is what a brightness
    /// wants. Alpha is included deliberately: an opaque captured frame has 255
    /// there, and scaling it keeps the frame self-consistent rather than
    /// leaving a premultiplied buffer claiming more coverage than its colour.
    let rgb: [Pixel_8]?

    /// Table for the luma plane of biplanar 4:2:0. Nil when unscaled.
    ///
    /// Video range, so the table is built around the 16 luma black rather than
    /// zero: `y' = 16 + (y - 16) * k`. Scaling from zero instead would lift
    /// black to grey at every setting below full, which looks like a broken
    /// contrast curve rather than a dimmer screen.
    let luma: [Pixel_8]?

    /// Above 1 the middle tones are lifted, for old tubes that have grown dark. A plain factor would
    /// push everything bright into one white.
    public static let most = 2.0

    /// 0 ... 1 in and out; black stays black, and above 1 white stays white.
    static func curve(_ x: Double, _ k: Double) -> Double {
        k <= 1 ? x * k : k * x / (1 + (k - 1) * x)
    }

    public init(scale: Double) {
        let k = min(max(scale, 0), Self.most)
        self.scale = k
        if k == 1.0 {
            // Nil, not an identity table. The unscaled case is the default and
            // the fast path exists for it: a nil table keeps the encoder on the
            // `memcpy` it was already doing, so a server nobody has dimmed
            // behaves exactly as before and does not build 512 bytes of table
            // per change for nothing.
            self.rgb = nil
            self.luma = nil
            return
        }
        var rgb = [Pixel_8](repeating: 0, count: 256)
        var luma = [Pixel_8](repeating: 0, count: 256)
        for i in 0..<256 {
            let v = Double(i)
            rgb[i] = Pixel_8(min(255, max(0, (255 * Self.curve(v / 255, k)).rounded())))
            luma[i] = Pixel_8(min(255, max(0, (16 + 219 * Self.curve(min(1, max(0, (v - 16) / 219)), k)).rounded())))
        }
        self.rgb = rgb
        self.luma = luma
    }
}

/// Holds the current brightness and hands out immutable snapshots.
///
/// A reference type with a lock, rather than a value on `StreamServer`, for one
/// reason: the encoder is created and destroyed every time a client connects
/// (`setPipelineRunning`), so the setting has to outlive it. Keeping the table
/// here means the value survives the connect/disconnect cycle, and the next
/// encoder picks it up on creation - no re-send from the client, and no special
/// case for "brightness changed while nobody was watching".
public final class BrightnessControl: @unchecked Sendable {
    private let lock = NSLock()
    private var current: BrightnessLUT

    public init(scale: Double = 1.0) {
        self.current = BrightnessLUT(scale: scale)
    }

    public var scale: Double {
        lock.lock()
        defer { lock.unlock() }
        return current.scale
    }

    /// The table to encode the next frame with. One retain; safe to call from
    /// the capture queue.
    public func snapshot() -> BrightnessLUT {
        lock.lock()
        defer { lock.unlock() }
        return current
    }

    /// Returns true when the value actually moved, so a caller can avoid
    /// re-requesting a keyframe for a brightness it already had.
    @discardableResult
    public func set(scale: Double) -> Bool {
        let next = BrightnessLUT(scale: scale)
        lock.lock()
        let changed = next.scale != current.scale
        current = next
        lock.unlock()
        return changed
    }
}
