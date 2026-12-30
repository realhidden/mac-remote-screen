import Foundation

/// What a client can say to the server, from a control record it sent back. Shared by the
/// broadcast listener (`TCPBroadcaster`) and by pushed sessions (the app's `DisplaySession`),
/// which used to have no return channel at all.
public enum ClientMessage {
    /// "Still here". Proves the link works in both directions.
    case keepalive
    /// The client's measured presented rate, frames per second.
    case clientFPS(Double)
    /// The client has decoded every frame up to this `ts_ms` (see FrameWindow.swift).
    case frameAck(UInt32)
    /// A software brightness for the streamed picture, 0.0 ... 2.0 (see Brightness.swift).
    case brightness(Double)
    /// Keyboard / pointer input for the machine being mirrored (see InputInjector.swift).
    case input([InputEvent])
    /// Microphone sound from the screen: s16le, 48 kHz, mono (see AudioBridge.swift).
    case mic([UInt8])
    /// The screen has a slow CPU: send what is easy to decode.
    case slow
    /// Which sound the screen has a use for: `Wire.sound...` bits.
    case sound(UInt8)
    /// A record type this build does not understand.
    case unhandled(flags: UInt8)

    /// Decode one control record's flags + payload.
    public static func decode(flags: UInt8, payload: [UInt8]) -> ClientMessage {
        func u64() -> UInt64 {
            var bits: UInt64 = 0
            for byte in payload.prefix(8) { bits = (bits << 8) | UInt64(byte) }
            return bits
        }
        if flags & Wire.flagUnchanged != 0 && payload.isEmpty { return .keepalive }
        if flags == Wire.flagSlow, payload.isEmpty { return .slow }
        if flags == Wire.flagSound, payload.count == 1 { return .sound(payload[0]) }
        if flags & Wire.flagFrameAck != 0, payload.count == 8 { return .frameAck(UInt32(truncatingIfNeeded: u64())) }
        if flags & Wire.flagClientFPS != 0, payload.count == 8 { return .clientFPS(Double(u64()) / 1000.0) }
        if flags & Wire.flagBrightness != 0, payload.count == 8 { return .brightness(Double(u64()) / 1000.0) }
        if flags & Wire.flagInput != 0 { return .input(decodeInputEvents(payload)) }
        return .unhandled(flags: flags)
    }
}

/// Reassembles control records from a byte stream, one connection's worth of state.
public struct ControlRecordParser {
    private var buffer: [UInt8] = []

    public init() {}

    /// Append received bytes and return every complete message. A partial record waits for
    /// the rest; a malformed stream (frame magic, absurd length) is dropped and reported by
    /// returning `nil` so the caller can log it.
    public mutating func feed(_ data: Data) -> [ClientMessage]? {
        buffer.append(contentsOf: data)
        var out: [ClientMessage] = []
        var index = 0
        while index + Wire.frameHeaderLen <= buffer.count {
            let magic = buffer[index]
            guard magic == Wire.controlMagic || magic == AudioWire.magic else { buffer.removeAll(); return nil }
            let flags = buffer[index + 1]
            let length = Int(buffer[index + 6]) << 24 | Int(buffer[index + 7]) << 16
                       | Int(buffer[index + 8]) << 8 | Int(buffer[index + 9])
            guard length <= 4096 else { buffer.removeAll(); return nil }
            let total = Wire.frameHeaderLen + length
            guard index + total <= buffer.count else { break }
            let payload = Array(buffer[(index + Wire.frameHeaderLen)..<(index + total)])
            out.append(magic == AudioWire.magic ? .mic(payload) : .decode(flags: flags, payload: payload))
            index += total
        }
        buffer.removeFirst(index)
        return out
    }
}
