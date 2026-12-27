import AppKit
import StickWriter
import SwiftUI

/// Settings > USB Stick: writes the system the other Macs start from, with this network's WiFi and
/// an ssh key on it if wanted.
struct StickTab: View {
    @StateObject private var model = StickModel.shared
    @State private var confirming = false

    var body: some View {
        Form {
            Section {
                Text("Any Mac started from this stick becomes a screen for this one: Intel, or PowerPC G3 and G4. Hold Option (⌥) when you switch it on, and choose the stick.")
                    .foregroundStyle(.secondary)
                Picker("USB stick", selection: $model.selected) {
                    Text(model.sticks.isEmpty ? "Plug one in" : "Choose…").tag(String?.none)
                    ForEach(model.sticks) { Text($0.title).tag(String?.some($0.id)) }
                }
            }
            Section("WiFi") {
                Toggle("The stick joins a WiFi network by itself", isOn: $model.withWiFi)
                if model.withWiFi {
                    HStack {
                        TextField("Network", text: $model.ssid)
                        Menu("") {
                            ForEach(model.networks, id: \.self) { n in Button(n) { model.ssid = n } }
                        }
                        .menuStyle(.borderlessButton)
                        .fixedSize()
                        .disabled(model.networks.isEmpty)
                        .accessibilityLabel("Networks this Mac knows")
                    }
                    SecureField("Password", text: $model.password)
                } else {
                    Text("Choose the network on the other Mac's screen then, or use a cable.").font(.callout).foregroundStyle(.secondary)
                }
                Toggle("Add firmware for its WiFi and camera", isOn: $model.withFirmware)
                Text("Most of these Macs need it. It belongs to Broadcom and Apple, so the app gets it from their own files (37 MB, once).")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Section("Remote login") {
                Toggle("Allow ssh with a key (user root)", isOn: $model.withKey)
                if model.withKey {
                    if !model.keyFiles.isEmpty {
                        Picker("Public key", selection: $model.keyFile) {
                            ForEach(model.keyFiles, id: \.self) { Text($0.lastPathComponent).tag(URL?.some($0)) }
                            Divider()
                            Text("Another one").tag(URL?.none)
                        }
                    }
                    if model.keyFile == nil {
                        TextField("Key", text: $model.pastedKey, prompt: Text("ssh-ed25519 AAAA…"), axis: .vertical)
                            .lineLimit(1...4)
                    }
                }
            }
            Section {
                switch model.state {
                case .idle:
                    EmptyView()
                case .working(let what, let part):
                    ProgressView(value: part) { Text(what) }
                case .done(let what):
                    Label(what, systemImage: "checkmark.circle.fill").foregroundStyle(.green)
                case .failed(let why):
                    Label(why, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                }
                HStack {
                    Spacer()
                    if model.busy {
                        Button("Cancel", role: .cancel) { model.cancel() }
                    } else {
                        if model.stick?.isOurs == true {
                            Button("Change Settings Only") { model.write(system: false) }.disabled(model.problem != nil)
                        }
                        Button("Write Stick…") { confirming = true }
                            .keyboardShortcut(.defaultAction)
                            .disabled(model.problem != nil || StickModel.image == nil)
                    }
                }
                if StickModel.image == nil {
                    Text("This build of the app has no stick image in it.").font(.callout).foregroundStyle(.secondary)
                } else if let p = model.problem, model.stick != nil, !model.busy {
                    Text(p).font(.callout).foregroundStyle(.secondary)
                }
            }
        }
        .formStyle(.grouped)
        .confirmationDialog("Erase “\(model.stick?.title ?? "")”?", isPresented: $confirming) {
            Button("Erase and Write", role: .destructive) { model.write(system: true) }
        } message: {
            Text("Everything on it will be lost. macOS may ask for an administrator's password.")
        }
        .task { await model.watch() }
    }
}

/// Outlives the window: closing it does not stop the writing.
@MainActor
final class StickModel: ObservableObject {
    static let shared = StickModel()
    /// The packed stick image in the app's bundle (build-app.sh).
    static let image = Bundle.main.url(forResource: "MacRemoteScreen-stick.img", withExtension: "xz")

    enum State: Equatable {
        case idle, working(String, Double?), done(String), failed(String)
    }

    @Published private(set) var sticks: [Stick] = []
    @Published var selected: String?
    @Published var withWiFi = false
    @Published var ssid = ""
    @Published var password = ""
    @Published var withFirmware = true
    @Published var withKey = false
    @Published var keyFile: URL?
    @Published var pastedKey = ""
    @Published private(set) var state = State.idle
    private(set) var networks: [String] = []
    private(set) var keyFiles: [URL] = []
    private var task: Task<Void, Never>?

    var stick: Stick? { sticks.first { $0.id == selected } }
    var busy: Bool { task != nil }

    private init() {
        let ssh = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".ssh")
        let files = (try? FileManager.default.contentsOfDirectory(at: ssh, includingPropertiesForKeys: nil)) ?? []
        keyFiles = files.filter { $0.pathExtension == "pub" }.sorted { $0.path < $1.path }
        keyFile = keyFiles.first
    }

    private var wifi: StickSetup.WiFi? { withWiFi ? .init(name: ssid, password: password) : nil }

    private var key: String {
        guard withKey else { return "" }
        let text = keyFile.flatMap { try? String(contentsOf: $0, encoding: .utf8) } ?? pastedKey
        return text.trimmingCharacters(in: .whitespacesAndNewlines) + "\n"
    }

    /// Why it cannot start yet, or nil.
    var problem: String? {
        if stick == nil { return "Choose a USB stick." }
        if let p = wifi?.problem { return p }
        if withKey, key == "\n" || !key.split(separator: "\n").allSatisfy({ StickSetup.isPublicKey(String($0)) }) {
            return "That is not an ssh public key."
        }
        return nil
    }

    /// Keeps the list of sticks fresh while the page is open.
    func watch() async {
        if networks.isEmpty { networks = await Self.knownNetworks() }
        while !Task.isCancelled {
            if !busy {
                let now = await Disks.sticks()
                if now != sticks { sticks = now }
                if let s = selected, !now.contains(where: { $0.id == s }) { selected = nil }
            }
            try? await Task.sleep(for: .seconds(3))
        }
    }

    func cancel() { task?.cancel() }

    func write(system: Bool) {
        guard let stick, problem == nil, task == nil else { return }
        let setup = (wifi: wifi, key: key, firmware: withFirmware)
        state = .working("Starting…", nil)
        task = Task {
            do {
                var firmware: [(name: String, data: Data)] = []
                if setup.firmware {
                    firmware = try await Self.firmware().files { what in Task { @MainActor in self.show(what, nil) } }
                }
                try Task.checkCancellation()
                show("Waiting for macOS to allow it…", nil)
                try await StickWriter(stick).write(
                    image: system ? Self.image : nil, imageSize: Self.imageSize,
                    setup: StickSetup(wifi: setup.wifi, sshKeys: setup.key, firmware: firmware)
                ) { step in
                    Task { @MainActor in
                        switch step {
                        case .writing(let p): self.show("Writing…", p)
                        case .checking(let p): self.show("Checking…", p)
                        case .finishing: self.show("Finishing…", nil)
                        }
                    }
                }
                password = ""
                state = .done("Done. Take the stick out and start the other Mac from it, holding Option (⌥).")
            } catch is CancellationError {
                state = .failed(system ? "Cancelled. The stick is not finished and will not start a Mac." : "Cancelled.")
            } catch {
                state = .failed(error.localizedDescription)
            }
            task = nil
            selected = nil
        }
    }

    private func show(_ what: String, _ part: Double?) {
        // Late news from the writer must not cover the result.
        if case .working = state { state = .working(what, part) }
    }

    private static var imageSize: Int {
        Bundle.main.url(forResource: "MacRemoteScreen-stick.img", withExtension: "size")
            .flatMap { try? String(contentsOf: $0, encoding: .utf8) }
            .flatMap { Int($0.trimmingCharacters(in: .whitespacesAndNewlines)) } ?? 0
    }

    private static func firmware() throws -> Firmware {
        guard let recipe = Bundle.main.url(forResource: "firmware-recipe", withExtension: "json") else {
            throw StickError("This build of the app has no firmware recipe in it.")
        }
        let support = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        return try Firmware(recipe: recipe, cache: support.appending(path: "MacRemoteScreen/Firmware"))
    }

    /// The networks this Mac has joined, the latest first. Needs no permission, unlike asking for
    /// the current one.
    private static func knownNetworks() async -> [String] {
        guard let ports = await said("/usr/sbin/networksetup", ["-listallhardwareports"]) else { return [] }
        let lines = ports.split(separator: "\n")
        guard let at = lines.firstIndex(where: { $0.hasSuffix("Wi-Fi") }), at + 1 < lines.count,
              let device = lines[at + 1].split(separator: " ").last,
              let list = await said("/usr/sbin/networksetup", ["-listpreferredwirelessnetworks", String(device)]) else { return [] }
        return list.split(separator: "\n").dropFirst().map { $0.trimmingCharacters(in: .whitespaces) }
    }

    private static func said(_ path: String, _ args: [String]) async -> String? {
        guard let d = try? await tool(path, args) else { return nil }
        return String(decoding: d, as: UTF8.self)
    }
}
