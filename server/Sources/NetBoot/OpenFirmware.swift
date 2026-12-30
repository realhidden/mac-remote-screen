import Foundation

/// What to type into the Open Firmware of a Mac that starts neither from USB nor by holding N. It
/// asks nobody for an address before it loads, so the line has one for it.
public enum OpenFirmware {
    /// The word that starts it, once the script is there.
    public static let word = "mrs-net"

    /// The first line, or nil while `client` is no address on this Mac's network.
    public static func command(client: String) -> String? {
        guard let ip = parse(client), let me = Address.local(for: ip), me != ip, isHost(ip) else { return nil }
        return "boot enet:\(Address(me, 0).text),\(NetBootFiles.script),\(Address(ip, 0).text)"
    }

    /// An address on this Mac's network that nobody has now: the router gives out the low ones first.
    public static func freeAddress() async -> String? {
        await Task.detached {
            let nets = Address.networks().filter { $0.address[0] != 127 && $0.address[0] != 169 }
            let used = Address.source(towards: [192, 0, 2, 1])      // where the way out is
            guard let net = nets.first(where: { $0.address == used }) ?? nets.first else { return nil }
            for last in stride(from: UInt8(250), through: 230, by: -1) {
                let ip = Array(net.address.prefix(3)) + [last], text = Address(ip, 0).text
                if command(client: text) != nil, !isTaken(text) { return text }
            }
            return nil
        }.value
    }

    static func parse(_ s: String) -> [UInt8]? {
        let p = s.trimmingCharacters(in: .whitespaces).split(separator: ".", omittingEmptySubsequences: false)
        let ip = p.compactMap { UInt8($0) }
        return p.count == 4 && ip.count == 4 ? ip : nil
    }

    /// Neither the network's own address nor everybody's.
    private static func isHost(_ ip: [UInt8]) -> Bool {
        guard let net = Address.networks().first(where: { $0.has(ip) }) else { return false }
        let part = (0..<4).map { ip[$0] & ~net.mask[$0] }
        return part != [0, 0, 0, 0] && part != net.mask.map { ~$0 }
    }

    /// Whether something has this address. What does not answer a ping still answers "who has it".
    private static func isTaken(_ ip: String) -> Bool {
        if run("/sbin/ping", "-c", "1", "-t", "1", ip).ok { return true }
        let arp = run("/usr/sbin/arp", "-n", ip).text
        return arp.contains(" at ") && !arp.contains("incomplete")
    }

    private static func run(_ tool: String, _ arguments: String...) -> (ok: Bool, text: String) {
        let p = Process(), out = Pipe()
        p.executableURL = URL(filePath: tool)
        p.arguments = arguments
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        guard (try? p.run()) != nil else { return (false, "") }
        let text = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        p.waitUntilExit()
        return (p.terminationStatus == 0, text)
    }
}
