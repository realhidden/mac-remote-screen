import AppKit
import SwiftUI

/// The settings window, opened by hand.
///
/// SwiftUI's `Settings` scene opened behind every other window in this menu bar agent: an
/// `.accessory` app is not the active application, and showing a window does not make it one.
/// So this owns an ordinary `NSWindow`, makes the app a regular one (Dock icon, can be
/// frontmost) while the window is open, brings it to the front, and goes back to a menu bar
/// agent when it closes.
@MainActor
enum SettingsWindow {
    static var manager: SessionManager?
    private static var window: NSWindow?

    static func show() {
        guard let manager else { return }
        if window == nil {
            let host = NSHostingController(rootView: SettingsView(manager: manager))
            let w = NSWindow(contentViewController: host)
            w.title = "MacRemoteScreen"
            w.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            w.setContentSize(NSSize(width: 720, height: 520))
            w.center()
            w.isReleasedWhenClosed = false
            NotificationCenter.default.addObserver(
                forName: NSWindow.willCloseNotification, object: w, queue: .main
            ) { _ in
                MainActor.assumeIsolated { _ = NSApp.setActivationPolicy(.accessory) }
            }
            window = w
        }
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        window?.orderFrontRegardless()
    }
}
