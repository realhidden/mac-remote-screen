import XCTest
@testable import NetBoot

private final class Notes: @unchecked Sendable {
    private let lock = NSLock()
    private var list: [String] = []
    var all: [String] { lock.withLock { list } }
    func add(_ s: String) { lock.withLock { list.append(s) } }
}

final class NetBootTests: XCTestCase {
    private func inform(_ apple: [UInt8], vendor: String = "AAPLBSDPC/i386/MacBookPro9,2", client: [UInt8] = [127, 0, 0, 1]) -> Data {
        var p = [UInt8](repeating: 0, count: 236)
        p[0] = 1; p[1] = 1; p[2] = 6
        p.replaceSubrange(4..<8, with: [9, 8, 7, 6])
        p.replaceSubrange(12..<16, with: client)
        p.replaceSubrange(28..<34, with: [2, 0, 0, 1, 2, 3])
        p += [99, 130, 83, 99, 53, 1, 8, 60, UInt8(vendor.utf8.count)] + Array(vendor.utf8)
        return Data(p + [43, UInt8(apple.count)] + apple + [255])
    }

    func testListThenSelect() throws {
        let list = try XCTUnwrap(BSDP.parse(inform([1, 1, 1, 2, 2, 1, 1, 5, 2, 3, 0xdf])))
        XCTAssertEqual(list.replyPort, 0x3df)
        XCTAssertTrue(list.isIntel)
        let me: [UInt8] = [10, 0, 0, 7]
        let a = [UInt8](try XCTUnwrap(BSDP.reply(to: list, server: me, name: "Screen", file: "f")))
        XCTAssertEqual(a[0], 2)
        XCTAssertEqual(Array(a[4..<8]), [9, 8, 7, 6])
        XCTAssertEqual(Array(a[12..<16]), [127, 0, 0, 1])
        XCTAssertNotNil(Data(a).range(of: Data([9, 11, 0x81, 0, 0x4d, 0x52, 6]) + Data("Screen".utf8)))
        XCTAssertEqual(Array(a[20..<24]), [0, 0, 0, 0])      // no file yet

        let pick: [UInt8] = [1, 1, 2, 2, 2, 1, 1, 3, 4, 10, 0, 0, 7, 8, 4, 0x81, 0, 0x4d, 0x52]
        let select = try XCTUnwrap(BSDP.parse(inform(pick)))
        let b = [UInt8](try XCTUnwrap(BSDP.reply(to: select, server: me, name: "Screen", file: "netboot.efi")))
        XCTAssertEqual(Array(b[20..<24]), me)
        XCTAssertEqual(String(decoding: b[108...].prefix { $0 != 0 }, as: UTF8.self), "netboot.efi")
        // Another server's.
        XCTAssertNil(BSDP.reply(to: select, server: [10, 0, 0, 8], name: "Screen", file: "f"))
    }

    func testOnlyMacsThatAskForItGetAnAnswer() {
        XCTAssertNil(BSDP.parse(inform([1, 1, 1], vendor: "MSFT 5.0")))
        XCTAssertNil(BSDP.parse(inform([1, 1, 1], client: [0, 0, 0, 0])))
        XCTAssertNil(BSDP.parse(Data(count: 300)))
        XCTAssertNil(BSDP.parse(Data([1, 2])))
        var discover = [UInt8](inform([1, 1, 1]))
        discover[242] = 1       // an ordinary DHCP request
        XCTAssertNil(BSDP.parse(Data(discover)))
    }

    func testLoaderGetsBothAddresses() {
        let blank = "MRSNETBOOT server=000.000.000.000 client=000.000.000.000"
        let f = NetBootFiles(loader: Data("a\(blank)b\(blank)".utf8), blocks: [:])
        let full = "MRSNETBOOT server=192.168.001.002 client=010.000.000.099"
        XCTAssertEqual(f.loader(server: [192, 168, 1, 2], client: [10, 0, 0, 99]), Data("a\(full)b\(full)".utf8))
    }

    private func socket(_ port: UInt16) -> (Int32, Address) {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        var wait = timeval(tv_sec: 3, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &wait, socklen_t(MemoryLayout<timeval>.size))
        return (fd, Address([127, 0, 0, 1], port))
    }

    /// Serves tests/qemu-netboot.py until its file is gone. MRS_NETBOOT: the release's folder.
    func testServesTheEmulator() throws {
        let env = ProcessInfo.processInfo.environment
        guard let folder = env["MRS_NETBOOT"], let flag = env["MRS_NETBOOT_FLAG"] else { throw XCTSkip("only for tests/qemu-netboot.py") }
        let base = UInt16(20000 + getpid() % 20000)
        var files = try NetBootFiles(folder: URL(filePath: folder))
        files.setup = try env["MRS_NETBOOT_SETUP"].map { try Data(contentsOf: URL(filePath: $0)) }
        let s = NetBootServer(files: files, name: "x", ports: (base, base + 1, 4969), at: [127, 0, 0, 1]) { print("netboot: \($0)") }
        s.loaded[[127, 0, 0, 1]] = Date()       // the emulator's own TFTP had the loader
        try s.start()
        setvbuf(stdout, nil, _IOLBF, 0)
        try "\(getpid())".write(toFile: flag, atomically: true, encoding: .utf8)
        while FileManager.default.fileExists(atPath: flag) { Thread.sleep(forTimeInterval: 0.2) }
        s.stop()
    }

    /// What an iMac G3 fetches, the way its Open Firmware does, next to the Intel loader.
    func testOpenFirmwareGetsItsFilesByName() throws {
        let script = Data("\\ a @SERVER@,x,@CLIENT@\n: b ;\r\n".utf8), kernel = Data((0..<51_200).map { UInt8(truncatingIfNeeded: $0 / 3) })
        let base = UInt16(20000 + getpid() % 20000) + 10, notes = Notes()
        let files = NetBootFiles(loader: Data("loader".utf8), blocks: [:], typed: ["mrsnet.fth": script, "netbsd-g3.gz": kernel])
        XCTAssertFalse(files.hasOpenFirmware)
        let s = NetBootServer(files: files, name: "x", ports: (base, base + 1, base + 2)) { if case .note(_, let n) = $0 { notes.add(n) } }
        try s.start()
        defer { s.stop() }
        func get(_ name: String) throws -> Data? {
            let (fd, to) = socket(base + 1)
            defer { close(fd) }
            to.send(Data([0, 1]) + Data("\(name)\0octet\0blksize\01024\0".utf8), fd)
            var got = Data()
            for n in 1... {
                let (d, from) = try XCTUnwrap(Address.receive(fd))
                if d[1] == 5 { return nil }
                XCTAssertEqual(Array(d.prefix(4)), [0, 3, UInt8(n >> 8), UInt8(n & 255)])   // no word about options
                got += d.dropFirst(4)
                from.send(Data([0, 4]) + d[2..<4], fd)
                if d.count < 516 { break }
            }
            return got
        }
        XCTAssertEqual(try get("mrsnet.fth"), Data("\\ a 127.0.0.1,x,127.0.0.1\r: b ;\r".utf8))
        XCTAssertEqual(try get("\\MRSNET.FTH")?.count, 32)
        XCTAssertEqual(try get("netbsd-g3.gz"), kernel)         // a whole number of blocks: an empty one ends it
        XCTAssertNil(try get("ofwboot.xcf"))                    // never the Intel loader instead
        XCTAssertTrue(s.loaded.isEmpty)                         // so no settings for it
        Thread.sleep(forTimeInterval: 0.2)
        XCTAssertTrue(notes.all.contains("Has mrsnet.fth. Type mrs-net there now"), "\(notes.all)")
    }

    func testLineForOpenFirmware() throws {
        XCTAssertEqual(OpenFirmware.command(client: " 127.0.0.9 "), "boot enet:127.0.0.1,mrsnet.fth,127.0.0.9")
        for bad in ["", "127.0.0.1", "127.0.0", "127.0.0.300", "127.0.0.9.1", "127.0.0.0", "127.255.255.255", "192.0.2.7", "iMac"] {
            XCTAssertNil(OpenFirmware.command(client: bad), bad)
        }
        // With several networks that hold it, the address that answers come from.
        for n in Address.networks() where n.address[0] != 127 {
            let other = Array(n.address.prefix(3)) + [n.address[3] == 77 ? 78 : 77]
            XCTAssertEqual(Address.local(for: other), Address.source(towards: other))
        }
    }

    func testServesEverythingOverRealSockets() throws {
        let loader = Data((0..<5000).map { UInt8(truncatingIfNeeded: $0 / 7) }), root = Data((0..<40_000).map { UInt8(truncatingIfNeeded: $0 / 5) })
        let base = UInt16(20000 + getpid() % 20000), notes = Notes()
        let s = NetBootServer(files: NetBootFiles(loader: loader, blocks: ["netroot.xz": root]), name: "x", ports: (base, base + 1, base + 2)) { if case .note(_, let n) = $0 { notes.add(n) } }
        try s.start()
        defer { s.stop() }
        XCTAssertThrowsError(try NetBootServer(files: NetBootFiles(loader: loader, blocks: [:]), name: "y", ports: (base, base + 3, base + 4)) { _ in }.start())

        for options in [[], ["blksize", "1024", "tsize", "0"]] {
            let (fd, to) = socket(base + 1)
            defer { close(fd) }
            to.send(Data([0, 1]) + Data((["any", "octet"] + options).joined(separator: "\0").utf8) + [0], fd)
            var got = Data(), size = 512, next: UInt16 = 1
            while true {
                let (d, from) = try XCTUnwrap(Address.receive(fd))
                if d[1] == 6 {
                    XCTAssertEqual(d.dropFirst(2), Data("blksize\u{0}1024\u{0}tsize\u{0}5000\u{0}".utf8))
                    size = 1024
                    from.send(Data([0, 4, 0, 0]), fd)
                    continue
                }
                XCTAssertEqual(Array(d.prefix(4)), [0, 3, UInt8(next >> 8), UInt8(next & 255)])
                got += d.dropFirst(4)
                from.send(Data([0, 4]) + d[2..<4], fd)
                next += 1
                if d.count - 4 < size { break }
            }
            XCTAssertEqual(got, loader)
        }

        let (fd, to) = socket(base + 2)
        defer { close(fd) }
        func ask(_ first: UInt8, _ count: UInt8, _ name: String) { to.send(Data("MRSG".utf8) + [0, 0, 0, first, 0, 0, 0, count] + Data(name.utf8) + [0], fd) }
        var got = Data()
        for first in stride(from: 0, to: 40, by: 16) {
            ask(UInt8(first), 16, "netroot.xz")
            for n in first..<min(40, first + 16) {
                let (d, _) = try XCTUnwrap(Address.receive(fd))
                XCTAssertEqual(Array(d.prefix(12)), Array("MRSD".utf8) + [0, 0, 0, UInt8(n), 0, 0, 0x9c, 0x40])
                got += d.dropFirst(12)
            }
        }
        XCTAssertEqual(got, root)
        XCTAssertTrue(notes.all.contains { $0.hasPrefix("Has netroot.xz") }, "\(notes.all)")
        // The settings go to a Mac that got the loader from here, as this one did.
        s.use(setup: Data("secret".utf8))
        ask(0, 16, "mrs-setup")
        XCTAssertEqual(try XCTUnwrap(Address.receive(fd)).0.dropFirst(12), Data("secret".utf8))
        ask(0, 16, "../secret")
        XCTAssertEqual(try XCTUnwrap(Address.receive(fd)).0, Data("MRSD".utf8) + [0, 0, 0, 0, 255, 255, 255, 255])
    }
}
