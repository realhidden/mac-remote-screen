import Foundation

/// Addresses configured on this machine, used to recognise our own Bonjour
/// registrations.
enum LocalNetwork {
    private(set) static var cachedIPv4: Set<String>?

    static func localIPv4Addresses() -> Set<String> {
        if let cachedIPv4 { return cachedIPv4 }
        var found = Set<String>()
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        if getifaddrs(&ifaddr) == 0, let first = ifaddr {
            defer { freeifaddrs(ifaddr) }
            var ptr: UnsafeMutablePointer<ifaddrs>? = first
            while let current = ptr {
                if let sa = current.pointee.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET) {
                    var sin = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
                    var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
                    if inet_ntop(AF_INET, &sin.sin_addr, &buf, socklen_t(INET_ADDRSTRLEN)) != nil {
                        found.insert(String(cString: buf))
                    }
                }
                ptr = current.pointee.ifa_next
            }
        }
        cachedIPv4 = found
        return found
    }
}

/// One display discovered via Bonjour (`_macremote-display._tcp`).
/// Resolution comes from the display itself (TXT `res=WxH`) — we always
/// stream native resolution.
struct DiscoveredDisplay: Identifiable, Equatable {
    let id: String          // stable key: name + host + port
    let name: String        // advertised service name
    let host: String
    let port: UInt16
    let width: Int          // from TXT res=, 0 when unknown
    let height: Int
    var model: String = ""  // from TXT model=, e.g. "MacBookAir6,2"
    var slow = false        // from TXT slow=1: wants a stream that is easy to decode

    var displayName: String { name }

    var resolutionLabel: String {
        width > 0 ? "\(width)×\(height)" : "resolution unknown"
    }
}

/// Browses the local network for remote displays advertising
/// `_macremote-display._tcp` (role flip: displays advertise, this app
/// connects).
///
/// A deliberately different service type from the one this app advertises
/// while broadcasting (`_macremote._tcp`). Reusing it would make an appliance
/// browsing for servers find *itself* and try to connect to its own address.
/// Uses NetServiceBrowser because it exposes TXT records (NWBrowser does not).
final class DisplayBrowser: NSObject, ObservableObject, NetServiceBrowserDelegate, NetServiceDelegate {
    @Published var displays: [DiscoveredDisplay] = []

    private let browser = NetServiceBrowser()
    private var pending: [NetService] = []

    override init() {
        super.init()
        browser.includesPeerToPeer = true
        browser.delegate = self
    }

    func start() {
        pending = []
        browser.searchForServices(ofType: "_macremote-display._tcp.", inDomain: "local.")
    }

    func stop() {
        browser.stop()
        pending = []
        DispatchQueue.main.async { self.displays = [] }
    }

    // MARK: NetServiceBrowserDelegate

    func netServiceBrowser(_ browser: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        service.delegate = self
        // Bonjour reports a service again (per interface, on every re-announce) as a new
        // NetService object; keep one per name/type/domain rather than piling them up.
        pending.removeAll { Self.same($0, service) }
        pending.append(service)
        service.resolve(withTimeout: 5)
    }

    func netServiceBrowser(_ browser: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        // Matched by name, not identity: the object handed to didRemove is often a new one,
        // so an identity match left the old copy behind and a screen that went away (lid
        // closed, powered off) stayed listed, and its session and virtual display stayed up.
        pending.removeAll { Self.same($0, service) }
        rebuild()
    }

    private static func same(_ a: NetService, _ b: NetService) -> Bool {
        a.name == b.name && a.type == b.type && a.domain == b.domain
    }

    func netServiceBrowserDidStopSearch(_ browser: NetServiceBrowser) {}

    func netServiceBrowser(_ browser: NetServiceBrowser, didNotSearch errorDict: [String: NSNumber]) {
        print("[browser] search failed: \(errorDict)")
    }

    // MARK: NetServiceDelegate

    func netServiceDidResolveAddress(_ service: NetService) {
        rebuild()
    }

    func netService(_ sender: NetService, didNotResolve errorDict: [String: NSNumber]) {
        pending.removeAll { $0 === sender }
        rebuild()
    }

    // MARK: parsing

    private func rebuild() {
        var items: [DiscoveredDisplay] = []
        for service in pending where service.hostName != nil {
            // This app also *advertises* `_macremote._tcp` when broadcasting, and
            // a browser routinely sees its own registration. Offering this Mac
            // as a remote display to connect to would be nonsense, so drop
            // services that resolve to this host.
            let txt = Self.parseTXT(service.txtRecordData())
            if isSelf(service: service, advertisedHost: txt.host) {
                continue
            }
            // NetService hands back a fully-qualified name with a trailing dot
            // ("appliance.local."). NWEndpoint.Host does not want it, and
            // carrying it through verbatim shows up as a resolution failure far
            // away from here. This line used to be a no-op replacement
            // (replacing "." with "."), which is why it survived review.
            // The appliance says which address to dial in TXT `host=`: every appliance's mDNS
            // host name is the same ("mrs.local"), which would make two of them one machine.
            let host = txt.host ?? (service.hostName ?? "")
                .replacingOccurrences(of: "\\.$", with: "", options: .regularExpression)
            let port = UInt16(max(0, service.port))
            let name = service.name
            let id = "\(name)|\(host)|\(service.port)"
            // Refuse to offer a display we would only create a nonsense monitor
            // for. Better to leave the machine out of the list than to add a
            // 160x120 monitor the user then has to clean up by hand.
            guard Self.isPlausibleResolution(txt.width, txt.height) else {
                print("[browser] ignoring \(name) at \(service.hostName ?? "?"):\(service.port) "
                      + "advertising \(txt.width)x\(txt.height), which is not a real display")
                continue
            }
            // Bonjour reports one service once per interface it is seen on (Wi-Fi,
            // Ethernet, AWDL) and again on every re-announce, each as its own NetService.
            // They all resolve to the same id; list it once.
            if items.contains(where: { $0.id == id }) { continue }
            items.append(DiscoveredDisplay(
                id: id,
                name: name,
                host: host,
                port: port,
                width: txt.width,
                height: txt.height,
                model: txt.model,
                slow: txt.slow
            ))
        }
        DispatchQueue.main.async {
            self.displays = items.sorted { $0.name < $1.name }
        }
    }

    /// Is this service our own?
    ///
    /// The TXT `host` check is kept but is not what does the work: mrsd only
    /// advertises `res`, `fps` and `kind`, so that key is never present. What
    /// actually mattered was comparing the Bonjour name against *both* of this
    /// machine's names. `ProcessInfo.processInfo.hostName` is the computer name,
    /// and on this Mac that is "R2D2" while Bonjour advertises the local host
    /// name "R2D2-2" - so the app never recognised itself, offered to connect to
    /// a display that was itself, and created a virtual display for it.
    private func isSelf(service: NetService, advertisedHost: String?) -> Bool {
        let local = LocalNetwork.localIPv4Addresses()
        if let advertisedHost, local.contains(advertisedHost) { return true }
        // Fall back to names, but check both of this machine's names, since
        // ComputerName and LocalHostName are routinely different.
        guard let hostName = service.hostName else { return false }
        let shortName = hostName.split(separator: ".").first.map(String.init) ?? hostName
        let mine = [
            ProcessInfo.processInfo.hostName,
            Host.current().localizedName ?? "",
            Self.scutilLocalHostName(),
        ]
        return mine.contains { !$0.isEmpty && shortName.caseInsensitiveCompare($0) == .orderedSame }
    }

    /// `LocalHostName`, which is what Bonjour actually advertises. Read from
    /// scutil rather than assumed, because it is a separate setting from the
    /// computer name.
    private static func scutilLocalHostName() -> String {
        (try? runScutil(["--get", "LocalHostName"]))?
            .trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    private static func runScutil(_ args: [String]) throws -> String {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/sbin/scutil")
        p.arguments = args
        let pipe = Pipe()
        p.standardOutput = pipe
        try p.run()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return String(data: data, encoding: .utf8) ?? ""
    }

    /// Smallest display worth creating.
    ///
    /// A client advertising a resolution this small is broken or stale, not a
    /// real panel. Accepting it produced a 160x120 monitor in Displays settings
    /// for a machine that did not exist, which is how three of them accumulated.
    static let minimumDisplayEdge = 320

    /// True when an advertised resolution is plausible for a real display.
    ///
    /// A stale or broken client advertises whatever it was started with, and
    /// that value is used verbatim to size a virtual display. Observed here: an
    /// orphaned advertiser claiming 160x120, which produced a 160x120 monitor
    /// in Displays settings for a machine that did not exist. Anything under
    /// `minimumDisplayEdge` on either axis is not a panel, it is a bad default
    /// that leaked onto the wire.
    static func isPlausibleResolution(_ width: Int, _ height: Int) -> Bool {
        width >= minimumDisplayEdge && height >= minimumDisplayEdge
            && width <= 16384 && height <= 16384
    }

    private static func parseTXT(_ data: Data?) -> (width: Int, height: Int, host: String?, model: String, slow: Bool) {
        guard let data else { return (0, 0, nil, "", false) }
        let record = NetService.dictionary(fromTXTRecord: data)
        var width = 0
        var height = 0
        if let resData = record["res"], let res = String(data: resData, encoding: .utf8) {
            let parts = res.split(separator: "x")
            if parts.count == 2 { width = Int(parts[0]) ?? 0; height = Int(parts[1]) ?? 0 }
        }
        var host: String?
        if let hostData = record["host"] { host = String(data: hostData, encoding: .utf8) }
        let model = record["model"].flatMap { String(data: $0, encoding: .utf8) } ?? ""
        return (width, height, host, model, record["slow"] == Data("1".utf8))
    }
}
