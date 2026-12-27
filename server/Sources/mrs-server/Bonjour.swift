import Foundation

/// Advertises the server via Bonjour using `dns-sd -R` (available on all macOS).
/// Runs as a background process; call `stop()` to deregister.
final class BonjourAdvertiser {
    private var process: Process?

    func start(host: String, port: UInt16, res: String, fps: UInt, codec: String) {
        let name = "MacRemoteScreen"
        let type = "_macremote._tcp"
        let domain = "local"

        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/dns-sd")
        p.arguments = [
            "-R", name, type, domain, String(port),
            "host=\(host)",
            "port=\(port)",
            "res=\(res)",
            "fps=\(fps)",
            "kind=screen",
            "codec=\(codec)",
        ]
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice

        do {
            try p.run()
            process = p
            print("[bonjour] registered \(name).\(type).local (pid \(p.processIdentifier))")
        } catch {
            print("[bonjour] failed to start dns-sd: \(error)")
        }
    }

    func stop() {
        if let p = process, p.isRunning {
            p.terminate()
        }
        process = nil
    }
}
