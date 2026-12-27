import Foundation

/// The bitrate for a screen that cannot take every captured frame.
///
/// A frame may have its share of the bits per second however few frames the screen takes
/// (FrameWindow), and an old screen's decoding time follows the bits: full-screen video at 50 KB a
/// frame came down to 11 frames a second on an iMac G4. So the bitrate follows the square of the
/// share of frames that went out. The picture keeps its size; what the screen still cannot take
/// is left out as whole frames.
public struct StreamPace {
    private static let lowest = 0.15

    public private(set) var bitrate: Int
    private let full: Int, fps: Int, enough: Int
    private var share = 1.0
    private var since = Date()
    private var captured = 0, encoded = 0

    /// `enough`: frames a second worth giving up bits for. More are taken if they come.
    public init(bitrate: Int, fps: Int, enough: Int) {
        (self.bitrate, full, self.fps, self.enough) = (bitrate, bitrate, fps, min(fps, enough))
    }

    /// A captured frame went to the encoder.
    public mutating func didEncode() { encoded += 1 }

    /// A frame was captured. True when `bitrate` changed: looked at once a second.
    public mutating func didCapture(now: Date = Date()) -> Bool {
        captured += 1
        let seconds = now.timeIntervalSince(since)
        guard seconds >= 1 else { return false }
        defer { (since, captured, encoded) = (now, 0, 0) }
        if Double(captured) / seconds < Double(fps) / 3 { return calm() }
        share = (share + min(1, Double(encoded) / min(Double(captured), Double(enough) * seconds))) / 2 // no jumps
        return update()
    }

    /// Nothing moves (much): all bits again. True when `bitrate` changed.
    public mutating func calm() -> Bool {
        share = 1
        return update()
    }

    private mutating func update() -> Bool {
        let next = Int(Double(full) * max(Self.lowest, share * share))
        // Small steps are not worth telling the encoder, except the last one up.
        guard next != bitrate, abs(next - bitrate) >= bitrate / 10 || next == full else { return false }
        bitrate = next
        return true
    }
}
