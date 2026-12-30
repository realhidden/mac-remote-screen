import CoreVideo
import XCTest
@testable import MRSServerPayload

final class RepeatsTests: XCTestCase {
    private func picture(_ value: (Int, Int) -> UInt8) throws -> CVPixelBuffer {
        var b: CVPixelBuffer?
        CVPixelBufferCreate(nil, 100, 50, kCVPixelFormatType_32BGRA, nil, &b)
        let p = try XCTUnwrap(b)
        CVPixelBufferLockBaseAddress(p, [])
        let to = CVPixelBufferGetBaseAddress(p)!.assumingMemoryBound(to: UInt8.self), stride = CVPixelBufferGetBytesPerRow(p)
        for y in 0..<50 { for x in 0..<400 { to[y * stride + x] = value(x / 4, y) } }
        CVPixelBufferUnlockBaseAddress(p, [])
        return p
    }

    func testNoiseIsARepeatAndAChangeIsNot() throws {
        let r = Repeats(), grey = try picture { x, y in UInt8(x + y) }
        XCTAssertFalse(r.isRepeat(grey)) // nothing sent yet
        r.willSend(grey)
        XCTAssertTrue(r.isRepeat(grey))
        XCTAssertTrue(r.isRepeat(try picture { x, y in UInt8(x + y + (x + y) % 2) }))
        XCTAssertFalse(r.isRepeat(try picture { x, y in x == 99 && y > 40 ? 0 : UInt8(x + y) })) // a cursor in the last corner
        XCTAssertFalse(r.isRepeat(try picture { x, y in UInt8(x + y + 4) })) // a fade
    }

    func testAFadeIsMeasuredAgainstWhatWasSent() throws {
        let r = Repeats()
        r.willSend(try picture { _, _ in 100 })
        XCTAssertEqual(try (101...104).map { v in r.isRepeat(try picture { _, _ in UInt8(v) }) }, [true, true, true, false])
    }
}
