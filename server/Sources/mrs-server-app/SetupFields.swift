import AppKit
import Combine
import Security
import StickWriter
import SwiftUI

/// What the other Macs get from their owner, on a stick or over the network: WiFi, an ssh key and
/// firmware. Kept between starts of the app.
struct SetupFields: View {
    @ObservedObject var setup: SetupModel

    var body: some View {
        Group {
            Section("WiFi") {
                Toggle("It joins a WiFi network by itself", isOn: $setup.withWiFi)
                if setup.withWiFi {
                    HStack {
                        TextField("Network", text: $setup.ssid)
                        Menu("") {
                            ForEach(setup.networks, id: \.self) { n in Button(n) { setup.ssid = n } }
                        }
                        .menuStyle(.borderlessButton)
                        .fixedSize()
                        .disabled(setup.networks.isEmpty)
                        .accessibilityLabel("Networks this Mac knows")
                    }
                    HStack {
                        SecureField("Password", text: $setup.password, prompt: Text(setup.hasKept ? "Saved" : "None: an open network"))
                        Button("Fill from Keychain") { setup.fillPassword() }
                            .controlSize(.small)
                            .disabled(setup.ssid.isEmpty || setup.asking)
                            .help("macOS asks you first.")
                    }
                    if let w = setup.keychainSays {
                        Text(w).font(.callout).foregroundStyle(.secondary)
                    }
                } else {
                    Text("Choose the network on the other Mac's screen then, or use a cable.").font(.callout).foregroundStyle(.secondary)
                }
                Toggle("Add firmware for its WiFi and camera", isOn: $setup.withFirmware)
                Text("Most of these Macs need it. It belongs to Broadcom and Apple, so the app gets it from their own files (37 MB, once).")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Section("Remote login") {
                Toggle("Allow ssh with a key (user root)", isOn: $setup.withKey)
                if setup.withKey {
                    if !setup.keyFiles.isEmpty {
                        Picker("Public key", selection: $setup.keyFile) {
                            ForEach(setup.keyFiles, id: \.self) { Text($0.lastPathComponent).tag(URL?.some($0)) }
                            Divider()
                            Text("Another one").tag(URL?.none)
                        }
                    }
                    if setup.keyFile == nil {
                        TextField("Key", text: $setup.pastedKey, prompt: Text("ssh-ed25519 AAAA…"), axis: .vertical)
                            .lineLimit(1...4)
                    }
                }
            }
        }
        .task { await setup.findNetworks() }
    }
}

@MainActor
final class SetupModel: ObservableObject {
    static let shared = SetupModel()

    @Published var withWiFi = false
    @Published var ssid = "" { didSet { if ssid != oldValue { keychainSays = nil } } }
    @Published var password = ""
    @Published var withFirmware = true
    @Published var withKey = false
    @Published var keyFile: URL?
    @Published var pastedKey = ""
    @Published private(set) var networks: [String] = []
    private(set) var keyFiles: [URL] = []

    private init() {
        let ssh = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".ssh")
        let files = (try? FileManager.default.contentsOfDirectory(at: ssh, includingPropertiesForKeys: nil)) ?? []
        keyFiles = files.filter { $0.pathExtension == "pub" }.sorted { $0.path < $1.path }
        keyFile = keyFiles.first
        load()
        saving = objectWillChange.debounce(for: .seconds(1), scheduler: RunLoop.main).sink { [weak self] _ in self?.save() }
    }

    var wifi: StickSetup.WiFi? {
        guard withWiFi else { return nil }
        return password.isEmpty && hasKept ? .init(name: ssid, key: keptKey) : .init(name: ssid, password: password)
    }

    // MARK: the password from this Mac's keychain

    @Published private(set) var asking = false
    /// Why there is no password from there.
    @Published private(set) var keychainSays: String?

    /// macOS keeps the passwords of its networks in the System keychain, and asks before it gives one out.
    func fillPassword() {
        let name = ssid
        guard !name.isEmpty, !asking else { return }
        asking = true
        keychainSays = nil
        Task {
            // Off the main thread: it waits for the answer to macOS's question.
            let (status, found) = await Task.detached { () -> (OSStatus, String?) in
                var out: CFTypeRef?
                let status = SecItemCopyMatching([kSecClass: kSecClassGenericPassword, kSecAttrService: "AirPort", kSecAttrAccount: name,
                                                  kSecReturnData: true, kSecMatchLimit: kSecMatchLimitOne] as [CFString: Any] as CFDictionary, &out)
                return (status, (out as? Data).flatMap { String(data: $0, encoding: .utf8) })
            }.value
            asking = false
            guard name == ssid else { return }      // another network was chosen meanwhile
            switch (status, found) {
            case (errSecSuccess, let p?) where !p.isEmpty: password = p
            case (errSecItemNotFound, _): keychainSays = "The keychain has no password for “\(name)”. Type it in."
            case (errSecUserCanceled, _), (errSecAuthFailed, _): keychainSays = "macOS did not allow it. Type it in."
            default: keychainSays = "The keychain did not give it: \(SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)")"
            }
        }
    }

    // MARK: kept between starts

    /// Called when they changed and can be used.
    var onChange: (() -> Void)?
    private var saving: AnyCancellable?
    private var last: Kept?
    /// The network's key, which is kept in place of its password.
    private var keptKey = "", keptFor = ""
    var hasKept: Bool { !keptKey.isEmpty && keptFor == ssid }

    private struct Kept: Codable, Equatable {
        var withWiFi: Bool, ssid: String, wifiKey: String, withFirmware: Bool, withKey: Bool, keyFile: String?, pastedKey: String
    }

    /// Readable by this user only.
    private static var file: URL? {
        (try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true))?
            .appending(path: "MacRemoteScreen/other-macs.json")
    }

    private func load() {
        guard let f = Self.file, let d = try? Data(contentsOf: f), let k = try? JSONDecoder().decode(Kept.self, from: d) else { return }
        (withWiFi, ssid, keptKey, keptFor) = (k.withWiFi, k.ssid, k.wifiKey, k.ssid)
        (withFirmware, withKey, pastedKey) = (k.withFirmware, k.withKey, k.pastedKey)
        keyFile = k.keyFile.flatMap { n in keyFiles.first { $0.lastPathComponent == n } }
        last = k
    }

    private func save() {
        guard problem == nil, let f = Self.file else { return }
        let k = Kept(withWiFi: withWiFi, ssid: ssid, wifiKey: wifi?.key ?? (hasKept ? keptKey : ""), withFirmware: withFirmware,
                     withKey: withKey, keyFile: keyFile?.lastPathComponent, pastedKey: pastedKey)
        guard k != last, let d = try? JSONEncoder().encode(k) else { return }
        last = k
        (keptKey, keptFor) = (k.wifiKey, ssid)
        try? FileManager.default.createDirectory(at: f.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? FileManager.default.removeItem(at: f)
        FileManager.default.createFile(atPath: f.path, contents: d, attributes: [.posixPermissions: 0o600])
        onChange?()
    }

    private var key: String {
        guard withKey else { return "" }
        let text = keyFile.flatMap { try? String(contentsOf: $0, encoding: .utf8) } ?? pastedKey
        return text.trimmingCharacters(in: .whitespacesAndNewlines) + "\n"
    }

    /// Why it cannot be used yet, or nil.
    var problem: String? {
        if let p = wifi?.problem { return p }
        if withKey, key == "\n" || !key.split(separator: "\n").allSatisfy({ StickSetup.isPublicKey(String($0)) }) {
            return "That is not an ssh public key."
        }
        return nil
    }

    /// The fields as they are now, to be worked on while they change.
    struct Wanted: Sendable {
        let wifi: StickSetup.WiFi?, key: String, firmware: Bool

        /// Downloads the firmware when this Mac does not have it yet.
        func setup(say: @escaping @Sendable (String) -> Void) async throws -> StickSetup {
            let files = firmware ? try await SetupModel.firmware().files(say: say) : []
            return StickSetup(wifi: wifi, sshKeys: key, firmware: files)
        }
    }

    var wanted: Wanted { Wanted(wifi: wifi, key: key, firmware: withFirmware) }

    func findNetworks() async {
        if networks.isEmpty { networks = await Self.knownNetworks() }
    }

    nonisolated static func firmware() throws -> Firmware {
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
