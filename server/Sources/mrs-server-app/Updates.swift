import AppKit
import SwiftUI
import UserNotifications

/// Looks at every start and once a day for a newer release on GitHub, and says so in the menu, in Settings > General
/// and with one notification per version. Installing it stays with the user. The question carries
/// nothing about this Mac.
@MainActor
final class Updates: NSObject, ObservableObject {
    static let shared = Updates()
    static let project = URL(string: "https://github.com/realhidden/mac-remote-screen")!
    static let page = project.appending(path: "releases")
    nonisolated static let feed = URL(string: "https://api.github.com/repos/realhidden/mac-remote-screen/releases/latest")!
    private static let onKey = "updateCheck", lastKey = "updateCheckedAt", toldKey = "updateTold"

    @Published var on = UserDefaults.standard.object(forKey: onKey) as? Bool ?? true {
        didSet {
            UserDefaults.standard.set(on, forKey: Self.onKey)
            if on, !oldValue { Task { await check() } }
        }
    }
    /// The newer version, or nil. Changes only when there is news: an open menu closes when it does.
    @Published private(set) var newer: String?
    @Published private(set) var status = ""
    @Published private(set) var busy = false

    func start() {
        guard Bundle.main.bundleIdentifier != nil else { return }
        UNUserNotificationCenter.current().delegate = self
        Task {
            if on { await check() }
            // Looks at the clock every hour: this Mac may sleep, or be offline just then.
            while true {
                try? await Task.sleep(for: .seconds(3600))
                let last = UserDefaults.standard.object(forKey: Self.lastKey) as? Date ?? .distantPast
                if on, abs(last.timeIntervalSinceNow) > 86400 { await check() }
            }
        }
    }

    func check(feed: URL = Updates.feed, current: String = AppVersion.version) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            var r = URLRequest(url: feed, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
            r.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            r.setValue("MacRemoteScreen", forHTTPHeaderField: "User-Agent")
            let (data, response) = try await URLSession.shared.data(for: r)
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            guard code == 200 || code == 404 else {
                status = "GitHub did not say (\(code)). It tries again later."
                return
            }
            UserDefaults.standard.set(Date(), forKey: Self.lastKey)
            let latest = code == 200 ? Self.version(in: data) : nil
            let found = latest.flatMap { Self.isNewer($0, than: current) ? $0 : nil }
            if newer != found { newer = found }
            status = found.map { "Version \($0) is available." } ?? (latest == nil ? "No release was found." : "This is the latest version.")
            if let found { await tell(found) }
        } catch {
            status = "Could not ask GitHub: \(error.localizedDescription)"
        }
    }

    /// The tag of a release ("v0.4.1"), or nil when it is not a plain version.
    nonisolated static func version(in data: Data) -> String? {
        struct Release: Decodable { let tag_name: String }
        guard let tag = try? JSONDecoder().decode(Release.self, from: data).tag_name else { return nil }
        let v = tag.hasPrefix("v") ? String(tag.dropFirst()) : tag
        return v.range(of: #"^[0-9]+\.[0-9]+\.[0-9]+$"#, options: .regularExpression) == nil ? nil : v
    }

    nonisolated static func isNewer(_ a: String, than b: String) -> Bool {
        a.compare(b, options: .numeric) == .orderedDescending
    }

    func open() { NSWorkspace.shared.open(Self.page) }

    /// Once for each version. Without permission the menu says it alone.
    private func tell(_ version: String) async {
        guard Bundle.main.bundleIdentifier == "hu.hidden.macremotescreen",
              UserDefaults.standard.string(forKey: Self.toldKey) != version else { return }
        let center = UNUserNotificationCenter.current()
        guard (try? await center.requestAuthorization(options: [.alert])) == true else { return }
        let c = UNMutableNotificationContent()
        c.title = "MacRemoteScreen \(version) is available"
        c.body = "You have \(AppVersion.version). Click to see what is new and download it."
        if (try? await center.add(UNNotificationRequest(identifier: "update", content: c, trigger: nil))) != nil {
            UserDefaults.standard.set(version, forKey: Self.toldKey)
        }
    }
}

extension Updates: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        await open()
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async
        -> UNNotificationPresentationOptions { .banner }
}
