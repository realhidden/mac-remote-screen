import AppKit
import SwiftUI

/// The menu behind the status item: the screens found on the network, each a switch (all off
/// until you turn them on), and a few commands. Everything else is in Settings.
///
/// One rule shapes it: **nothing in here may re-render on a timer**. A `MenuBarExtra` in `.menu`
/// style dismisses an open menu when its content changes, so no live counters; state changes
/// (a screen appearing, a session starting) are the only things that update it.
struct MenuContent: View {
    @ObservedObject var manager: SessionManager
    @ObservedObject private var updates = Updates.shared

    var body: some View {
        Group {
            if let notice = manager.lastError {
                HStack {
                    Label(notice, systemImage: "exclamationmark.triangle.fill").font(.caption)
                    Button("Dismiss") { manager.clearError() }
                }
                Divider()
            }
            if manager.foundDisplays.isEmpty {
                Text(manager.browserActive ? "Looking for screens on your network…" : "Not searching")
                    .foregroundStyle(.secondary)
                Text("Make a USB stick for the other Mac in Settings, or add a screen by address there.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                Section("Screens") {
                    ForEach(manager.foundDisplays) { display in
                        row(display)
                    }
                }
            }
            Divider()
            Button("Arrange Displays…") { Self.openDisplaySettings() }
                .disabled(manager.sessions.isEmpty)
            Button("Settings…") { SettingsWindow.show() }
                .keyboardShortcut(",", modifiers: .command)
            Text(AppVersion.summary)
            if let v = updates.newer { Button("Get Version \(v)…") { updates.open() } }
            Button("Quit MacRemoteScreen") { NSApp.terminate(nil) }
                .keyboardShortcut("q", modifiers: .command)
        }
        .onAppear { manager.startBrowsing() }
    }

    private func row(_ display: DiscoveredDisplay) -> some View {
        let session = manager.session(for: display)
        let on = session != nil
        return Toggle(isOn: Binding(
            get: { on },
            set: { want in
                if want { manager.connect(to: display) }
                else if let session { manager.disconnect(session) }
            }
        )) {
            VStack(alignment: .leading, spacing: 0) {
                Text(display.displayName)
                Text(Self.detail(for: display, session: session))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    static func detail(for display: DiscoveredDisplay, session: DisplaySession?) -> String {
        var parts = [display.resolutionLabel]
        if !display.model.isEmpty { parts.append(display.model) }
        if let problem = session?.captureProblem, session?.state != .failed {
            return (parts + [problem]).joined(separator: " · ")
        }
        switch session?.state {
        case .streaming: parts.append(session?.isClone == true ? "mirroring · keyboard and trackpad on" : "on")
        case .creatingDisplay, .connecting: parts.append("turning on…")
        case .failed: parts.append(session?.statusDetail ?? "failed")
        case nil: break
        }
        return parts.joined(separator: " · ")
    }

    static func openDisplaySettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Displays-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }
}
