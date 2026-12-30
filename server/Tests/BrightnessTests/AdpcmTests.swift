import XCTest
@testable import MRSServerPayload

final class AdpcmTests: XCTestCase {
    private func pcm(_ samples: [Int]) -> [UInt8] {
        samples.flatMap { [UInt8(truncatingIfNeeded: $0), UInt8(truncatingIfNeeded: $0 >> 8)] }
    }

    /// The same signal and record are in common/src/lib.rs, where it is taken apart.
    func testTheRecordTheScreenIsTestedWith() {
        var a = Adpcm()
        var signal: [Int] = []
        for i in 0..<20 {
            signal.append(i * i * 60 - 9000)
            signal.append(i % 5 == 0 ? 32767 : i * 900 - 32768)
        }
        let r = a.records(pcm(signal))
        XCTAssertEqual(r.count, 1)
        XCTAssertEqual(r[0].map { String(format: "%02x", $0) }.joined(), "4101000000000000001cdcd800007fff000000f7f7f7f767f7f7f3f263f4e4038375d3840304")
    }

    func testAQuarterOfTheSizeAndWholeRecords() {
        var a = Adpcm()
        let r = a.records([UInt8](repeating: 1, count: 3840 + 4096))
        XCTAssertEqual(r.map(\.count), [10 + 8 + 1024, 10 + 8 + 960])
        XCTAssertEqual(a.records([]).count, 0)
    }

    func testSilence() {
        XCTAssertTrue(AudioWire.isSilent(pcm([0, 1, -1, 0])))
        XCTAssertFalse(AudioWire.isSilent(pcm([0, 0, 2, 0])))
        XCTAssertFalse(AudioWire.isSilent(pcm([0, 256, 0, 0])))
    }

    func testWhenSoundIsCompressed() {
        var c = SoundChoice()
        let t = Date()
        XCTAssertEqual(c.form(slow: true, tight: true, now: t), .pcm) // a client that never said it can
        c.wanted = Wire.soundOn | Wire.soundAdpcm
        XCTAssertEqual(c.form(slow: true, tight: false, now: t + 100), .adpcm)
        XCTAssertEqual(c.form(slow: false, tight: false, now: t + 100), .pcm)
        XCTAssertEqual(c.form(slow: false, tight: true, now: t + 101), .adpcm)
        XCTAssertEqual(c.form(slow: false, tight: false, now: t + 130), .adpcm)
        XCTAssertEqual(c.form(slow: false, tight: false, now: t + 132), .pcm)
        c.wanted = Wire.soundAdpcm // muted
        XCTAssertEqual(c.form(slow: true, tight: true, now: t + 133), .none)
    }

    func testWhatTheScreenSaysAboutSound() {
        guard case .sound(let bits) = ClientMessage.decode(flags: Wire.flagSound, payload: [3]) else { return XCTFail("not sound") }
        XCTAssertEqual(bits, Wire.soundOn | Wire.soundAdpcm)
    }
}
