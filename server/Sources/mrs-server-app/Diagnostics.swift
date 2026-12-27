import Foundation

/// The app's own recent events, kept in a bounded in-memory ring.
///
/// There is nowhere for these to go on disk. The app is a menu bar agent
/// assembled by server/build-app.sh and launched from Finder, so launchd owns
/// its stdout and every `[stream] ...` line the library prints goes to
/// /dev/null. That is the whole reason "Copy Diagnostics" reconstructs state
/// from the live objects rather than quoting a log: there is no log to quote.
///
/// Bounded on purpose. This is a ring, not a journal, and it exists to answer
/// "what happened in the last few minutes" - which is the only question a menu
/// bar utility can usefully answer after the fact.
@MainActor
final class Diagnostics {
    static let shared = Diagnostics()

    /// How many lines to keep. Enough to cover a sleep/wake cycle or a
    /// stop/start pair with room to spare, small enough that it can never be
    /// the reason the app is heavy.
    private let limit = 200

    private(set) var entries: [String] = []

    private static let stamp: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        return f
    }()

    /// Record an event. Stamped, so the lines line up with what was on screen
    /// when it happened rather than with when the menu was copied.
    func add(_ message: String) {
        entries.append("\(Self.stamp.string(from: Date()))  \(message)")
        if entries.count > limit {
            entries.removeFirst(entries.count - limit)
        }
    }

    /// Record an event and also write it to stdout, so a launch from a terminal
    /// - which is how this app gets debugged - still shows the same history
    /// the menu offers.
    func note(_ message: String) {
        add(message)
        print("[app] \(message)")
    }
}