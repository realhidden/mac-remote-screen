//
//  AdaptiveQuality.swift
//  MRSServerPayload
//
//  Adjusts the encoder's bitrate from what the client says it can actually
//  decode, using the control channel that TCPBroadcaster's receive loop opened.
//
//  Why this shape and not an obvious one: docs/PERF-BRIEF.md records having
//  been talked out of adaptive bitrate as the *first* fix, and the reasoning
//  was that the decoder was never the problem. That turned out to be right -
//  the 108.9 ms/frame figure came from a benchmark reading the wrong header,
//  and real decode is ~1.3 ms. So this is deliberately not the first thing that
//  should have been built, and it is still not: what it reacts to is the
//  client's measured rate, which is a symptom of the whole delivery path
//  rather than of the decoder.
//
//  Two properties make it safe to leave running:
//  - It only ever moves in small steps and only after sustained evidence. A
//    single slow frame is noise, not a signal.
//  - It has a floor and a ceiling, and it will not chase a number above the
//    configured bitrate. The user's setting is the ceiling, not a starting
//  point to be overridden upwards.
//
//  The most likely reason to need this is not decode at all: it is a client
//  that cannot drain frames fast enough over a 1 GbE cable, or a framebuffer
//  that cannot be written fast enough on the appliance. Both look identical
//  from here - the client reports a low rate - and both are fixed by sending
//  less, which is what this does.
//

import Foundation

/// Whether a client is falling behind the stream it is being sent.
///
/// Compared with what was *sent*, never with a fixed target: ScreenCaptureKit
/// only produces frames when the screen changes, so a client on an idle desktop
/// reports a low rate while keeping up perfectly. The governor used to compare
/// against a flat 24 fps, which the capture never reaches on a mostly static
/// screen - so it stepped the bitrate down to the floor and left it there
/// (observed: 400 kbps for hours, i.e. mush).
public enum RateSignal {
    public static func isBehind(clientFPS: Double, sentFPS: Double) -> Bool {
        // Too little traffic to judge; and a client in the middle of connecting
        // reports 0, which is not the link's fault.
        guard sentFPS >= 5, clientFPS >= 0.5 else { return false }
        return clientFPS < sentFPS * 0.7 && sentFPS - clientFPS >= 3
    }
}

/// Watches client-reported frame rates and nudges the bitrate.
public final class AdaptiveQuality {
    /// Below this, everything the client reports is ignored: it is either not
    /// streaming yet or is measuring a stop event, and reacting to either
    /// would drop the bitrate for no reason.
    public static let minimumUsableFPS = 5.0

    /// Consecutive seconds below target before acting. One slow second happens
    /// for reasons that have nothing to do with bandwidth.
    public static let samplesBeforeActing = 3

    /// Fraction of the ceiling to move by. Small on purpose: this is a
    /// governor, not a controller.
    public static let stepDownFraction = 0.20
    public static let stepUpFraction = 0.10

    /// What the user asked for. This is a ceiling, never exceeded.
    public let ceiling: Int

    /// Lowest we will go, so a struggling client cannot talk the encoder down
    /// to an unusable stream.
    public let floor: Int

    private var current: Int
    private var samplesBelow = 0
    private var samplesAbove = 0

    /// Last reported rate, for the UI.
    public private(set) var lastClientFPS: Double = 0
    /// Whether the governor has moved anything at all yet.
    public private(set) var adjusted = false

    public init(ceiling: Int) {
        self.ceiling = max(1, ceiling)
        self.current = ceiling
        // 25% of the ceiling, floored at 400 kbps: below that a 1366x768
        // desktop turns to mush and there is no point going further.
        self.floor = max(400_000, ceiling / 4)
    }

    public var bitrate: Int { current }

    /// Feed one client report. Returns a new bitrate when the governor wants a
    /// change, otherwise nil.
    public func report(clientFPS: Double, sentFPS: Double) -> Int? {
        lastClientFPS = clientFPS

        // Only one client can drive this. With several connected, the slowest
        // one dictates: the whole point is that somebody is not keeping up.
        guard clientFPS >= Self.minimumUsableFPS || sentFPS < 5 else {
            samplesBelow = 0
            samplesAbove = 0
            return nil
        }

        if RateSignal.isBehind(clientFPS: clientFPS, sentFPS: sentFPS) {
            samplesAbove = 0
            samplesBelow += 1
        } else {
            samplesBelow = 0
            samplesAbove += 1
        }

        if samplesBelow >= Self.samplesBeforeActing {
            samplesBelow = 0
            return step(down: true)
        }
        // Recovery is slower than reaction, and needs more evidence: a client
        // that briefly exceeds target should not cause the encoder to climb
        // back and start oscillating.
        if samplesAbove >= Self.samplesBeforeActing * 2 {
            samplesAbove = 0
            return step(down: false)
        }
        return nil
    }

    private func step(down: Bool) -> Int? {
        let delta = down
            ? Int(Double(current) * Self.stepDownFraction)
            : Int(Double(current) * Self.stepUpFraction)

        let wanted = down ? current - delta : current + delta
        let clamped = min(max(wanted, floor), ceiling)
        guard clamped != current else {
            // Already at a bound. Nothing to do, and saying so once is more
            // useful than retrying every second forever.
            if (down && current <= floor) || (!down && current >= ceiling) {
                print("[adaptive] at the \(down ? "floor" : "ceiling") "
                      + "(\(current / 1000)kbps); not moving")
            }
            return nil
        }
        current = clamped
        adjusted = true
        print("[adaptive] client at \(String(format: "%.1f", lastClientFPS)) fps; "
              + "bitrate -> \(clamped / 1000)kbps")
        return clamped
    }
}
