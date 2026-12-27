import Compression
import XCTest
@testable import StickWriter

final class StickWriterTests: XCTestCase {
    private var tmp: URL!

    override func setUpWithError() throws {
        tmp = FileManager.default.temporaryDirectory.appending(path: "mrs-stick-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
    }

    override func tearDown() { try? FileManager.default.removeItem(at: tmp) }

    /// An image with a partition map and a setup partition, like merge-multi.py makes.
    private func image(_ size: Int) -> Data {
        var d = Data((0..<size).map { UInt8(truncatingIfNeeded: $0 &* 31 >> 7) })
        d.replaceSubrange(0..<2048, with: Data(count: 2048))
        d.replaceSubrange(0..<2, with: Data("ER".utf8))
        for (i, name, start, blocks) in [(1, "Apple", 1, 63), (2, "mrs-setup", size / 512 - 128, 128)] {
            var e = Data("PM\0\0".utf8)
            for v in [2, start, blocks] { e.append(be: UInt32(v)) }
            e.append(Data(name.utf8))
            d.replaceSubrange(i * 512..<i * 512 + e.count, with: e)
        }
        return d
    }

    func testWiFiKeyIsWPA2s() {
        // IEEE 802.11i, annex H.4.
        XCTAssertEqual(StickSetup.WiFi(name: "IEEE", password: "password").key,
                       "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e")
        XCTAssertEqual(StickSetup.WiFi(name: "open", password: "").key, "")
        XCTAssertNotNil(StickSetup.WiFi(name: "x", password: "short").problem)
        XCTAssertNil(StickSetup.WiFi(name: "x", password: "long enough").problem)
    }

    func testEncoding() {
        XCTAssertEqual(StickSetup.crc32(Data("123456789".utf8)), 0xcbf4_3926)
        let d = StickSetup(sshKeys: "k").encoded()
        XCTAssertEqual(d.count, 512)
        XCTAssertEqual(d.prefix(9), Data("MRSSETUP1".utf8))
        XCTAssertEqual(d[16..<20], Data([0, 0, 0, 10]))
        XCTAssertEqual(d[24..<34], Data([0, 3, 0, 0, 0, 1]) + Data("sshk".utf8))
        XCTAssertTrue(StickSetup.isPublicKey("ssh-ed25519 AAAA me"))
        XCTAssertFalse(StickSetup.isPublicKey("-----BEGIN OPENSSH PRIVATE KEY-----"))
    }

    func testOnlyDisksThatMayBeErased() {
        func ok(_ i: [String: Any]) -> Bool { Disks.allowed(["WholeDisk": true, "WritableMedia": true].merging(i) { $1 }, images: false) }
        XCTAssertTrue(ok(["Internal": false, "BusProtocol": "USB"]))
        XCTAssertTrue(ok(["Internal": true, "BusProtocol": "Secure Digital"]))
        XCTAssertFalse(ok(["Internal": true, "BusProtocol": "Apple Fabric"]))
        XCTAssertFalse(ok(["BusProtocol": "USB"]))      // not said to be external
        XCTAssertFalse(ok(["Internal": false, "BusProtocol": "Disk Image"]))
        XCTAssertFalse(ok(["Internal": false, "BusProtocol": "USB", "WritableMedia": false]))
        XCTAssertEqual(Disks.whole("disk12s3"), "disk12")
    }

    /// The real thing, onto a disk image that macOS has attached as a disk.
    func testWritesAndChecksADisk() async throws {
        let size = 9 << 20, img = image(size), plain = tmp.appending(path: "a.img")
        try img.write(to: plain)
        var packed = Data()
        let pack = try OutputFilter(.compress, using: .lzma) { if let d = $0 { packed.append(d) } }
        try pack.write(img)
        try pack.finalize()
        let xz = tmp.appending(path: "a.img.xz")
        try packed.write(to: xz)

        let disk = tmp.appending(path: "disk.dmg")
        XCTAssertTrue(FileManager.default.createFile(atPath: disk.path, contents: Data(count: 16 << 20)))
        let said = try await tool("/usr/bin/hdiutil", ["attach", "-nomount", "-imagekey", "diskimage-class=CRawDiskImage", disk.path])
        let id = String(decoding: try XCTUnwrap(said), as: UTF8.self).split(whereSeparator: \.isWhitespace)[0].dropFirst(5)
        let listed = await Disks.sticks(images: true)
        let stick = try XCTUnwrap(listed.first { $0.id == id })
        XCTAssertEqual(stick.size, 16 << 20)
        let shown = await Disks.sticks()
        XCTAssertFalse(shown.contains { $0.id == id })

        let setup = StickSetup(wifi: .init(name: "Net", password: "password"), sshKeys: "ssh-ed25519 AAAA", firmware: [("a/b", Data([1, 2, 3]))])
        try await StickWriter(stick).write(image: xz, imageSize: size, setup: setup, eject: false) { _ in }
        // Then only new settings, on the same stick.
        try await StickWriter(stick).write(image: nil, imageSize: 0, setup: StickSetup(sshKeys: "ssh-rsa BBBB"), eject: false) { _ in }
        _ = try await tool("/usr/bin/hdiutil", ["detach", String(id)])

        var want = img
        let at = size - 128 * 512, first = setup.encoded(), second = StickSetup(sshKeys: "ssh-rsa BBBB").encoded()
        want.replaceSubrange(at..<at + first.count, with: first)
        want.replaceSubrange(at..<at + second.count, with: second)
        XCTAssertTrue(try Data(contentsOf: disk).prefix(size) == want)
    }

    /// For tests/qemu-stick.py: a stick as the app makes it, in the file MRS_STICK_OUT.
    func testMakesAStickForTheEmulator() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let out = env["MRS_STICK_OUT"], let xz = env["MRS_STICK"], let key = env["MRS_STICK_KEY"] else { throw XCTSkip("no MRS_STICK_OUT") }
        let size = try XCTUnwrap(Int(String(contentsOfFile: xz.replacingOccurrences(of: ".xz", with: ".size"), encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)))
        XCTAssertTrue(FileManager.default.createFile(atPath: out, contents: nil))
        try FileHandle(forWritingTo: URL(fileURLWithPath: out)).truncate(atOffset: 1_000_000_000)
        let said = try await tool("/usr/bin/hdiutil", ["attach", "-nomount", "-imagekey", "diskimage-class=CRawDiskImage", out])
        let id = String(decoding: try XCTUnwrap(said), as: UTF8.self).split(whereSeparator: \.isWhitespace)[0].dropFirst(5)
        let listed = await Disks.sticks(images: true)
        let stick = try XCTUnwrap(listed.first { $0.id == id })
        let recipe = URL(fileURLWithPath: #filePath).appending(path: "../../../../driver/firmware/recipe.json").standardizedFileURL
        let cache = URL(fileURLWithPath: out).deletingLastPathComponent().appending(path: "firmware")
        let firmware = try await Firmware(recipe: recipe, cache: cache).files { _ in }
        try await StickWriter(stick).write(
            image: URL(fileURLWithPath: xz), imageSize: size,
            setup: StickSetup(wifi: .init(name: "Emulated Net", password: "password"), sshKeys: String(contentsOfFile: key, encoding: .utf8), firmware: firmware),
            eject: false) { _ in }
        _ = try await tool("/usr/bin/hdiutil", ["detach", String(id)])
    }

    func testFirmwareComesOutOfTheDownloads() async throws {
        // MRS_FIRMWARE_TEST=1: 37 MB from Broadcom's and Apple's files.
        try XCTSkipUnless(ProcessInfo.processInfo.environment["MRS_FIRMWARE_TEST"] == "1")
        let recipe = URL(fileURLWithPath: #filePath).appending(path: "../../../../driver/firmware/recipe.json").standardizedFileURL
        let f = try Firmware(recipe: recipe, cache: tmp)
        XCTAssertFalse(f.ready)
        let files = try await f.files { _ in }
        XCTAssertEqual(files.count, 50)
        XCTAssertTrue(f.ready)
        XCTAssertLessThan(StickSetup(firmware: files).encoded().count, 8 << 20)
    }
}
