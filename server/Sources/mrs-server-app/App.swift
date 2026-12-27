import SwiftUI

extension Notification.Name {
    /// Posted when the app is quitting, so the session manager can turn its
    /// virtual displays off while the process is still alive to do it.
    static let mrsWillTerminate = Notification.Name("hu.hidden.macremotescreen.willTerminate")
}

/// MacRemoteScreen: a menu bar app that finds remote screens on the network and lets you turn
/// each on or off. A screen that is on shows up as a virtual display in System Settings >
/// Displays, where it is arranged, mirrored or extended like any other monitor.
@main
struct MacRemoteScreenApp: App {
    @StateObject private var manager: SessionManager
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    init() {
        let m = SessionManager()
        _manager = StateObject(wrappedValue: m)
        SettingsWindow.manager = m
        NetBootModel.shared.watch(m)     // starts it if it was left on
    }

    var body: some Scene {
        MenuBarExtra {
            MenuContent(manager: manager)
        } label: {
            StatusIcon(manager: manager)
        }
        .menuBarExtraStyle(.menu)
    }
}

/// The menu bar glyph. Four shapes, so the state reads without opening the menu:
///   `display`                       no screens found
///   `display.2`                     screens available, all off
///   `dot.radiowaves.left.and.right` at least one is on and streaming
///   `exclamationmark.triangle.fill` a screen failed (with a "Check" label that goes away
///                                   when it is fixed, so the menu bar only moves when this
///                                   app needs attention)
struct StatusIcon: View {
    @ObservedObject var manager: SessionManager

    private var failed: Bool { manager.sessions.contains { $0.state == .failed } }

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: symbol).symbolRenderingMode(.hierarchical)
            if failed { Text("Check") }
        }
    }

    private var symbol: String {
        if failed { return "exclamationmark.triangle.fill" }
        if manager.sessions.contains(where: { $0.state == .streaming }) { return "dot.radiowaves.left.and.right" }
        return manager.foundDisplays.isEmpty ? "display" : "display.2"
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationWillFinishLaunching(_ notification: Notification) {
        // Line-buffered even when piped, so a launch from a terminal or a test shows the log live.
        setvbuf(stdout, nil, _IOLBF, 0)
        // Menu bar agent: no Dock icon until the settings window is open.
        NSApp.setActivationPolicy(.accessory)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Screen Recording permission surfaces as black frames; nudge once.
        CGRequestScreenCaptureAccess()
        Task { @MainActor in Updates.shared.start() }
        // `--open-settings`: show the settings window at launch (tests, and a shortcut).
        if CommandLine.arguments.contains("--open-settings") {
            Task { @MainActor in SettingsWindow.show() }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        // The manager releases the virtual displays from this notification. It has to: with
        // only SIGINT handled, an ordinary `pkill` used to leave a display registered and
        // ColorSync re-profiling one that no longer existed.
        NotificationCenter.default.post(name: .mrsWillTerminate, object: nil)
    }
}
