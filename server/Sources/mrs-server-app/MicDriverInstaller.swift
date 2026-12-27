import Foundation
import MRSServerPayload

/// Puts the audio driver from the app's bundle in its place and restarts coreaudiod, as root: macOS
/// asks for the password itself.
enum MicDriverInstaller {
    /// What went wrong, or nil.
    static func install() async -> String? {
        guard let source = Bundle.main.url(forResource: MicDriver.bundleName, withExtension: nil) else {
            return "This build of the app has no driver in it."
        }
        let to = MicDriver.installedPath
        let script = """
            on run argv
                do shell script "rm -rf '\(to)' && cp -R " & quoted form of (item 1 of argv) & " '\(to)' && chown -R root:wheel '\(to)' && killall coreaudiod" with administrator privileges
            end run
            """
        return await Task.detached {
            let p = Process(), err = Pipe()
            p.executableURL = URL(fileURLWithPath: "/usr/bin/osascript")
            p.arguments = ["-e", script, source.path]
            p.standardError = err
            do { try p.run() } catch { return error.localizedDescription }
            let said = String(decoding: err.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            p.waitUntilExit()
            if p.terminationStatus == 0 { return nil }
            return said.contains("-128") ? "Not installed: cancelled." : "Not installed: \(said)"
        }.value
    }
}
