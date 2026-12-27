import NetBoot
import SwiftUI

/// Settings > Network Start: the same system without a stick, for Intel Macs on a cable.
struct NetworkTab: View {
    @ObservedObject private var model = NetBootModel.shared

    var body: some View {
        Form {
            Section {
                Toggle("Let other Macs start from this one", isOn: $model.on)
                    .disabled(NetBootModel.files == nil)
                Text("For Intel Macs with a network cable, on the same network as this Mac. Hold Option (⌥) when you switch one on and choose “\(NetBootModel.name)”, or hold N. It becomes a screen for this Mac, and nothing on it changes.")
                    .foregroundStyle(.secondary)
                Text("PowerPC Macs, and Macs without a cable, start from a USB stick.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if NetBootModel.files == nil {
                Text("This build of the app has no system for it.").font(.callout).foregroundStyle(.secondary)
            }
            if let p = model.problem {
                Label(p, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            }
            if !model.recent.isEmpty {
                Section("Started from here") {
                    ForEach(model.recent) { r in
                        LabeledContent(r.address) { Text(r.what) + Text(", ") + Text(r.at, style: .time) }
                    }
                }
            }
        }
        .formStyle(.grouped)
    }
}

/// Runs for as long as the app does, once turned on.
@MainActor
final class NetBootModel: ObservableObject {
    static let shared = NetBootModel()
    static let name = "MacRemoteScreen (Network)"
    /// The kernels and systems in the app's bundle (build-app.sh).
    static let files = Bundle.main.url(forResource: "netboot", withExtension: nil).flatMap { try? NetBootFiles(folder: $0) }
    private static let key = "netBoot"

    struct Start: Identifiable {
        let address: String
        var what: String
        var at: Date
        var id: String { address }
    }

    @Published var on = UserDefaults.standard.bool(forKey: key) {
        didSet {
            guard on != oldValue else { return }
            UserDefaults.standard.set(on, forKey: Self.key)
            apply()
        }
    }
    @Published private(set) var problem: String?
    @Published private(set) var recent: [Start] = []
    private var server: NetBootServer?

    private init() { apply() }

    private func apply() {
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
        } catch {
            problem = error.localizedDescription
        }
    }

    private func heard(_ event: NetBootServer.Event) {
        let (address, what) = switch event {
        case .started(let a): (a, "Starting")
        case .loading(let a): (a, "Loading the system")
        }
        recent.removeAll { $0.address == address }
        recent.insert(Start(address: address, what: what, at: .now), at: 0)
        recent = Array(recent.prefix(8))
    }
}
