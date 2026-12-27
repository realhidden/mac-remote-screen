import Foundation

/// Per-device preferences, remembered by the device's advertised name (its machine name, e.g.
/// "Green Leopard"). The service id changes with the address; the name is what a person
/// recognises, so that is the key.
struct DeviceSettings: Codable, Equatable {
    /// Turn this screen on by itself whenever it appears. Off by default: nothing creates a
    /// virtual display unless asked.
    var autoOn = false
    /// Let the screen's keyboard and trackpad drive this Mac while it mirrors a real display.
    var allowInput = true
    /// Reverse the screen's two-finger scroll (its trackpad's events are injected, so the Mac's
    /// "natural scrolling" setting does not reach them).
    var invertScroll = false
    /// The screen's pointer speed (x1000, 200-3000); 0 leaves it to the screen's own setting.
    var pointerPermille = 0
    /// While it mirrors a display: the Mac's sound plays from the screen's speakers.
    var audio = true
    /// The screen's microphone appears as an input on this Mac: "MRS Microphone" (MicDriver), or
    /// a loopback device while the screen mirrors a display.
    var mic = true
    /// The screen's camera appears as a camera on this Mac (needs the OBS virtual camera).
    var camera = true
    /// Part of the loopback output device's name; empty finds our driver, BlackHole and friends.
    var micDevice = ""
    var fps = 30
    var bitrate = 8_000_000

    init() {}

    /// Every key optional: a setting added later must not make the stored settings of every
    /// screen fail to decode (the synthesized decoder requires all keys, and a failed decode
    /// resets everything to defaults).
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = DeviceSettings()
        autoOn = try c.decodeIfPresent(Bool.self, forKey: .autoOn) ?? d.autoOn
        allowInput = try c.decodeIfPresent(Bool.self, forKey: .allowInput) ?? d.allowInput
        invertScroll = try c.decodeIfPresent(Bool.self, forKey: .invertScroll) ?? d.invertScroll
        pointerPermille = try c.decodeIfPresent(Int.self, forKey: .pointerPermille) ?? d.pointerPermille
        audio = try c.decodeIfPresent(Bool.self, forKey: .audio) ?? d.audio
        mic = try c.decodeIfPresent(Bool.self, forKey: .mic) ?? d.mic
        camera = try c.decodeIfPresent(Bool.self, forKey: .camera) ?? d.camera
        micDevice = try c.decodeIfPresent(String.self, forKey: .micDevice) ?? d.micDevice
        fps = try c.decodeIfPresent(Int.self, forKey: .fps) ?? d.fps
        bitrate = try c.decodeIfPresent(Int.self, forKey: .bitrate) ?? d.bitrate
    }
}

/// A screen added by address, for networks where Bonjour does not reach.
struct ManualDevice: Codable, Equatable, Identifiable {
    var host: String
    var port: UInt16
    var width: Int
    var height: Int
    var id: String { "manual-\(host):\(port)" }
}

@MainActor
final class DeviceStore: ObservableObject {
    @Published private(set) var settings: [String: DeviceSettings] = [:]
    @Published private(set) var manual: [ManualDevice] = []

    private let defaults: UserDefaults
    private let settingsKey = "mrs.deviceSettings.v1"
    private let manualKey = "mrs.manualDevices.v1"

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        if let data = defaults.data(forKey: settingsKey),
           let decoded = try? JSONDecoder().decode([String: DeviceSettings].self, from: data) {
            settings = decoded
        }
        if let data = defaults.data(forKey: manualKey),
           let decoded = try? JSONDecoder().decode([ManualDevice].self, from: data) {
            manual = decoded
        }
    }

    func settings(for name: String) -> DeviceSettings { settings[name] ?? DeviceSettings() }

    func update(_ name: String, _ change: (inout DeviceSettings) -> Void) {
        var s = settings(for: name)
        change(&s)
        settings[name] = s
        if let data = try? JSONEncoder().encode(settings) { defaults.set(data, forKey: settingsKey) }
    }

    func addManual(_ device: ManualDevice) {
        guard !manual.contains(where: { $0.id == device.id }) else { return }
        manual.append(device)
        persistManual()
    }

    func removeManual(_ device: ManualDevice) {
        manual.removeAll { $0.id == device.id }
        persistManual()
    }

    private func persistManual() {
        if let data = try? JSONEncoder().encode(manual) { defaults.set(data, forKey: manualKey) }
    }
}
