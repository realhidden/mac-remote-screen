import Foundation

/// What a Mac needs to start over the network, from the app's bundle (image/netbsd/storm/release.sh).
public struct NetBootFiles {
    let loader: Data
    private(set) var blocks: [String: Data]
    /// What an iMac G3 asks for by name, from what is typed into its Open Firmware: the script
    /// (image/netbsd/storm/macppc/mrsnet.fth), then what that loads. Its root is on a stick.
    private let typed: [String: Data]
    static let script = "mrsnet.fth"
    private static let typedNames = [script, "ofwboot.xcf", "netbsd-g3.gz"]
    public var hasOpenFirmware: Bool { typed.count == Self.typedNames.count }

    /// StickSetup.encoded(): WiFi, ssh key and firmware for the Macs that start from here.
    public var setup: Data? {
        get { blocks[Self.setupName] }
        set { blocks[Self.setupName] = newValue }
    }
    static let setupName = "mrs-setup"

    public init(folder: URL) throws {
        func read(_ n: String) throws -> Data { try Data(contentsOf: folder.appending(path: n), options: .mappedIfSafe) }
        loader = try read("netboot.efi")
        var all: [String: Data] = [:]
        for n in ["netbsd.xz", "netroot.xz", "netbsd32.xz", "netroot32.xz"] { all[n] = try read(n) }
        blocks = all
        typed = Self.typedNames.reduce(into: [:]) { $0[$1] = try? read($1) }
    }

    init(loader: Data, blocks: [String: Data], typed: [String: Data] = [:]) {
        self.loader = loader
        self.blocks = blocks
        self.typed = typed
    }

    enum Named { case typed(String, Data), missing(String), other }

    /// The file that a TFTP request names, for Open Firmware. Everything else is for the Intel
    /// firmware, which has one file to ask for.
    func named(_ request: Data, server: [UInt8], client: [UInt8]) -> Named {
        let path = String(decoding: request.dropFirst(2).prefix { $0 != 0 }, as: UTF8.self)
        let name = path.split { $0 == "/" || $0 == "\\" }.last?.lowercased() ?? ""
        guard Self.typedNames.contains(name) else { return .other }
        guard var d = typed[name] else { return .missing(name) }
        if name == Self.script {
            // Open Firmware wants its lines to end the old way.
            let text = String(decoding: d, as: UTF8.self)
                .replacingOccurrences(of: "@SERVER@", with: Address(server, 0).text)
                .replacingOccurrences(of: "@CLIENT@", with: Address(client, 0).text)
                .replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\n", with: "\r")
            d = Data(text.utf8)
        }
        return .typed(name, d)
    }

    /// The loader with both addresses in the places it has for them (efiboot/efinetload.c); the
    /// file holds it twice, for 32 and 64 bit.
    func loader(server: [UInt8], client: [UInt8]) -> Data {
        var d = loader
        let digits = { (a: [UInt8]) in a.map { String(format: "%03d", $0) }.joined(separator: ".") }
        let blank = "MRSNETBOOT server=000.000.000.000 client=000.000.000.000"
        let filled = "MRSNETBOOT server=\(digits(server)) client=\(digits(client))"
        while let r = d.range(of: Data(blank.utf8)) { d.replaceSubrange(r, with: Data(filled.utf8)) }
        return d
    }

    /// One request of the loader's own protocol.
    struct Request {
        let first: Int, count: Int, name: String
        init?(_ d: Data) {
            let b = [UInt8](d)
            guard b.count > 12, b.prefix(4).elementsEqual("MRSG".utf8) else { return nil }
            func be32(_ at: Int) -> Int { b[at..<at + 4].reduce(0) { $0 << 8 | Int($1) } }
            first = be32(4)
            count = min(be32(8), 64)
            name = String(decoding: b[12...].prefix { $0 != 0 }, as: UTF8.self)
        }
    }

    /// The packets to send back.
    func answer(_ r: Request) -> [Data] {
        let first = r.first, count = r.count
        func head(_ block: Int, _ size: UInt32) -> Data {
            var d = Data("MRSD".utf8)
            for v in [UInt32(truncatingIfNeeded: block), size] { withUnsafeBytes(of: v.bigEndian) { d.append(contentsOf: $0) } }
            return d
        }
        guard let f = blocks[r.name] else { return [head(first, .max)] }
        return (first..<first + count).compactMap { n in
            let at = n * 1024
            guard at < f.count else { return nil }
            return head(n, UInt32(f.count)) + f.subdata(in: f.startIndex + at..<f.startIndex + min(f.count, at + 1024))
        }
    }
}

/// One file going out over TFTP (RFC 1350, with the block size option of RFC 2348 and tsize of 2349).
struct TFTPTransfer {
    let data: Data
    let blockSize: Int
    private(set) var acked = -1      // the options count as block 0
    private let options: [(String, Int)]

    /// The bare protocol, whatever was asked: blocks of 512. All that Open Firmware is known to take.
    init?(plain data: Data, request: Data) {
        guard request.count > 4, request.prefix(2) == Data([0, 1]) else { return nil }
        self.data = data
        blockSize = 512
        options = []
        acked = 0
    }

    /// The transfer a read request asks for.
    init?(request: Data, data: Data) {
        let b = [UInt8](request)
        guard b.count > 4, b[0] == 0, b[1] == 1 else { return nil }
        let words = b[2...].split(separator: 0, omittingEmptySubsequences: false).map { String(decoding: $0, as: UTF8.self).lowercased() }
        guard words.count >= 2, words[1] == "octet" else { return nil }
        var size = 512, said: [(String, Int)] = []
        for i in stride(from: 2, to: words.count - 1, by: 2) {
            if words[i] == "blksize", let n = Int(words[i + 1]), n >= 8 {
                size = min(n, 1428)
                said.append(("blksize", size))
            } else if words[i] == "tsize" {
                said.append(("tsize", data.count))
            }
        }
        self.data = data
        blockSize = size
        options = said
        if said.isEmpty { acked = 0 }
    }

    var part: Double { min(1, Double(max(0, acked) * blockSize) / Double(max(1, data.count))) }

    /// The packet to send now (again), or nil when all has arrived.
    var packet: Data? {
        if acked < 0 {
            var d = Data([0, 6])
            for (k, v) in options { d += Data(k.utf8) + [0] + Data(String(v).utf8) + [0] }
            return d
        }
        // A last block shorter than the others ends it, an empty one if need be.
        guard acked <= data.count / blockSize else { return nil }
        let at = acked * blockSize, n = UInt16(truncatingIfNeeded: acked + 1)
        return Data([0, 3, UInt8(n >> 8), UInt8(n & 255)]) + data.subdata(in: data.startIndex + at..<data.startIndex + min(data.count, at + blockSize))
    }

    enum Said { case go, ignore, stop }

    mutating func hear(_ d: Data) -> Said {
        let b = [UInt8](d)
        guard b.count >= 4 else { return .ignore }
        if b[1] == 5 { return .stop }
        guard b[1] == 4, UInt16(b[2]) << 8 | UInt16(b[3]) == UInt16(truncatingIfNeeded: acked + 1) else { return .ignore }
        acked += 1
        return .go
    }
}
