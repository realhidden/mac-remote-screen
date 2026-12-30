import AppKit
import Combine
import NetBoot
import SwiftUI

/// Runs for as long as the app does, once turned on.
@MainActor
final class NetBootModel: ObservableObject {
    static let shared = NetBootModel()
    static let name = "MacRemoteScreen (Network)"
    /// The kernels and systems in the app's bundle (build-app.sh).
    static let files = Bundle.main.url(forResource: "netboot", withExtension: nil).flatMap { try? NetBootFiles(folder: $0) }
    private static let key = "netBoot"

    struct Line: Identifiable {
        let id: Int
        var at = Date()
        let who: String
        var text: String
        var progress: String?      // the file it counts
    }

    @Published var on = UserDefaults.standard.bool(forKey: key) {
        didSet {
            guard on != oldValue else { return }
            UserDefaults.standard.set(on, forKey: Self.key)
            apply()
        }
    }
    /// What an iMac G3 calls itself while it loads: its line in Open Firmware says so.
    @Published var clientAddress = UserDefaults.standard.string(forKey: "netBootClient") ?? "" {
        didSet { UserDefaults.standard.set(clientAddress, forKey: "netBootClient") }
    }
    @Published private(set) var problem: String?
    @Published private(set) var log: [Line] = []
    private var server: NetBootServer?
    private var preparing: Task<Void, Never>?
    private var lines = 0
    private var watching: AnyCancellable?
    private var lastLoad = Date.distantPast

    private init() {
        SetupModel.shared.onChange = { [weak self] in self?.prepare() }
        apply()
    }

    /// Says so in the log when a Mac that started from here shows up as a screen.
    func watch(_ manager: SessionManager) {
        watching = manager.$foundDisplays.scan(([], [])) { ($0.1, $1) }.sink { [weak self] (was: [DiscoveredDisplay], now: [DiscoveredDisplay]) in
            guard let self, Date().timeIntervalSince(lastLoad) < 300 else { return }
            for d in now where !was.contains(where: { $0.name == d.name && $0.host == d.host }) {
                add(d.host, "A screen is up: \(d.name)\(d.model.isEmpty ? "" : ", \(d.model)")")
            }
        }
    }

    /// Finds one when there is none, or when this Mac has moved to another network.
    func suggestAddress() async {
        guard Self.files?.hasOpenFirmware == true, OpenFirmware.command(client: clientAddress) == nil else { return }
        let before = clientAddress
        if let free = await OpenFirmware.freeAddress(), clientAddress == before { clientAddress = free }
    }

    // MARK: what they get

    /// Gets the settings ready to be sent, as they are on the page now.
    private func prepare() {
        guard on, SetupModel.shared.problem == nil else { return }
        let wanted = SetupModel.shared.wanted
        preparing?.cancel()
        preparing = Task {
            do {
                let data = try await wanted.setup { what in Task { @MainActor in self.count(up: "this Mac", "settings", what) } }.encoded()
                if Task.isCancelled { return }
                server?.use(setup: data)
                let what = [wanted.wifi.map { "WiFi “\($0.name)”" }, wanted.key.isEmpty ? nil : "ssh key", wanted.firmware ? "firmware" : nil].compactMap { $0 }
                note("this Mac", "Gives them: \(what.isEmpty ? "nothing extra" : what.joined(separator: ", ")) (\(data.count / 1024) KB)")
            } catch {
                if !Task.isCancelled { note("this Mac", "Settings: \(error.localizedDescription)") }
            }
        }
    }

    // MARK: the server

    private func apply() {
        if server != nil, !on { add("this Mac", "Off") }
        server?.stop()
        server = nil
        problem = nil
        guard on, let files = Self.files else { return }
        let s = NetBootServer(files: files, name: Self.name) { event in
            Task { @MainActor in NetBootModel.shared.heard(event) }
        }
        do {
            try s.start()
            server = s
            add("this Mac", "On: waiting for Macs that look for a system")
            prepare()
        } catch {
            problem = error.localizedDescription
            add("this Mac", error.localizedDescription)
        }
    }

    private func heard(_ event: NetBootServer.Event) {
        switch event {
        case .note(let who, let text):
            lastLoad = .now
            note(who, text)
        case .progress(let who, let file, let part):
            count(up: who, file, "\(file): \(Int(part * 100)) %")
        }
    }

    /// The line that counted up for it has done its work.
    private func note(_ who: String, _ text: String) {
        log.removeAll { $0.who == who && $0.progress != nil }
        add(who, text)
    }

    /// One line that changes.
    private func count(up who: String, _ what: String, _ text: String) {
        if let i = log.lastIndex(where: { $0.who == who && $0.progress == what }) {
            if log[i].text != text { log[i].text = text }
        } else {
            add(who, text, progress: what)
        }
    }

    private func add(_ who: String, _ text: String, progress: String? = nil) {
        lines += 1
        log.append(Line(id: lines, who: who, text: text, progress: progress))
        if log.count > 300 { log.removeFirst(log.count - 300) }
        if progress == nil { print("[netboot] \(who): \(text)") }
    }

    func copyLog() {
        let f = DateFormatter()
        f.dateFormat = "yyyy-MM-dd HH:mm:ss"
        let text = log.map { "\(f.string(from: $0.at))  \($0.who)  \($0.text)" }.joined(separator: "\n")
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}
