import Foundation

/// Apple's Boot Service Discovery Protocol: how a Mac that is held at N, or shows the Option key's
/// picker, finds something to start from on its network. It is DHCP INFORM with Apple's options
/// inside option 43. Only Macs that ask for that get an answer, so this lives next to the network's
/// ordinary DHCP server.
enum BSDP {
    /// Our one image. Bit 15 off would say "changed on every start"; this id is any fixed number
    /// from the range for images that one server has.
    static let imageID: UInt32 = 0x8100_4d52

    enum Kind: UInt8 { case list = 1, select = 2, failed = 3 }

    struct Request: Equatable {
        var kind: Kind
        var xid: [UInt8]
        var client: [UInt8]        // its address, as in ciaddr
        var hardware: [UInt8]      // chaddr, 16 bytes
        /// "AAPLBSDPC/i386/MacBookPro9,2"
        var vendorClass: String
        var replyPort: UInt16
        var server: [UInt8]?       // select: whom it chose
        var image: UInt32?
        var isIntel: Bool { vendorClass.hasPrefix("AAPLBSDPC/i386") }
    }

    private static let cookie: [UInt8] = [99, 130, 83, 99]

    private static func options(_ b: ArraySlice<UInt8>) -> [UInt8: [UInt8]] {
        var out: [UInt8: [UInt8]] = [:], i = b.startIndex
        while i < b.endIndex, b[i] != 255 {
            if b[i] == 0 { i += 1; continue }
            guard i + 1 < b.endIndex else { break }
            let n = Int(b[i + 1]), from = i + 2
            guard from + n <= b.endIndex else { break }
            out[b[i], default: []] += b[from..<from + n]
            i = from + n
        }
        return out
    }

    static func parse(_ data: Data) -> Request? {
        let b = [UInt8](data)
        guard b.count >= 240, b[0] == 1, Array(b[236..<240]) == cookie else { return nil }
        let o = options(b[240...])
        guard o[53] == [8], let vendor = o[60], let apple = o[43] else { return nil }   // DHCPINFORM
        let name = String(decoding: vendor.prefix { $0 != 0 }, as: UTF8.self)
        guard name.hasPrefix("AAPLBSDPC") else { return nil }
        let v = options(apple[...])
        guard let k = v[1]?.first.flatMap(Kind.init(rawValue:)), k != .failed else { return nil }
        let client = Array(b[12..<16])
        guard client != [0, 0, 0, 0] else { return nil }
        return Request(kind: k, xid: Array(b[4..<8]), client: client, hardware: Array(b[28..<44]), vendorClass: name,
                       replyPort: v[5].flatMap { $0.count == 2 ? UInt16($0[0]) << 8 | UInt16($0[1]) : nil } ?? 68,
                       server: v[3].flatMap { $0.count == 4 ? $0 : nil },
                       image: v[8].flatMap { $0.count == 4 ? $0.reduce(0) { $0 << 8 | UInt32($1) } : nil })
    }

    /// The answer, or nil when it is not for us.
    static func reply(to r: Request, server: [UInt8], name: String, file: String) -> Data? {
        if r.kind == .select, r.server != server || r.image != imageID { return nil }
        func be(_ v: UInt32) -> [UInt8] { [UInt8(v >> 24), UInt8(v >> 16 & 255), UInt8(v >> 8 & 255), UInt8(v & 255)] }
        var p = [UInt8](repeating: 0, count: 236)
        p[0] = 2; p[1] = 1; p[2] = 6
        p.replaceSubrange(4..<8, with: r.xid)
        p.replaceSubrange(12..<16, with: r.client)
        p.replaceSubrange(28..<44, with: r.hardware)
        func text(_ s: String, at: Int, room: Int) { p.replaceSubrange(at..<at + min(room - 1, s.utf8.count), with: s.utf8.prefix(room - 1)) }
        var apple: [UInt8]
        if r.kind == .list {
            let title = Array(name.utf8.prefix(60)), id = be(imageID)
            apple = [1, 1, Kind.list.rawValue, 4, 2, 0x80, 0, 7, 4] + id
            apple += [9, UInt8(5 + title.count)] + id + [UInt8(title.count)] + title
        } else {
            p.replaceSubrange(20..<24, with: server)
            text("mrs", at: 44, room: 64)
            text(file, at: 108, room: 128)
            apple = [1, 1, Kind.select.rawValue, 8, 4] + be(imageID)
        }
        p += cookie + [53, 1, 5, 54, 4] + server
        p += [60, 9] + Array("AAPLBSDPC".utf8)
        p += [43, UInt8(apple.count)] + apple + [255]
        if p.count < 300 { p += [UInt8](repeating: 0, count: 300 - p.count) }
        return Data(p)
    }
}
