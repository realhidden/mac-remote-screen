import Foundation

/// Which build this is, from the keys server/build-app.sh writes into Info.plist.
enum AppVersion {
    static let version = value("CFBundleShortVersionString") ?? "dev"
    static let built = value("MRSBuildDate") ?? "unknown"
    /// The commit, with a "+" when the server sources had uncommitted changes.
    static let commit = value("MRSCommit") ?? "unknown"

    static let summary = "Version \(version) (\(commit)), built \(built)"

    private static func value(_ key: String) -> String? {
        Bundle.main.object(forInfoDictionaryKey: key) as? String
    }
}
