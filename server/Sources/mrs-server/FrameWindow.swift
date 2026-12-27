import Foundation

/// How many encoded frames may be on their way to a screen, or still decoding there.
///
/// A slow screen (the 2006 MacBook decodes a busy 1280x800 frame in 60-130 ms) cannot keep up
/// with what capture delivers. Whatever it cannot take queues in TCP and is shown seconds late,
/// and following its frame rate does not help: matching rates leaves a backlog that already
/// exists exactly where it is. So the screen acknowledges every frame it has decoded
/// (`Wire.flagFrameAck`) and capture is not encoded while `limit` frames are unacknowledged.
/// The skipping happens before the encoder, so the stream stays self-consistent (see
/// `StreamServer.submit` for why dropping encoded frames is not an option), and the delay is
/// bounded to about `limit` frames however slow the screen is.
///
/// A fast screen on WiFi meets that limit too: a radio that stalls for 30 ms holds two frames, and
/// the picture stutters for no reason, because all of them arrive in one burst a moment later. So up
/// to `burst` frames may be out, the oldest no older than `burstAge`, but only for a screen that
/// decodes well within a frame time: with frames waiting there, the time from one acknowledgement
/// to the next is its decoding time. For a slow one more frames would only be more delay.
///
/// A screen that never acknowledges (an older build) is never throttled. One that stops
/// acknowledging mid-stream gets a single frame after `staleAfter`, the next after twice that and so
/// on, so a lost acknowledgement can delay the picture but never freeze it. What is on its way still
/// counts: forgetting it added frames every second to a queue a bad WiFi link was not emptying, and
/// the picture came 90 s late.
public struct FrameWindow {
    public let limit: Int
    public let burst: Int
    public let burstAge: TimeInterval
    public let staleAfter: TimeInterval
    private var unacked: [(ts: UInt32, at: Date)] = []
    /// Recent times between acknowledgements while frames were waiting.
    private var decodes: [TimeInterval] = []
    private var acking = false
    /// Before the first acknowledgement. A screen that is just starting takes seconds to decode anything,
    /// and what was sent meanwhile it shows late: 20 s of it on an iMac G4. One that has not answered for
    /// `silence` never will and gets everything.
    private var firstSentAt: Date?
    private var lastSentAt = Date.distantPast
    private static let silence = 15.0
    private var lastAckAt = Date.distantPast
    private var patience: TimeInterval
    private static let maxPatience = 8.0

    public init(limit: Int = 2, burst: Int = 5, burstAge: TimeInterval = 0.06, staleAfter: TimeInterval = 1.0) {
        self.limit = limit
        self.burst = burst
        self.burstAge = burstAge
        self.staleAfter = staleAfter
        patience = staleAfter
    }

    /// A frame with this timestamp went out.
    public mutating func didSend(ts: UInt32, now: Date = Date()) {
        if acking { unacked.append((ts, now)) }
        if firstSentAt == nil { firstSentAt = now }
        lastSentAt = now
    }

    /// The screen has decoded everything up to and including `ts`.
    public mutating func didAck(ts: UInt32, now: Date = Date()) {
        acking = true
        if let frame = unacked.first(where: { $0.ts == ts }), frame.at < lastAckAt {
            decodes.append(now.timeIntervalSince(lastAckAt))
            if decodes.count > 15 { decodes.removeFirst() }
        }
        lastAckAt = now
        patience = staleAfter
        unacked.removeAll { $0.ts <= ts }
    }

    private var decodesFast: Bool {
        decodes.count >= 3 && decodes.sorted()[decodes.count / 2] < 0.013
    }

    /// May the next captured frame go to the encoder?
    public mutating func isOpen(now: Date = Date()) -> Bool {
        if !acking, let firstSentAt, now.timeIntervalSince(firstSentAt) < Self.silence {
            return now.timeIntervalSince(lastSentAt) > 0.5
        }
        guard acking, unacked.count >= limit else { return true }
        if unacked.count < burst, decodesFast, now.timeIntervalSince(unacked[0].at) < burstAge { return true }
        if now.timeIntervalSince(max(lastAckAt, lastSentAt)) > patience {
            patience = min(patience * 2, Self.maxPatience)
            lastSentAt = now // it is encoded and sent a moment later
            return true
        }
        return false
    }
}
