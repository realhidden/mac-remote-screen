//! Wire protocol for macRemoteScreen (v0).
//!
//! A small, binary, connection-oriented stream over TCP. View-only: server -> client.
//! No authentication, no encryption (trusted LAN, by design).
//!
//! Layout:
//!   handshake  : magic "MRS1" + "\n", then metadata header lines ending with a blank
//!                line "...\n\r\n", then the media stream.
//!   media      : repeated frames:
//!                  magic  'F'  (1 byte)
//!                  flags  (1 byte)   bit0 = keyframe, bit1 = final
//!                  ts_ms  (u32 BE)   wall-clock ms timestamp
//!                  len    (u32 BE)   payload length
//!                  payload (len)     H.264 Annex-B NAL units
//!
//! See DESIGN.md for the rationale.

const fn magic_bytes() -> [u8; 4] {
    [b'M', b'R', b'S', b'1']
}

/// The frame magic byte that begins every media-frame record.
pub const FRAME_MAGIC: u8 = b'F';
/// Reserved for the (optional) end-of-stream / flush control record.
pub const CONTROL_MAGIC: u8 = b'E';

/// An audio record: same 10-byte header as a frame (flags 0, ts_ms, len), payload is raw PCM.
/// Server -> client carries the Mac's sound (the client plays it), client -> server carries the
/// client's microphone. Both directions exist only on a `mode=clone` stream whose handshake
/// offered them (`txt::AUDIO` / `txt::MIC`): the extra screen is a stand-in for the machine's own
/// display, so its speakers and microphone stand in for the Mac's.
pub const AUDIO_MAGIC: u8 = b'A';
/// The only PCM format on the wire: signed 16-bit little-endian, 48 kHz. Stereo for the speakers,
/// mono for the microphone. The speakers' may come compressed, see `adpcm`: for a slow CPU the
/// packets of raw sound (1.5 Mbit/s) are more work than taking it apart.
pub mod audio {
    pub const RATE: u32 = 48_000;
    pub const SPEAKER_CHANNELS: u16 = 2;
    pub const MIC_CHANNELS: u16 = 1;
    /// Handshake value for both `audio=` and `mic=`.
    pub const FORMAT: &str = "s16le48000";
    /// Bytes per 10 ms of one channel; records carry a whole number of these (never more than 4096).
    pub const CHUNK_MS: usize = 10;
    /// Largest audio payload either side accepts.
    pub const MAX_PAYLOAD: usize = 4096;
    /// In the flags of an audio record: the payload is `adpcm`, not PCM.
    pub const FLAG_ADPCM: u8 = 0x01;
}

/// Stereo sound at a quarter of the size, IMA ADPCM with a multiplication instead of its three
/// rounded additions. The Mac's half is `Adpcm` in server/Sources/mrs-server/AudioBridge.swift.
///
/// A record: for left and right the first sample (s16 BE), the step's index and a zero; then one
/// byte a frame, left in the low half. So each can be taken apart without the one before.
pub mod adpcm {
    const STEP: [i32; 89] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97,
        107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
        876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428,
        4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350,
        22385, 24623, 27086, 29794, 32767,
    ];
    const NEXT: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

    /// Stereo samples. None from a record too short to be one.
    pub fn decode(record: &[u8]) -> Vec<i16> {
        if record.len() < 8 {
            return Vec::new();
        }
        let (head, body) = record.split_at(8);
        let start = |h: &[u8]| (i16::from_be_bytes([h[0], h[1]]) as i32, h[2].min(88) as i32);
        let (mut left, mut right) = (start(&head[..4]), start(&head[4..]));
        let next = |(v, i): &mut (i32, i32), code: u8| {
            let d = ((2 * (code as i32 & 7) + 1) * STEP[*i as usize]) >> 3;
            *v = (if code & 8 != 0 { *v - d } else { *v + d }).clamp(-32768, 32767);
            *i = (*i + NEXT[code as usize & 7]).clamp(0, 88);
            *v as i16
        };
        let mut out = vec![0; body.len() * 2];
        for (f, &b) in out.chunks_exact_mut(2).zip(body) {
            f[0] = next(&mut left, b & 15);
            f[1] = next(&mut right, b >> 4);
        }
        out
    }
}

/// Per-frame flags. `0x01` = keyframe (IDR / independently decodable).
/// `0x02` = final frame of the current pipeline segment.
pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_FINAL: u8 = 0x02;
/// Client -> server only, no payload, first on a connection: decoding is hard work here, send the
/// stream that takes little of it. (The same bit is `FLAG_KEYFRAME` in the other direction.)
pub const FLAG_SLOW: u8 = 0x01;
/// Client -> server only, one payload byte, first on a connection and whenever it changes: which
/// sound the screen has a use for. `SOUND_ON`: any at all (not muted). `SOUND_ADPCM`: it knows `adpcm`.
/// A client that never says it gets PCM. (The same bit is `FLAG_FINAL` in the other direction.)
pub const FLAG_SOUND: u8 = 0x02;
pub const SOUND_ON: u8 = 1;
pub const SOUND_ADPCM: u8 = 2;
/// Set on a control record to say the server is stopping on purpose, so the
/// client can report that instead of sitting on a dead socket until its read
/// timeout fires.
pub const FLAG_END_OF_STREAM: u8 = 0x04;
/// Set on a control record to say "still here, nothing changed". Keeps the
/// connection warm without spending a whole keyframe on a static screen.
pub const FLAG_UNCHANGED: u8 = 0x08;

/// Client -> server only: a measured client rate, u64 BE of millifps.
///
/// The Mac side reads this in TCPBroadcaster's receive loop. It is the first
/// thing to travel in the reverse direction, and the reason that loop exists:
/// until it was added the socket was write-only and the client could not say
/// anything at all.
pub const FLAG_CLIENT_FPS: u8 = 0x10;

/// Client -> server only: a software brightness for the streamed image, u64 BE
/// of thousandths, so 0.625 travels as 625 and 1.0 as 1000.
///
/// Thousandths for the same reason the FPS report is millifps: a 0-1 double
/// across a whole byte gives 256 steps a user cannot tell apart.
///
/// This dims the *pixels the server sends*, not any display backlight. The
/// display being captured is a `CGVirtualDisplay` with no backlight and no
/// IOKit node, so there is nothing else on the server to aim this at - see
/// server/Sources/mrs-server/Brightness.swift. It is deliberately separate from
/// the appliance's own panel backlight, which is a different mechanism
/// entirely; see `client/src/source/remote.rs` for why both exist.
pub const FLAG_BRIGHTNESS: u8 = 0x20;

/// Client -> server only: every frame up to this one has been decoded, u64 BE of the
/// frame's `ts_ms`. Sent once per decoded frame. The Mac stops feeding its encoder while
/// two frames are unacknowledged, which bounds the delay on a screen that decodes slower
/// than the Mac captures (server/Sources/mrs-server/FrameWindow.swift). 0x40 is input.
pub const FLAG_FRAME_ACK: u8 = 0x80;

/// Server -> client only, on a control record: the stream is now a mirror (clone) of a real
/// display, so the client's input may drive that Mac. Sent at the start and whenever it changes.
pub const FLAG_MODE_CLONE: u8 = 0x10;
/// Server -> client only: the stream is an extended (virtual) display; input is not forwarded.
pub const FLAG_MODE_EXTENDED: u8 = 0x20;

/// Client -> server only: a batch of input events (keyboard, touchpad, mouse)
/// for the machine being shown. Payload is a sequence of `input::Event`
/// records, at most 4096 bytes. Only sent when the handshake said `mode=clone`;
/// a server ignores it otherwise. See `input`.
pub const FLAG_INPUT: u8 = 0x40;

/// Control record, server -> client only: what the Mac wants captured now. One payload byte,
/// `WANT_MIC` or 0. (The same bit is `FLAG_INPUT` in the other direction.)
pub const FLAG_WANT: u8 = 0x40;
pub const WANT_MIC: u8 = 1;

/// The camera has a connection of its own, so its pictures do not hold up input and acks.
/// The Mac dials the push port + `PORT_OFFSET` while an app wants the camera and sends `HELLO` and
/// the token from its stream's handshake; the client answers with frame records of Annex B H.264,
/// the first one a keyframe. `FLAG_END_OF_STREAM` says there is no camera. Closing the connection turns it off.
pub mod camera {
    pub const PORT_OFFSET: u16 = 2;
    pub const HELLO: &[u8; 4] = b"MRSC";
    /// Hex digits.
    pub const TOKEN_LEN: usize = 32;
}

/// The protocol handshake magic, as bytes. Sent once at connection open.
pub fn protocol_magic() -> [u8; 4] {
    magic_bytes()
}

/// Metadata keys understood by peers.
#[allow(missing_docs)]
pub mod txt {
    pub const HOST: &str = "host";
    pub const PORT: &str = "port";
    pub const RES: &str = "res"; // "WxH"
    pub const FPS: &str = "fps";
    pub const KIND: &str = "kind"; // "screen" | "window"
    pub const CODEC: &str = "codec"; // "h264-annexb"
    /// `clone`: the stream is a mirror of a real display, so input from the
    /// client drives that machine. `extended` (default when absent): a virtual
    /// display the client merely shows; input is not forwarded.
    pub const MODE: &str = "mode";
    /// Server -> client: the Mac streams its sound as `audio::FORMAT` stereo (clone mode only).
    pub const AUDIO: &str = "audio";
    /// Server -> client: the Mac accepts the client's microphone as `audio::FORMAT` mono.
    pub const MIC: &str = "mic";
    /// Server -> client, `1`: capture the microphone only while a `FLAG_WANT` record says so, and
    /// then in any mode. Without it the microphone runs for as long as the stream is a clone.
    pub const ON_DEMAND: &str = "ondemand";
    /// Server -> client: the token that opens the camera of this machine (see `camera`).
    pub const CAM: &str = "cam";
}

pub mod input;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags(pub u8);

impl Flags {
    pub const NONE: Flags = Flags(0);
    pub fn is_keyframe(&self) -> bool {
        self.0 & FLAG_KEYFRAME != 0
    }
    pub fn is_final(&self) -> bool {
        self.0 & FLAG_FINAL != 0
    }
    pub fn is_end_of_stream(&self) -> bool {
        self.0 & FLAG_END_OF_STREAM != 0
    }
    pub fn is_unchanged(&self) -> bool {
        self.0 & FLAG_UNCHANGED != 0
    }
    pub fn keyframe() -> Flags {
        Flags(FLAG_KEYFRAME)
    }
    pub fn with(mut self, on: bool, bit: u8) -> Self {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
        self
    }
}

/// A single encoded media frame as it appears on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub flags: Flags,
    pub ts_ms: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(flags: Flags, ts_ms: u32, payload: Vec<u8>) -> Self {
        Frame {
            flags,
            ts_ms,
            payload,
        }
    }

    /// Serialize to wire bytes.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(FRAME_MAGIC);
        out.push(self.flags.0);
        out.extend_from_slice(&self.ts_ms.to_be_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.payload);
    }

    /// Encode and return a fresh Vec.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(10 + self.payload.len());
        self.encode(&mut v);
        v
    }
}

/// A decoded-but-not-consumed frame header, enough to know how many bytes to read.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FrameHeader {
    pub magic: u8,
    pub flags: Flags,
    pub ts_ms: u32,
    pub len: u32,
}

/// The 7-byte media-frame header length (magic + flags + ts + len).
pub const FRAME_HEADER_LEN: usize = 1 + 1 + 4 + 4;

/// Peek a frame header from `buf`'s front. Returns `Ok(Some(hdr))` if a full header is
/// present, `Ok(None)` if we need more bytes, `Err` on a magic mismatch. Payload is **not**
/// consumed. The caller must then advance `buf` by `FRAME_HEADER_LEN + len`.
pub fn peek_frame_header(buf: &[u8]) -> Result<Option<FrameHeader>, &'static str> {
    if buf.len() < FRAME_HEADER_LEN {
        return Ok(None);
    }
    let magic = buf[0];
    if magic != FRAME_MAGIC && magic != CONTROL_MAGIC && magic != AUDIO_MAGIC {
        return Err("bad frame magic");
    }
    let flags = Flags(buf[1]);
    let ts_ms = u32::from_be_bytes(buf[2..6].try_into().unwrap());
    let len = u32::from_be_bytes(buf[6..10].try_into().unwrap());
    Ok(Some(FrameHeader {
        magic,
        flags,
        ts_ms,
        len,
    }))
}

/// Build the handshake header bytes for a stream. `res` is "WxH", `fps` in f/s.
/// Returns the full preamble: magic + header lines, terminated by a blank line.
pub fn build_handshake(res: &str, fps: u64, kind: &str, codec: &str) -> Vec<u8> {
    let mut s: Vec<u8> = protocol_magic().to_vec();
    s.extend_from_slice(b"\nres=");
    s.extend_from_slice(res.as_bytes());
    s.extend_from_slice(b"\nfps=");
    s.extend_from_slice(fps.to_string().as_bytes());
    s.extend_from_slice(b"\nkind=");
    s.extend_from_slice(kind.as_bytes());
    s.extend_from_slice(b"\ncodec=");
    s.extend_from_slice(codec.as_bytes());
    s.extend_from_slice(b"\n\n"); // blank line terminates headers
    s
}

/// Parse a handshake preamble (magic + header lines + blank line) into a map.
/// `input` must contain the full preamble. Returns the key/value map.
pub fn parse_handshake(
    input: &[u8],
) -> Result<std::collections::BTreeMap<String, String>, &'static str> {
    if &input[0..4] != &protocol_magic() {
        return Err("bad magic");
    }
    let rest = &input[4..];
    // Find a blank line: two consecutive '\n'.
    let mut end = None;
    for i in 0..rest.len().saturating_sub(1) {
        if rest[i] == b'\n' && rest[i + 1] == b'\n' {
            end = Some(i + 2);
            break;
        }
    }
    let end = end.ok_or("no header terminator (blank line)")?;
    let text = String::from_utf8_lossy(&rest[..end - 2]);
    let mut map = std::collections::BTreeMap::new();
    for line in text.split('\n') {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a control record the way the server does, byte for byte. The
    /// Rust side only ever decodes these, so the encoder lives in Swift; this
    /// keeps the two in step.
    fn control_record(flags: u8) -> Vec<u8> {
        let mut v = vec![CONTROL_MAGIC, flags];
        v.extend_from_slice(&0u32.to_be_bytes()); // ts_ms
        v.extend_from_slice(&0u32.to_be_bytes()); // len
        v
    }

    #[test]
    fn frame_roundtrip() {
        let f = Frame::new(Flags::keyframe(), 1234, vec![1, 2, 3, 4, 5]);
        let bytes = f.to_vec();
        let hdr = peek_frame_header(&bytes).unwrap().expect("hdr");
        assert_eq!(hdr.magic, FRAME_MAGIC);
        assert!(hdr.flags.is_keyframe());
        assert_eq!(hdr.ts_ms, 1234);
        assert_eq!(hdr.len as usize, 5);
        let payload = &bytes[FRAME_HEADER_LEN..];
        assert_eq!(payload, &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn header_needs_more_bytes() {
        assert!(peek_frame_header(&[0, 0, 0]).unwrap().is_none());
    }

    #[test]
    fn bad_magic_errors() {
        assert!(peek_frame_header(&[b'X', 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn handshake_roundtrip() {
        let hs = build_handshake("1920x1080", 30, "screen", "h264-annexb");
        let map = parse_handshake(&hs).unwrap();
        assert_eq!(map.get("res").map(String::as_str), Some("1920x1080"));
        assert_eq!(map.get("fps").map(String::as_str), Some("30"));
        assert_eq!(map.get("kind").map(String::as_str), Some("screen"));
        assert_eq!(map.get("codec").map(String::as_str), Some("h264-annexb"));
    }

    /// The two magics are what keep frames and control records apart, and the
    /// parser has to surface the difference for the caller to act on.
    #[test]
    fn control_record_is_not_a_frame() {
        let eos = control_record(FLAG_END_OF_STREAM);
        assert_eq!(eos.len(), FRAME_HEADER_LEN);
        assert_eq!(eos[0], CONTROL_MAGIC);
        assert_ne!(CONTROL_MAGIC, FRAME_MAGIC);
        // The parser accepts both magics on purpose and reports which it saw,
        // so the caller can branch on it rather than the magic being rejected.
        let hdr = peek_frame_header(&eos).unwrap().expect("hdr");
        assert_eq!(hdr.magic, CONTROL_MAGIC);
        assert!(hdr.flags.is_end_of_stream());
        assert_eq!(hdr.len, 0);
    }

    /// The keepalive ping is the same shape and must be ten bytes, because it
    /// replaces a keyframe on a static screen and that is the whole point.
    #[test]
    fn unchanged_ping_is_ten_bytes() {
        let ping = control_record(FLAG_UNCHANGED);
        assert_eq!(ping.len(), FRAME_HEADER_LEN);
        assert_eq!(ping[0], CONTROL_MAGIC);
        let f = Flags(ping[1]);
        assert!(f.is_unchanged());
        // Crucially not a shutdown: a static screen must not look like a stop.
        assert!(!f.is_end_of_stream());
        assert!(!f.is_keyframe());
    }
}

#[cfg(test)]
mod adpcm_tests {
    use super::adpcm::decode;

    /// The record server/Tests/BrightnessTests/AdpcmTests.swift makes.
    #[test]
    fn takes_apart_what_the_mac_makes() {
        let record = [
            0xdc, 0xd8, 0x00, 0x00, 0x7f, 0xff, 0x00, 0x00, 0x00, 0xf7, 0xf7, 0xf7,
            0xf7, 0x67, 0xf7, 0xf7, 0xf3, 0xf2, 0x63, 0xf4, 0xe4, 0x03, 0x83, 0x75,
            0xd3, 0x84, 0x03, 0x04,
        ];
        let want: [i16; 40] = [
            -9000, 32767, -8987, 32754, -8957, 32724, -8894, 32661, -8758, 32525,
            -8464, 32767, -7833, 32244, -6476, 31123, -5118, 28720, -4237, 23566,
            -3116, 32767, -1805, 13189, -218, -23186, 1275, -19091, 2633, -22815,
            4573, 27971, 6380, -17083, 8492, -21178, 10480, -17454, 12804, -14069,
        ];
        assert_eq!(decode(&record), want);
    }

    #[test]
    fn survives_rubbish() {
        assert!(decode(&[1; 7]).is_empty());
        for b in 0..=255u8 {
            assert_eq!(decode(&[b; 1032]).len(), 1024 * 2);
        }
    }
}
