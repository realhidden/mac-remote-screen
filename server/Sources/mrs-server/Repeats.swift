import CoreVideo
import CX264

/// Tells a captured picture that shows nothing new from a real one: see same.c. A slow screen has to take a repeat apart
/// like any other, and drops a real picture for it.
public final class Repeats {
    /// The largest difference that is none, per block: on average in 1/16 of a step of 255, and of a single value. A
    /// film's repeats had up to 52 and 37, its next picture 100, and a film without any never less than 40 in one value.
    static let mean = 56, most = 38

    private var sent: [UInt8] = []
    private var bytes = 0, rows = 0
    /// Of the last repeat, for the log.
    public private(set) var difference = (mean: 0, most: 0)

    public init() {}

    /// The first plane says enough: all of a BGRA picture, the brightness of a 4:2:0 one.
    private func plane<T>(_ b: CVPixelBuffer, _ body: (UnsafePointer<UInt8>, _ stride: Int, _ bytes: Int, _ rows: Int) -> T) -> T? {
        CVPixelBufferLockBaseAddress(b, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(b, .readOnly) }
        let planar = CVPixelBufferIsPlanar(b)
        guard let p = planar ? CVPixelBufferGetBaseAddressOfPlane(b, 0) : CVPixelBufferGetBaseAddress(b) else { return nil }
        return body(p.assumingMemoryBound(to: UInt8.self),
                    planar ? CVPixelBufferGetBytesPerRowOfPlane(b, 0) : CVPixelBufferGetBytesPerRow(b),
                    CVPixelBufferGetWidth(b) * (planar ? 1 : 4), CVPixelBufferGetHeight(b))
    }

    /// This one goes to the screen. A copy: the capture has only three buffers, and needs them back.
    public func willSend(_ frame: CVPixelBuffer) {
        _ = plane(frame) { p, stride, bytes, rows in
            if sent.count != bytes * rows { sent = [UInt8](repeating: 0, count: bytes * rows) }
            (self.bytes, self.rows) = (bytes, rows)
            sent.withUnsafeMutableBufferPointer { to in
                for y in 0..<rows { (to.baseAddress! + y * bytes).update(from: p + y * stride, count: bytes) }
            }
        }
    }

    /// Nothing to see that was not in the last one sent.
    public func isRepeat(_ frame: CVPixelBuffer) -> Bool {
        plane(frame) { p, stride, bytes, rows in
            guard bytes == self.bytes, rows == self.rows, !sent.isEmpty else { return false }
            var mean: Int32 = 0, most: Int32 = 0
            guard mrs_same(p, Int32(stride), sent, Int32(bytes), Int32(bytes), Int32(rows), Int32(Self.mean), Int32(Self.most),
                           &mean, &most) else { return false }
            difference = (Int(mean), Int(most))
            return true
        } ?? false
    }
}
