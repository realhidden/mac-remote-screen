import Foundation

/// Lets Macs with a network cable start without a stick: hold N, or pick the network volume behind
/// the Option key. Answers only Macs that ask for it, and only on this Mac's own networks.
/// An iMac G3 gets its loader and kernel here too, for a line typed into its Open Firmware; it
/// cannot start from USB, but goes on from the stick.
///
/// Ports 67 (BSDP) and 69 (TFTP, for the loader) are where the firmware looks; macOS lets any
/// program have them. The loader gets the big files from 4969.
public final class NetBootServer: @unchecked Sendable {
    public enum Event: Sendable {
        /// Something happened to the Mac at this address.
        case note(String, String)
        /// How much of a file it has. Comes often.
        case progress(String, file: String, part: Double)
    }

    private var files: NetBootFiles     // on `queue`
    private let name: String
    private let at: [UInt8]       // tests: 127.0.0.1, next to an app that serves the network
    private let ports: (bsdp: UInt16, tftp: UInt16, blocks: UInt16)
    private let onEvent: @Sendable (Event) -> Void
    private let queue = DispatchQueue(label: "mrs.netboot")
    private var sources: [DispatchSourceRead] = []
    /// What each Mac is at, on `queue`: the file, how far, since when, blocks asked for twice.
    private var clients: [[UInt8]: (file: String, reached: Int, since: Date, again: Int, last: Date, quiet: Bool)] = [:]
    /// App Nap would answer late.
    private var awake: NSObjectProtocol?
    /// Who got the loader or some of the system, and when. Only they get the settings, soon after.
    var loaded: [[UInt8]: Date] = [:]

    /// `name` is what the Option key's picker shows.
    public convenience init(files: NetBootFiles, name: String, onEvent: @escaping @Sendable (Event) -> Void) {
        self.init(files: files, name: name, ports: (67, 69, 4969), onEvent: onEvent)
    }

    init(files: NetBootFiles, name: String, ports: (bsdp: UInt16, tftp: UInt16, blocks: UInt16), at: [UInt8] = [0, 0, 0, 0],
         onEvent: @escaping @Sendable (Event) -> Void) {
        self.at = at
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
            try listen(ports.tftp) { [unowned self] in tftp($0, $1, $2) }
            try listen(ports.blocks) { [unowned self] in block($0, $1, $2) }
        } catch {
            stop()
            throw error
        }
        awake = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: "Other Macs start from here")
    }

    /// For the Macs that start from now on.
    public func use(setup: Data?) { queue.async { self.files.setup = setup } }

    public func stop() {
        for s in sources { s.cancel() }
        sources = []
        awake.map(ProcessInfo.processInfo.endActivity)
        awake = nil
    }

    // MARK: the three services

    private func bsdp(_ fd: Int32, _ d: Data, _ from: Address) {
        guard let r = BSDP.parse(d) else { return }
        let who = Address(r.client, r.replyPort).text, model = r.vendorClass.split(separator: "/").last.map(String.init) ?? "a Mac"
        guard r.isIntel else { return onEvent(.note(who, "\(model) looks for a system, but only Intel Macs find it this way. For an iMac G3, type the lines in Settings")) }
        guard let me = Address.local(for: r.client) else { return onEvent(.note(who, "\(model) looks for a system, but is on another network")) }
        guard let out = BSDP.reply(to: r, server: me, name: name, file: "netboot.efi") else {
            return onEvent(.note(who, "\(model) chose another server"))
        }
        onEvent(.note(who, r.kind == .list ? "\(model) looks for a system to start: offered" : "\(model) chose this one"))
        Address(r.client, r.replyPort).send(out, fd)
    }

    private func tftp(_ fd: Int32, _ d: Data, _ from: Address) {
        guard let me = Address.local(for: from.ip) else { return }
        switch files.named(d, server: me, client: from.ip) {
        case .typed(let name, let data):
            guard let t = TFTPTransfer(plain: data, request: d) else { return }
            send(t, name, to: from, then: name == NetBootFiles.script ? ". Type mrs-net there now" : "")
        case .missing(let name):
            onEvent(.note(from.text, "Asked for \(name), which is not here"))
            from.send(Data([0, 5, 0, 1]) + Data("Not found".utf8) + [0], fd)
        case .other:
            guard let t = TFTPTransfer(request: d, data: files.loader(server: me, client: from.ip)) else { return }
            loaded[from.ip] = Date()
            send(t, "the loader", to: from)
        }
    }

    private func send(_ transfer: TFTPTransfer, _ what: String, to from: Address, then: String = "") {
        var t = transfer
        let onEvent = onEvent
        onEvent(.note(from.text, "Gets \(what) (\(t.data.count / 1024) KB)"))
        // A transfer has a port of its own, and waits for each block to be acknowledged.
        Thread.detachNewThread {
            guard let fd = try? Self.socket(0) else { return }
            defer { close(fd) }
            var wait = timeval(tv_sec: 1, tv_usec: 0)
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &wait, socklen_t(MemoryLayout<timeval>.size))
            var tries = 0, told = 0.0
            while let p = t.packet, tries < 10 {
                from.send(p, fd)
                hearing: while true {
                    guard let (d, who) = Address.receive(fd) else { tries += 1; break }
                    guard who == from else { continue }
                    switch t.hear(d) {
                    case .go:
                        tries = 0
                        if t.part >= told + 0.02 { told = t.part; onEvent(.progress(from.text, file: what, part: told)) }
                        break hearing
                    case .ignore: continue       // a doubled acknowledgement must not double the rest
                    case .stop: return      // it only asked for the size, or gave up; it asks again
                    }
                }
            }
            onEvent(.note(from.text, t.packet == nil ? "Has \(what)\(then)" : "Stopped answering during \(what)"))
        }
    }

    private func block(_ fd: Int32, _ d: Data, _ from: Address) {
        guard Address.local(for: from.ip) != nil, let r = NetBootFiles.Request(d) else { return }
        if r.name == NetBootFiles.setupName, files.setup != nil, Date().timeIntervalSince(loaded[from.ip] ?? .distantPast) > 600 {
            onEvent(.note(from.text, "Asked for the settings without starting from here: refused"))
            var none = files
            none.setup = nil
            return none.answer(r).forEach { from.send($0, fd) }     // so that it goes on without
        }
        for p in files.answer(r) { from.send(p, fd) }
        follow(r, from)
    }

    private func follow(_ r: NetBootFiles.Request, _ from: Address) {
        guard let size = files.blocks[r.name]?.count else {
            if r.name == NetBootFiles.setupName {
                onEvent(.note(from.text, "Starts without settings: there are none here"))
            } else {
                onEvent(.note(from.text, "Asked for \(r.name), which is not here"))
            }
            return
        }
        if r.name != NetBootFiles.setupName { loaded[from.ip] = Date() }       // it still starts from here, perhaps after the app was restarted
        let blocks = (size + 1023) / 1024
        var c = clients[from.ip] ?? ("", 0, Date(), 0, Date(), false)
        if c.file != r.name || r.first == 0 && c.reached >= blocks {
            c = (r.name, 0, Date(), 0, Date(), false)
            onEvent(.note(from.text, "\(r.first == 0 ? "Loads" : "Goes on with") \(r.name) (\(size < 1 << 20 ? "\(size / 1024) KB" : String(format: "%.1f MB", Double(size) / 1048576)))"))
        }
        let wasQuiet = c.quiet
        if wasQuiet { onEvent(.note(from.text, "Is back, goes on with \(r.name) at \(r.first * 100 / blocks) %")) }
        c.last = Date()
        c.quiet = false
        if r.first < c.reached { c.again += c.reached - r.first }
        let done = c.reached >= blocks, new = r.first == 0 && c.reached == 0 || wasQuiet
        c.reached = max(c.reached, min(blocks, r.first + r.count))
        clients[from.ip] = c
        if new { watch(from.ip) }
        if c.reached < blocks {
            onEvent(.progress(from.text, file: r.name, part: Double(c.reached) / Double(blocks)))
        } else if !done {
            let s = max(Date().timeIntervalSince(c.since), 0.001)
            onEvent(.note(from.text, "Has \(r.name): " + String(format: "%.1f s, %.1f MB/s", s, Double(size) / 1048576 / s)
                + (c.again > 0 ? ", \(c.again) of \(blocks) blocks sent again" : "")))
        }
    }

    /// Says when a Mac stops asking in the middle of a file.
    private func watch(_ ip: [UInt8]) {
        queue.asyncAfter(deadline: .now() + 5) { [weak self] in
            guard let self, var c = clients[ip], let size = files.blocks[c.file]?.count, c.reached < (size + 1023) / 1024 else { return }
            if c.quiet { return }
            if Date().timeIntervalSince(c.last) >= 5 {
                c.quiet = true
                clients[ip] = c
                onEvent(.note(Address(ip, 0).text, "Went quiet at \(c.reached * 102400 / size) % of \(c.file). It tries again by itself."))
            } else {
                watch(ip)
            }
        }
    }

    // MARK: sockets

    private func listen(_ port: UInt16, _ handle: @escaping (Int32, Data, Address) -> Void) throws {
        let fd = try Self.socket(port, at)
        _ = fcntl(fd, F_SETFL, O_NONBLOCK)
        let s = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        s.setEventHandler { while let (d, from) = Address.receive(fd) { handle(fd, d, from) } }
        s.setCancelHandler { close(fd) }
        s.resume()
        sources.append(s)
    }

    private static func socket(_ port: UInt16, _ at: [UInt8] = [0, 0, 0, 0]) throws -> Int32 {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        var room: Int32 = 1 << 20
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &room, 4)
        if at != [0, 0, 0, 0] {
            var yes: Int32 = 1
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, 4)
        }
        var a = Address(at, port).raw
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
        taken ? "Another program on this Mac answers starting Macs already (port \(port)). \(port == 69 ? "Quit the other TFTP server" : "Turn off Internet Sharing"), and try again."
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

    /// This Mac's address on the network that `ip` is on, or nil when it is on none of them. With a
    /// cable and WiFi in the same network, the one that its answers come from.
    static func local(for ip: [UInt8]) -> [UInt8]? {
        let mine = networks().filter { $0.has(ip) }.map(\.address)
        guard mine.count > 1, let used = source(towards: ip), mine.contains(used) else { return mine.first }
        return used
    }

    struct Network {
        let address: [UInt8], mask: [UInt8]
        func has(_ ip: [UInt8]) -> Bool { (0..<4).allSatisfy { address[$0] & mask[$0] == ip[$0] & mask[$0] } }
    }

    static func networks() -> [Network] {
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return [] }
        defer { freeifaddrs(list) }
        func bytes(_ p: UnsafeMutablePointer<sockaddr>) -> [UInt8] {
            p.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { withUnsafeBytes(of: $0.pointee.sin_addr) { Array($0) } }
        }
        var out: [Network] = []
        for i in sequence(first: list, next: { $0?.pointee.ifa_next }) {
            guard let i = i?.pointee, let a = i.ifa_addr, let m = i.ifa_netmask, a.pointee.sa_family == sa_family_t(AF_INET),
                  i.ifa_flags & UInt32(IFF_POINTOPOINT) == 0 else { continue }
            out.append(Network(address: bytes(a), mask: bytes(m)))
        }
        return out
    }

    /// The address that packets to `ip` leave from. Sends nothing.
    static func source(towards ip: [UInt8]) -> [UInt8]? {
        let fd = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var a = Address(ip, 9).raw, n = socklen_t(16)
        let ok = withUnsafeMutablePointer(to: &a) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, 16) == 0 && getsockname(fd, $0, &n) == 0 }
        }
        return ok ? withUnsafeBytes(of: a.sin_addr) { Array($0) } : nil
    }
}
