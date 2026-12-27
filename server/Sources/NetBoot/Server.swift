import Foundation

/// Lets Macs with a network cable start without a stick: hold N, or pick the network volume behind
/// the Option key. Answers only Macs that ask for it, and only on this Mac's own networks.
///
/// Ports 67 (BSDP) and 69 (TFTP, for the loader) are where the firmware looks; macOS lets any
/// program have them. The loader gets the big files from 4969.
public final class NetBootServer: @unchecked Sendable {
    public enum Event: Sendable {
        case started(String)       // the Mac's model, or its address: it has the loader
        case loading(String)       // its address: it gets the system now
    }

    private let files: NetBootFiles
    private let name: String
    private let ports: (bsdp: UInt16, tftp: UInt16, blocks: UInt16)
    private let onEvent: @Sendable (Event) -> Void
    private let queue = DispatchQueue(label: "mrs.netboot")
    private var sources: [DispatchSourceRead] = []

    /// `name` is what the Option key's picker shows.
    public convenience init(files: NetBootFiles, name: String, onEvent: @escaping @Sendable (Event) -> Void) {
        self.init(files: files, name: name, ports: (67, 69, 4969), onEvent: onEvent)
    }

    init(files: NetBootFiles, name: String, ports: (bsdp: UInt16, tftp: UInt16, blocks: UInt16), onEvent: @escaping @Sendable (Event) -> Void) {
        self.files = files
        self.name = name
        self.ports = ports
        self.onEvent = onEvent
    }

    deinit { stop() }

    /// Throws when a port is taken: Internet Sharing uses 67 as well.
    public func start() throws {
        stop()
        do {
            try listen(ports.bsdp) { [unowned self] in bsdp($0, $1, $2) }
            try listen(ports.tftp) { [unowned self] in tftp($1, $2) }
            try listen(ports.blocks) { [unowned self] in block($0, $1, $2) }
        } catch {
            stop()
            throw error
        }
    }

    public func stop() {
        for s in sources { s.cancel() }
        sources = []
    }

    // MARK: the three services

    private func bsdp(_ fd: Int32, _ d: Data, _ from: Address) {
        guard let r = BSDP.parse(d), r.isIntel, let me = Address.local(for: r.client),
              let out = BSDP.reply(to: r, server: me, name: name, file: "netboot.efi") else { return }
        Address(r.client, r.replyPort).send(out, fd)
    }

    private func tftp(_ d: Data, _ from: Address) {
        guard let me = Address.local(for: from.ip),
              var t = TFTPTransfer(request: d, data: files.loader(server: me, client: from.ip)) else { return }
        let onEvent = onEvent
        onEvent(.started(from.text))
        // A transfer has a port of its own, and waits for each block to be acknowledged.
        Thread.detachNewThread {
            guard let fd = try? Self.socket(0) else { return }
            defer { close(fd) }
            var wait = timeval(tv_sec: 1, tv_usec: 0)
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &wait, socklen_t(MemoryLayout<timeval>.size))
            var tries = 0
            while let p = t.packet, tries < 10 {
                from.send(p, fd)
                hearing: while true {
                    guard let (d, who) = Address.receive(fd) else { tries += 1; break }
                    guard who == from else { continue }
                    switch t.hear(d) {
                    case .go: tries = 0; break hearing
                    case .ignore: continue       // a doubled acknowledgement must not double the rest
                    case .stop: return
                    }
                }
            }
        }
    }

    private func block(_ fd: Int32, _ d: Data, _ from: Address) {
        guard Address.local(for: from.ip) != nil else { return }
        let out = files.answer(d)
        if d.count > 8, d[4..<8].elementsEqual([0, 0, 0, 0]) { onEvent(.loading(from.text)) }
        for p in out { from.send(p, fd) }
    }

    // MARK: sockets

    private func listen(_ port: UInt16, _ handle: @escaping (Int32, Data, Address) -> Void) throws {
        let fd = try Self.socket(port)
        _ = fcntl(fd, F_SETFL, O_NONBLOCK)
        let s = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        s.setEventHandler { while let (d, from) = Address.receive(fd) { handle(fd, d, from) } }
        s.setCancelHandler { close(fd) }
        s.resume()
        sources.append(s)
    }

    private static func socket(_ port: UInt16) throws -> Int32 {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        var room: Int32 = 1 << 20
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &room, 4)
        var a = Address([0, 0, 0, 0], port).raw
        let ok = withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.bind(fd, $0, 16) } }
        guard fd >= 0, ok == 0 else {
            let why = errno
            if fd >= 0 { close(fd) }
            throw NetBootError(port: port, taken: why == EADDRINUSE)
        }
        return fd
    }
}

public struct NetBootError: LocalizedError {
    let port: UInt16, taken: Bool
    public var errorDescription: String? {
        taken ? "Another program on this Mac answers starting Macs already (port \(port)). Turn off Internet Sharing, and try again."
            : "macOS did not allow it (port \(port))."
    }
}

struct Address: Equatable {
    let ip: [UInt8], port: UInt16
    init(_ ip: [UInt8], _ port: UInt16) { self.ip = ip; self.port = port }

    var text: String { ip.map(String.init).joined(separator: ".") }

    var raw: sockaddr_in {
        var a = sockaddr_in()
        a.sin_len = 16
        a.sin_family = sa_family_t(AF_INET)
        a.sin_port = port.bigEndian
        withUnsafeMutableBytes(of: &a.sin_addr) { $0.copyBytes(from: ip) }
        return a
    }

    func send(_ d: Data, _ fd: Int32) {
        var a = raw
        _ = d.withUnsafeBytes { b in
            withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { sendto(fd, b.baseAddress, b.count, 0, $0, 16) } }
        }
    }

    static func receive(_ fd: Int32) -> (Data, Address)? {
        var b = [UInt8](repeating: 0, count: 2048), a = sockaddr_in(), n = socklen_t(16)
        let got = withUnsafeMutablePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { recvfrom(fd, &b, b.count, 0, $0, &n) } }
        guard got >= 0 else { return nil }
        return (Data(b.prefix(got)), Address(withUnsafeBytes(of: a.sin_addr) { Array($0) }, UInt16(bigEndian: a.sin_port)))
    }

    /// This Mac's address on the network that `ip` is on, or nil when it is on none of them.
    static func local(for ip: [UInt8]) -> [UInt8]? {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return nil }
        defer { freeifaddrs(list) }
        func bytes(_ p: UnsafeMutablePointer<sockaddr>) -> [UInt8] {
            p.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { withUnsafeBytes(of: $0.pointee.sin_addr) { Array($0) } }
        }
        for i in sequence(first: list, next: { $0?.pointee.ifa_next }) {
            guard let i = i?.pointee, let a = i.ifa_addr, let m = i.ifa_netmask, a.pointee.sa_family == sa_family_t(AF_INET),
                  i.ifa_flags & UInt32(IFF_POINTOPOINT) == 0 else { continue }
            let mine = bytes(a), mask = bytes(m)
            if (0..<4).allSatisfy({ mine[$0] & mask[$0] == ip[$0] & mask[$0] }) { return mine }
        }
        return nil
    }
}
