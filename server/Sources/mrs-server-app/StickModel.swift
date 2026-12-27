import StickWriter
import SwiftUI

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
    @Published private(set) var state = State.idle
    private var task: Task<Void, Never>?

    var stick: Stick? { sticks.first { $0.id == selected } }
    var busy: Bool { task != nil }

    /// Why it cannot start yet, or nil.
    var problem: String? {
        if stick == nil { return "Choose a USB stick." }
        return SetupModel.shared.problem
    }

    /// Keeps the list of sticks fresh while the page is open.
    func watch() async {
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
        let wanted = SetupModel.shared.wanted
        state = .working("Starting…", nil)
        task = Task {
            do {
                let setup = try await wanted.setup { what in Task { @MainActor in self.show(what, nil) } }
                try Task.checkCancellation()
                show("Waiting for macOS to allow it…", nil)
                try await StickWriter(stick).write(
                    image: system ? Self.image : nil, imageSize: Self.imageSize,
                    setup: setup
                ) { step in
                    Task { @MainActor in
                        switch step {
                        case .writing(let p): self.show("Writing…", p)
                        case .checking(let p): self.show("Checking…", p)
                        case .finishing: self.show("Finishing…", nil)
                        }
                    }
                }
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
}
