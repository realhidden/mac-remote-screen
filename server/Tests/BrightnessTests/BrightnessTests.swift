import XCTest
@testable import MRSServerPayload

final class BrightnessTests: XCTestCase {
    func testFullIsNoTable() {
        XCTAssertNil(BrightnessLUT(scale: 1).luma)
        XCTAssertNil(BrightnessLUT(scale: 1).rgb)
    }

    func testAboveFullLiftsTheMiddleAndKeepsBothEnds() throws {
        let lut = BrightnessLUT(scale: 9)
        XCTAssertEqual(lut.scale, BrightnessLUT.most)
        let luma = try XCTUnwrap(lut.luma), rgb = try XCTUnwrap(lut.rgb)
        XCTAssertEqual([luma[16], luma[235], rgb[0], rgb[255]], [16, 235, 0, 255])
        XCTAssertEqual([rgb[128], luma[126]], [170, 162])
        for i in 17..<235 {
            XCTAssertGreaterThanOrEqual(luma[i], UInt8(i))
            XCTAssertGreaterThanOrEqual(luma[i], luma[i - 1])
        }
    }

    func testBelowFullDims() throws {
        let lut = BrightnessLUT(scale: 0.5)
        let luma = try XCTUnwrap(lut.luma), rgb = try XCTUnwrap(lut.rgb)
        XCTAssertEqual([luma[16], rgb[0], rgb[200]], [16, 0, 100])
        XCTAssertEqual(luma[216], 116)
    }
}
