import AppKit
import ApplicationServices
import MRSServerPayload
import SwiftUI

/// Settings: one list of the screens on the network (found by Bonjour or added by address), the
/// selected one's options on the right, and a General tab. Whether a screen is mirrored or
/// extended, and where it sits, is not here: a turned-on screen is a real display, and System
/// Settings > Displays is where those are chosen.
struct SettingsView: View {
    @ObservedObject var manager: SessionManager

    var body: some View {
        TabView {
            ScreensTab(manager: manager)
                .tabItem { Label("Screens", systemImage: "display.2") }
            OtherMacsTab()
                .tabItem { Label("Other Macs", systemImage: "laptopcomputer") }
            GeneralTab(manager: manager)
                .tabItem { Label("General", systemImage: "gearshape") }
        }
        .padding(16)
        .frame(minWidth: 680, minHeight: 480)
    }
}

// MARK: - Screens

private struct ScreensTab: View {
    @ObservedObject var manager: SessionManager
    @ObservedObject var store: DeviceStore
    @State private var selection: String?

    init(manager: SessionManager) {
        self.manager = manager
        self.store = manager.store
    }

    private var selected: DiscoveredDisplay? {
        manager.foundDisplays.first { $0.id == selection } ?? manager.foundDisplays.first
    }

    var body: some View {
        HSplitView {
            VStack(spacing: 0) {
                List(selection: $selection) {
                    ForEach(manager.foundDisplays) { d in
                        HStack {
                            Image(systemName: manager.session(for: d) == nil ? "display" : "display.2")
                                .foregroundStyle(manager.session(for: d) == nil ? Color.secondary : Color.accentColor)
                            VStack(alignment: .leading) {
                                Text(d.displayName)
                                Text(d.resolutionLabel).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        .tag(d.id)
                    }
                    if manager.foundDisplays.isEmpty {
                        Text(manager.browserActive ? "Looking for screens…" : "Not searching")
                            .foregroundStyle(.secondary)
                    }
                }
                Divider()
                AddByAddress(manager: manager)
                    .padding(8)
            }
            .frame(minWidth: 220, maxWidth: 280)

            Group {
                if let d = selected {
                    DeviceDetail(manager: manager, store: store, display: d)
                        .id(d.id)
                } else {
                    VStack(spacing: 8) {
                        Image(systemName: "display").font(.largeTitle).foregroundStyle(.secondary)
                        Text("No screens yet").font(.headline)
                        Text("Boot a MacRemoteScreen USB stick on another Mac, on the same network. It shows up here by its name.")
                            .multilineTextAlignment(.center)
                            .foregroundStyle(.secondary)
                    }
                    .padding(40)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }
}

private struct DeviceDetail: View {
    @ObservedObject var manager: SessionManager
    @ObservedObject var store: DeviceStore
    let display: DiscoveredDisplay

    private var session: DisplaySession? { manager.session(for: display) }

    private func binding<T>(_ keyPath: WritableKeyPath<DeviceSettings, T>, restart: Bool = false) -> Binding<T> {
        Binding(
            get: { store.settings(for: display.name)[keyPath: keyPath] },
            set: { value in
                store.update(display.name) { $0[keyPath: keyPath] = value }
                if restart { manager.reconfigure(display) }
            }
        )
    }

    var body: some View {
        Form {
            Section {
                Text(display.displayName).font(.title2).bold()
                LabeledContent("Resolution", value: display.resolutionLabel)
                if !display.model.isEmpty { LabeledContent("Machine", value: display.model) }
                LabeledContent("Address", value: "\(display.host):\(display.port)")
                Toggle("On", isOn: Binding(
                    get: { session != nil },
                    set: { want in
                        if want { manager.connect(to: display) }
                        else if let session { manager.disconnect(session) }
                    }
                ))
                if let session {
                    LabeledContent("State", value: MenuContent.detail(for: display, session: session))
                }
            }
            Section("Behaviour") {
                Toggle("Turn on automatically when it appears", isOn: binding(\.autoOn))
                Toggle("Its keyboard and trackpad control this Mac while it is the main screen or a mirror",
                       isOn: binding(\.allowInput, restart: true))
                Toggle("Reverse its two-finger scroll direction",
                       isOn: binding(\.invertScroll, restart: true))
                    .disabled(!store.settings(for: display.name).allowInput)
                Picker("Its pointer speed", selection: binding(\.pointerPermille, restart: true)) {
                    Text("The screen's own setting").tag(0)
                    // The screen's own steps (client/src/pointer.rs LEVELS).
                    ForEach([200, 300, 400, 500, 600, 800, 1000, 1250, 1500, 2000, 2500, 3000], id: \.self) { p in
                        Text(String(format: p % 100 == 0 ? "%.1fx" : "%.2fx", Double(p) / 1000)).tag(p)
                    }
                }
                .disabled(!store.settings(for: display.name).allowInput)
                AccessibilityRow()
                Toggle("Its speakers play this Mac's sound while it is the main screen or a mirror",
                       isOn: binding(\.audio, restart: true))
            }
            Section("Camera and microphone") {
                Toggle("Its microphone is an input of this Mac, “MRS Microphone”", isOn: binding(\.mic, restart: true))
                if store.settings(for: display.name).mic { MicDriverRow { manager.reconfigure(display) } }
                Toggle("Its camera is a camera of this Mac, “OBS Virtual Camera”", isOn: binding(\.camera, restart: true))
                if store.settings(for: display.name).camera, !OBSCamera.installed {
                    Text("Install OBS and start its virtual camera once. OBS does not have to run afterwards.")
                        .font(.callout)
                        .foregroundStyle(.orange)
                }
                Text("They are on only while an app on this Mac uses them.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            Section("Quality") {
                Picker("Frame rate", selection: binding(\.fps, restart: true)) {
                    ForEach([15, 24, 30, 60], id: \.self) { Text("\($0) fps").tag($0) }
                }
                Picker("Picture quality", selection: binding(\.bitrate, restart: true)) {
                    Text("Low (2 Mbit/s)").tag(2_000_000)
                    Text("Medium (4 Mbit/s)").tag(4_000_000)
                    Text("High (8 Mbit/s)").tag(8_000_000)
                    Text("Maximum (12 Mbit/s)").tag(12_000_000)
                }
            }
            Section("Arrangement") {
                Text("A screen that is on is a real display. Put it beside, above or below your others, or turn on mirroring to clone one, in System Settings > Displays. Mirroring is also what lets its keyboard and trackpad control this Mac.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Button("Open Displays Settings…") { MenuContent.openDisplaySettings() }
            }
            if let manual = store.manual.first(where: { $0.id == display.id }) {
                Section {
                    Button("Remove This Address", role: .destructive) {
                        if let session { manager.disconnect(session) }
                        store.removeManual(manual)
                    }
                }
            }
        }
        .formStyle(.grouped)
    }
}

/// Whether macOS will let this app type and click on its behalf.
private struct AccessibilityRow: View {
    @State private var trusted = AXIsProcessTrusted()

    var body: some View {
        HStack {
            Image(systemName: trusted ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                .foregroundStyle(trusted ? Color.green : Color.orange)
            Text(trusted ? "Accessibility access granted" : "Accessibility access is needed for keyboard and trackpad control")
                .font(.callout)
            Spacer()
            if !trusted {
                Button("Grant…") {
                    _ = InputInjector.requestTrust()
                }
            }
            Button("Recheck") { trusted = AXIsProcessTrusted() }
        }
    }
}

private struct AddByAddress: View {
    @ObservedObject var manager: SessionManager
    @State private var host = ""
    @State private var port = "4920"
    @State private var size = "1366x768"

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Add by address").font(.caption).foregroundStyle(.secondary)
            TextField("192.168.1.20", text: $host)
            HStack {
                TextField("port", text: $port).frame(width: 60)
                TextField("1366x768", text: $size)
            }
            Button("Add") {
                let parts = size.split(separator: "x").compactMap { Int($0) }
                guard !host.isEmpty, let p = UInt16(port), parts.count == 2 else { return }
                manager.addManual(host: host, port: p, width: parts[0], height: parts[1], connectNow: false)
                host = ""
            }
            .disabled(host.isEmpty)
        }
    }
}

// MARK: - General

private struct GeneralTab: View {
    @ObservedObject var manager: SessionManager
    @ObservedObject private var updates = Updates.shared
    @AppStorage("mrs.server.refreshRate") private var refreshRate = 60

    var body: some View {
        Form {
            Section("Virtual displays") {
                Picker("Refresh rate", selection: $refreshRate) {
                    Text("30 Hz").tag(30)
                    Text("60 Hz").tag(60)
                }
                Text("Applies the next time a screen is turned on.").font(.caption).foregroundStyle(.secondary)
            }
            Section("Permissions") {
                Text("Screen Recording lets this app see the screens it creates; Accessibility lets a screen's keyboard and trackpad drive this Mac.")
                    .font(.callout).foregroundStyle(.secondary)
                Button("Open Privacy & Security…") {
                    NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy")!)
                }
            }
            Section("About") {
                LabeledContent("Version", value: AppVersion.version)
                LabeledContent("Built", value: AppVersion.built)
                LabeledContent("Commit", value: AppVersion.commit)
                LabeledContent("Project") { Link("github.com/realhidden/mac-remote-screen", destination: Updates.project) }
            }
            .textSelection(.enabled)
            Section("Updates") {
                Toggle("Look for a new version every day", isOn: $updates.on)
                HStack {
                    Text(updates.status.isEmpty ? "Asks GitHub, and sends nothing about this Mac." : updates.status)
                        .font(.callout).foregroundStyle(.secondary)
                    Spacer()
                    if updates.newer != nil { Button("Download…") { updates.open() } }
                    Button("Check Now") { Task { await updates.check() } }.disabled(updates.busy)
                }
            }
            Section("Diagnostics") {
                Button("Copy Diagnostics") {
                    let report = manager.diagnosticsReport()
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(report, forType: .string)
                    Diagnostics.shared.note("copied diagnostics (\(report.count) chars)")
                }
            }
        }
        .formStyle(.grouped)
    }
}

/// The microphone needs an audio driver in /Library, which takes an administrator's password once.
private struct MicDriverRow: View {
    let onInstalled: () -> Void
    @State private var installed = MicDriver.installed
    @State private var busy = false
    @State private var problem: String?

    var body: some View {
        if !installed {
            HStack {
                Text(problem ?? "It needs a small audio driver. Installing it interrupts this Mac's sound for a moment.")
                    .font(.callout)
                    .foregroundStyle(.orange)
                Spacer()
                Button(busy ? "Installing…" : "Install…") { install() }.disabled(busy)
            }
        }
    }

    private func install() {
        busy = true
        problem = nil
        Task {
            problem = await MicDriverInstaller.install()
            // coreaudiod needs a moment to load it.
            for _ in 0..<20 where problem == nil && !MicDriver.installed { try? await Task.sleep(for: .milliseconds(500)) }
            installed = MicDriver.installed
            if problem == nil && !installed { problem = "Installed, but the Mac does not show it yet. Restart the Mac." }
            busy = false
            if installed { onInstalled() }
        }
    }
}
