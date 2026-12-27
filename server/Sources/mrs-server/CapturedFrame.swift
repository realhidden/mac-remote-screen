import CoreVideo
import Foundation

/// A captured frame in whatever layout the capture source produced.
///
/// This exists because the two capture paths do not agree on a pixel format,
/// and the difference is not cosmetic:
///
/// - The old `SCScreenshotManager` poll produced tightly packed BGRA.
/// - `SCStream` produces biplanar 4:2:0 (`'420v'`), whatever
///   `SCStreamConfiguration.pixelFormat` asks for.
///
/// Threading a bare `[UInt8]` made that a silent corruption: the encoder
/// assumed 4 bytes per pixel and copied past the end of a 1.5 bytes-per-pixel
/// buffer, so the appliance showed garbage. The size mismatch is the whole
/// signal that the format has to travel with the bytes.
public enum PixelFormat: Equatable {
    /// Tightly packed 8-bit BGRA, 4 bytes per pixel.
    case bgra
    /// Biplanar 4:2:0, luma plane then chroma plane, both 8-bit.
    case biplanar420
}

public struct CapturedFrame {
    public let width: Int
    public let height: Int
    public let format: PixelFormat
    /// Bytes per row of the luma plane, or of the image itself for BGRA.
    ///
    /// Not always `width * bytesPerPixel`. ScreenCaptureKit hands back
    /// 1366-wide BGRA with a stride of 5504, not 5464: the rows are padded so
    /// each starts on a 64-byte boundary. Reading the same data as if it were
    /// tightly packed reads 40 bytes short on every row, and that error
    /// compounds down the image - the picture comes out sheared, further off
    /// at the bottom than the top, which looks like a geometry fault and is
    /// not one. Carrying the stride is what stops it.
    public let bytesPerRow: Int
    /// BGRA: the whole image. Biplanar 4:2:0: the luma plane, `height` rows.
    public let luma: [UInt8]
    /// Biplanar 4:2:0 only: the interleaved CbCr plane, `height/2` rows.
    public let chroma: [UInt8]?
    /// Bytes per row of the chroma plane, if there is one. Derived from
    /// the luma stride when not given: interleaved CbCr rows are as wide as luma rows.
    public let chromaBytesPerRow: Int

    public init(width: Int, height: Int, format: PixelFormat, bytesPerRow: Int,
                luma: [UInt8], chroma: [UInt8]? = nil, chromaBytesPerRow: Int? = nil) {
        self.width = width
        self.height = height
        self.format = format
        self.bytesPerRow = bytesPerRow
        self.luma = luma
        self.chroma = chroma
        self.chromaBytesPerRow = chromaBytesPerRow ?? bytesPerRow
    }

    /// A tightly packed BGRA frame, as the polling capture path and the
    /// test-pattern generator both produce.
    public static func bgra(width: Int, height: Int, _ pixels: [UInt8]) -> CapturedFrame {
        CapturedFrame(width: width, height: height, format: .bgra,
                      bytesPerRow: width * 4, luma: pixels, chroma: nil)
    }

    /// Bytes as they would be laid out in memory, for the raw passthrough
    /// path. Only meaningful for BGRA: shipping the 4:2:0 planes to a client
    /// that expects BGRA is exactly the corruption this type exists to stop.
    public var tightlyPacked: [UInt8]? {
        format == .bgra ? luma : nil
    }
}
