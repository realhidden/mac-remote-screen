import Combine
import MRSServerPayload
import Foundation
import Network

/// Owns the display browser and all active sessions. Published state drives
/// the menu bar UI.
@MainActor
final class SessionManager: ObservableObject {
    /// Screens found by Bonjour plus the ones added by address. This is the menu's list.
    @Published var foundDisplays: [DiscoveredDisplay] = []
    @Published var sessions: [DisplaySession] = []
    @Published var browserActive = false
    @Published var lastError: String?

    let browser = DisplayBrowser()

    /// Per-screen preferences and the screens added by address.
    let store = DeviceStore()
    private var browsed: [DiscoveredDisplay] = []

    /// Screens that were on when they went away (an appliance closing its lid withdraws its
    /// advert): turned back on when they reappear, whatever "turn on automatically" says.
    private var resumeNames = Set<String>()

    var refreshRate: Double {
        let v = UserDefaults.standard.integer(forKey: "mrs.server.refreshRate")
        return Double(v == 0 ? 60 : v)
    }

    /// IDs seen in the last browse pass, so we can tell a genuine disconnect
    /// from a display that simply has not been found yet.
    private var knownDisplayIDs: Set<String> = []

    init() {
        browser.$displays
            .receive(on: RunLoop.main)
            .sink { [weak self] found in
                self?.browsed = found
                self?.rebuildList()
            }
            .store(in: &cancellables)
        store.$manual
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in self?.rebuildList() }
            .store(in: &cancellables)

        // A machine that powers off or walks out of range stops advertising,
        // and its session has to come down with it. Without this the TCP
        // connection just sits there and the virtual display stays up forever.
        $foundDisplays
            .receive(on: RunLoop.main)
            .sink { [weak self] displays in
                self?.browsePassCompleted(with: displays)
            }
            .store(in: &cancellables)

        // Quitting is the one place removing a display is safe: the process is
        // going away, so a display macOS refuses to remove costs nothing.
        // Synchronous: a `.receive(on: RunLoop.main)` hop defers this past
        // `exit()`, which AppKit calls as soon as applicationWillTerminate
        // returns.
        NotificationCenter.default.publisher(for: .mrsWillTerminate)
            .sink { [weak self] _ in
                MainActor.assumeIsolated { self?.shutdown() }
            }
            .store(in: &cancellables)

        // Start browsing at launch rather than when the menu is first opened.
        //
        // The menu has always had a row saying whether a search is running, and
        // it read "Not searching" until somebody happened to click the status
        // item - which is not a state a menu bar app should be in. A menu bar
        // agent has no other window, so "at launch" is the only moment that
        // makes the row true. `startBrowsing` is guarded, so the menu's
        // onAppear call is a cheap no-op backstop.
        Task { @MainActor in
            startBrowsing()
            // `--connect HOST:PORT[:WxH]`: add a screen by address and turn it on at launch.
            // For tests and for networks where Bonjour does not reach.
            let args = CommandLine.arguments
            // `--on NAME`: turn that screen on when it appears, as after an update of this app.
            for (flag, name) in zip(args, args.dropFirst()) where flag == "--on" { resumeNames.insert(name) }
            if let i = args.firstIndex(of: "--connect"), i + 1 < args.count {
                let parts = args[i + 1].split(separator: ":").map(String.init)
                if parts.count >= 2, let port = UInt16(parts[1]) {
                    var w = 1366, h = 768
                    if parts.count >= 3 {
                        let wh = parts[2].split(separator: "x").compactMap { Int($0) }
                        if wh.count == 2 { (w, h) = (wh[0], wh[1]) }
                    }
                    addManual(host: parts[0], port: port, width: w, height: h)
                }
            }
        }
    }

    private func rebuildList() {
        let manualDisplays = store.manual.map {
            DiscoveredDisplay(id: $0.id, name: "\($0.host):\($0.port)", host: $0.host, port: $0.port,
                              width: $0.width, height: $0.height)
        }
        // A screen added by address that also advertises itself is one screen.
        let addresses = Set(browsed.map { "\($0.host):\($0.port)" })
        foundDisplays = (browsed + manualDisplays.filter { !addresses.contains("\($0.host):\($0.port)") })
            .sorted { $0.name < $1.name }
    }

    private func browsePassCompleted(with displays: [DiscoveredDisplay]) {
        let current = Set(displays.map(\.id))
        let appeared = current.subtracting(knownDisplayIDs)
        displaysVanished(now: current)

        // Off unless asked: only a screen whose own settings say "turn on automatically" is
        // connected without a click.
        for display in displays where appeared.contains(display.id) {
            let resume = resumeNames.remove(display.name) != nil
            guard resume || store.settings(for: display.name).autoOn else { continue }
            retries[display.id] = 0
            print("[manager] turning on \(display.displayName) \(resume ? "again (it was on before it went away)" : "automatically")")
            connect(to: display)
        }
    }

    private var cancellables = Set<AnyCancellable>()

    private func displaysVanished(now current: Set<String>) {
        let vanished = knownDisplayIDs.subtracting(current)
        knownDisplayIDs = current
        guard !vanished.isEmpty else { return }

        let doomed = sessions.filter { vanished.contains($0.display.id) }
        guard !doomed.isEmpty else { return }
        print("[manager] \(doomed.count) display(s) went away: "
              + doomed.map(\.display.displayName).joined(separator: ", "))
        for session in doomed {
            // On, or on until the screen dropped the connection just before going away.
            resumeNames.insert(session.display.name)
            lastError = "\(session.label) disconnected"
            session.disconnect()
            sessions.removeAll { $0.id == session.id }
        }
    }

    func startBrowsing() {
        guard !browserActive else { return }
        browser.start()
        browserActive = true
    }

    func stopBrowsing() {
        browser.stop()
        browserActive = false
    }

    /// The session for a machine, if it has one.
    ///
    /// The machine list is a set of toggles, and a toggle needs to be able to
    /// read its own state and turn itself off. Without this it would have to
    /// search `sessions` by id at the call site, which is what the old
    /// "Found displays" + "Disconnect" pair was doing by hand in two places.
    func session(for display: DiscoveredDisplay) -> DisplaySession? {
        sessions.first { $0.display.id == display.id }
    }

    func connect(to display: DiscoveredDisplay) {
        // A session that failed (the screen closed the connection) holds nothing; replace it.
        sessions.removeAll { $0.display.id == display.id && $0.state == .failed }
        guard !sessions.contains(where: { $0.display.id == display.id }) else { return }
        print("[manager] connecting to \(display.displayName) (\(display.resolutionLabel))")
        lastError = nil
        let s = store.settings(for: display.name)
        let session = DisplaySession(display: display, fps: s.fps, bitrate: s.bitrate,
                                     allowInput: s.allowInput, invertScroll: s.invertScroll,
                                     pointerPermille: s.pointerPermille, audio: s.audio, mic: s.mic, micDevice: s.micDevice, camera: s.camera,
                                     refreshRate: refreshRate)
        session.onFail = { [weak self, weak session] lasted, unreachable in
            if let self, let session { self.retryLater(session, lasted: lasted, unreachable: unreachable) }
        }
        sessions.append(session)
        session.start()
    }

    private var retries: [String: Int] = [:]
    private static let maxRetries = 15

    /// A screen that restarts its client quickly drops the connection but never leaves the list, so
    /// `browsePassCompleted` sees nothing come back. Try again while it is listed: for half a minute,
    /// and more slowly for as long as it takes when the network does not reach it (yet).
    private func retryLater(_ session: DisplaySession, lasted: Bool, unreachable: Bool) {
        let id = session.display.id
        let tried = lasted ? 0 : retries[id, default: 0]
        guard unreachable || tried < Self.maxRetries else { return }
        retries[id] = tried + 1
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(tried < Self.maxRetries ? 2 : 10))
            guard let self, let now = self.sessions.first(where: { $0.id == session.id }), now.state == .failed,
                  let display = self.foundDisplays.first(where: { $0.id == id }) else { return }
            self.connect(to: display)
        }
    }

    /// Add a screen by address (no Bonjour needed) and turn it on.
    func addManual(host: String, port: UInt16, width: Int, height: Int, connectNow: Bool = true) {
        let device = ManualDevice(host: host, port: port, width: width, height: height)
        store.addManual(device)
        rebuildList() // `store.$manual` gets there a turn of the run loop later
        if connectNow, let display = foundDisplays.first(where: { $0.id == device.id }) {
            connect(to: display)
        }
    }

    func disconnect(_ session: DisplaySession) {
        retries[session.display.id] = nil
        session.disconnect()
        sessions.removeAll { $0.id == session.id }
    }

    /// Rebuild every live session with the current settings.
    ///
    /// `fps` and `bitrate` are read once, in `connect`, and captured by the
    /// session's encoder for its whole life (SessionManager.swift:39-42). So a
    /// session connected before a change keeps streaming at the old values no
    /// matter what the picker says. These two settings used to be bound to
    /// bare @AppStorage and never called applyChanges() at all, so they did
    /// not even affect the broadcast path.
    ///
    /// Tearing down and reconnecting is blunt but honest: a session holds an
    /// encoder and a virtual display, and there is no re-key path. The
    /// alternative is a live reconfigure that only half of the settings could
    /// honour, which is how this got broken in the first place.
    /// Apply changed settings to one screen: it is turned off and on again.
    func reconfigure(_ display: DiscoveredDisplay) {
        guard let session = session(for: display) else { return }
        disconnect(session)
        connect(to: display)
    }

    func reconfigureSessions() {
        let live = sessions
        guard !live.isEmpty else { return }
        print("[manager] reconfiguring \(live.count) session(s)")
        let targets = live.map(\.display)
        for session in live { session.disconnect() }
        sessions.removeAll()
        for display in targets { connect(to: display) }
    }

    func disconnectAll() {
        print("[manager] disconnecting all (\(sessions.count))")
        for session in sessions { session.disconnect() }
        sessions.removeAll()
    }

    func diagnosticsReport() -> String {
        let info = Bundle.main.infoDictionary
        var lines = [
            "MacRemoteScreen \(AppVersion.summary) [\(info?["CFBundleIdentifier"] as? String ?? "-")]",
            "macOS \(ProcessInfo.processInfo.operatingSystemVersionString), \(ProcessInfo.processInfo.hostName)",
            "searching: \(browserActive ? "yes" : "no")",
            "",
            "SCREENS (\(foundDisplays.count))",
        ]
        for d in foundDisplays {
            let st = store.settings(for: d.name)
            let sess = session(for: d)
            lines.append("  \(d.displayName)  \(d.host):\(d.port)  \(d.resolutionLabel)  \(d.model)")
            lines.append("    state: \(sess?.state.rawValue ?? "off")\(sess?.isClone == true ? " (mirroring)" : "")  \(sess?.statusDetail ?? "")")
            lines.append("    auto-on: \(st.autoOn)  input: \(st.allowInput)  \(st.fps) fps  \(st.bitrate / 1_000_000) Mbit/s")
        }
        lines.append("")
        lines.append("RECENT")
        lines.append(contentsOf: Diagnostics.shared.entries.suffix(40).map { "  " + $0 })
        return lines.joined(separator: "\n")
    }

    /// Drop the standing notice, once the user has seen it.
    ///
    /// It is otherwise write-only: `displaysVanished` sets it and nothing ever
    /// clears it, so a machine that went away once left "… disconnected" in the
    /// state of the app for the rest of the login.
    func clearError() {
        lastError = nil
    }

    /// Turn every virtual display off, e.g. when quitting. Removal is
    /// best-effort; anything macOS keeps is dropped here because the process is
    /// going away regardless.
    func shutdown() {
        disconnectAll()
    }
}
