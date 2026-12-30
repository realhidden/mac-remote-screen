import Foundation

/// Wire protocol constants (mirrors common/src/lib.rs).
public enum Wire {
    public static let protocolMagic: [UInt8] = [0x4D, 0x52, 0x53, 0x31] // "MRS1"
    public static let frameMagic: UInt8 = 0x46 // 'F'
    public static let controlMagic: UInt8 = 0x45 // 'E'
    public static let flagKeyframe: UInt8 = 0x01
    public static let flagFinal: UInt8 = 0x02
    /// Client -> server only, no payload, first on a connection: the screen has a slow CPU and wants
    /// the stream that takes little decoding.
    public static let flagSlow: UInt8 = 0x01
    /// Client -> server only, one payload byte of `sound...` bits, at connect and on every change:
    /// which sound the screen has a use for. One that never says gets PCM.
    public static let flagSound: UInt8 = 0x02
    public static let soundOn: UInt8 = 1    // not muted
    public static let soundAdpcm: UInt8 = 2 // understands compressed sound
    public static let flagEndOfStream: UInt8 = 0x04
    public static let flagUnchanged: UInt8 = 0x08
    /// Client -> server only: a measured client FPS, as a u64 BE of
    /// millifps, so 30.5 fps travels as 30500. First input to any adaptive
    /// decision, and the reason the receive loop exists at all.
    public static let flagClientFPS: UInt8 = 0x10
    /// Client -> server only: a software brightness for the streamed image, as a
    /// u64 BE of thousandths, so 0.625 travels as 625 and 1.0 as 1000.
    ///
    /// Thousandths rather than a byte, for the same reason the FPS report is
    /// millifps: a 0-2000 range does not divide into 256 steps a user could tell
    /// apart. Unlike a hardware backlight this needs no second TCC grant and no
    /// IOKit call, because it is a table applied to pixels the server already
    /// owns - see Brightness.swift for why there is no other option on the
    /// virtual display.
    public static let flagBrightness: UInt8 = 0x20
    /// Client -> server only: a batch of input events (keyboard, touchpad,
    /// mouse). Payload format is in common/src/input.rs. Honoured only for a
    /// `mode=clone` stream.
    public static let flagInput: UInt8 = 0x40
    /// Client -> server only: the screen has decoded every frame up to this one, as a u64 BE
    /// holding the frame's `ts_ms`. Sent once per decoded frame; see FrameWindow.swift.
    public static let flagFrameAck: UInt8 = 0x80
    /// Server -> client only, on a control record: the stream now mirrors (clones) a real
    /// display, so the client's input may drive this Mac. Sent at connect and on every change.
    public static let flagModeClone: UInt8 = 0x10
    /// Server -> client only: the stream is an extended (virtual) display; input is ignored.
    public static let flagModeExtended: UInt8 = 0x20
    /// Server -> client only: what this Mac wants captured now, one byte of `want...` bits.
    public static let flagWant: UInt8 = 0x40
    public static let wantMic: UInt8 = 1
    public static let frameHeaderLen = 10 // 1 + 1 + 4 + 4
}

/// Append a UInt32 in big-endian to a byte array.
public func appendBE32(_ value: UInt32, to out: inout [UInt8]) {
    out.append(UInt8(value >> 24))
    out.append(UInt8((value >> 16) & 0xFF))
    out.append(UInt8((value >> 8) & 0xFF))
    out.append(UInt8(value & 0xFF))
}

/// Build the handshake preamble: magic + "\n" + header lines + blank line.
///
/// `mode` is `clone` when the stream mirrors a real display (so the client's
/// input may drive this Mac) and `extended` for a virtual display.
public func buildHandshake(res: String, fps: UInt, kind: String, codec: String,
                           mode: String = "extended", audio: Bool = false, mic: Bool = false,
                           micOnDemand: Bool = false, cameraToken: String? = nil,
                           pointerPermille: Int? = nil) -> [UInt8] {
    var out = Wire.protocolMagic
    out += Array("\nres=".utf8) + Array(res.utf8)
    out += Array("\nfps=".utf8) + Array(fps.description.utf8)
    out += Array("\nkind=".utf8) + Array(kind.utf8)
    out += Array("\ncodec=".utf8) + Array(codec.utf8)
    out += Array("\nmode=".utf8) + Array(mode.utf8)
    // Offered whatever the mode is: the client only uses them while the stream is a clone, and a
    // microphone on demand while a `flagWant` record asks for it.
    if audio { out += Array("\naudio=\(AudioWire.format)".utf8) }
    if mic { out += Array("\nmic=\(AudioWire.format)".utf8) }
    if mic && micOnDemand { out += Array("\nondemand=1".utf8) }
    if let t = cameraToken { out += Array("\ncam=\(t)".utf8) }
    // The screen's pointer speed (x1000), when the Mac app sets one; absent = the screen's own.
    if let p = pointerPermille { out += Array("\npointer=\(p)".utf8) }
    out += Array("\n\n".utf8)
    return out
}

/// Encode a single frame record: magic + flags + ts_ms(BE) + len(BE) + payload.
public func encodeFrame(flags: UInt8, tsMs: UInt32, payload: [UInt8]) -> [UInt8] {
    var out = [UInt8]()
    out.reserveCapacity(Wire.frameHeaderLen + payload.count)
    out.append(Wire.frameMagic)
    out.append(flags)
    appendBE32(tsMs, to: &out)
    appendBE32(UInt32(payload.count), to: &out)
    out += payload
    return out
}

/// Control record (end-of-stream / flush).
public func encodeControl(flags: UInt8, tsMs: UInt32, payload: [UInt8] = []) -> [UInt8] {
    var out = [UInt8]()
    out.append(Wire.controlMagic)
    out.append(flags)
    appendBE32(tsMs, to: &out)
    appendBE32(UInt32(payload.count), to: &out)
    out += payload
    return out
}
