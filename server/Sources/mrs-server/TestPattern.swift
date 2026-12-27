import Foundation

/// Generates animated BGRA test-pattern frames.
///
/// Every pixel changes value on every frame, and that is the whole point.
///
/// The appliance is a panel that may sit powered for months, and a panel
/// that is fed a static image burns into it. The old pattern was animated
/// only in one small rectangle: 75% of the screen was fixed SMPTE colour
/// bars, untouched frame to frame. The bouncing rectangle and the pulse dot
/// kept it from looking frozen to a human watching it, and hid the problem
/// from us for the same reason.
///
/// So the moving element is no longer a decoration on top of a still image.
/// A diagonal gradient scrolls across the entire surface, the bars drift
/// sideways so their edges migrate, and a slow breath modulates everything.
/// No pixel holds its value for longer than one gradient wrap.
struct TestPatternGenerator {
    let width: Int
    let height: Int
    private var frameIndex: UInt64 = 0

    /// Gradient period in pixels. The pattern shifts by `shift` per frame, so
    /// a pixel's colour repeats every 256 frames: ~8.5s at 30fps. Short
    /// enough that no region is ever static for long.
    private static let gradientPeriod = 256

    init(width: Int, height: Int) {
        self.width = width
        self.height = height
    }

    mutating func next() -> [UInt8] {
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        let f = frameIndex
        let shift = Int(f % UInt64(Self.gradientPeriod))
        // Slow breath over ~12s: 0.75..1.0. Keeps even a pixel whose hue
        // happens to land on the same value from looking frozen.
        let breath = 0.875 + 0.125 * (sin(Double(f) * 0.008) * 0.5 + 0.5)

        pixels.withUnsafeMutableBufferPointer { buf in
            drawScrollingGradient(buf, shift: shift, breath: breath)
            drawColorBars(buf, shift: shift, breath: breath)
            drawBottomSection(buf, shift: shift, breath: breath)
            drawBouncingRect(buf, frame: f, breath: breath)
            drawFrameCounter(buf, frame: f)
        }

        frameIndex += 1
        return pixels
    }

    // MARK: - layers

    /// A diagonal gradient scrolling down and right, hue-rotated so it is not
    /// a flat grey ramp. This is the layer that keeps every pixel moving.
    private func drawScrollingGradient(_ buf: UnsafeMutableBufferPointer<UInt8>,
                                       shift: Int, breath: Double) {
        let period = Self.gradientPeriod
        for y in 0..<height {
            let row = y * width * 4
            let yr = (y + shift) % period
            for x in 0..<width {
                let v = (x + yr) % period
                let idx = row + x * 4
                buf[idx + 0] = UInt8(Double(v) * breath)          // B
                buf[idx + 1] = UInt8(Double((v + 85) % period) * breath)  // G
                buf[idx + 2] = UInt8(Double((v + 170) % period) * breath) // R
                buf[idx + 3] = 255
            }
        }
    }

    /// SMPTE-style colour bars over the top 75%, drifting sideways.
    ///
    /// Drawn twice and wrapped, so the bars scroll continuously and all eight
    /// stay on screen. The drift is what moves the hard edges: a bar boundary
    /// that never moves is exactly the kind of high-contrast feature that
    /// burns in.
    private func drawColorBars(_ buf: UnsafeMutableBufferPointer<UInt8>,
                               shift: Int, breath: Double) {
        let barHeight = height * 75 / 100
        let colors: [(UInt8, UInt8, UInt8)] = [
            (255, 255, 255), (255, 255, 0), (0, 255, 255), (0, 255, 255),
            (255, 0, 255), (255, 0, 0), (0, 0, 255), (128, 128, 128),
        ]
        let barWidth = max(1, width / colors.count)
        let drift = Int(frameIndex * 3) % barWidth

        for y in 0..<barHeight {
            let row = y * width * 4
            for x in 0..<width {
                // Which bar is at this pixel once the bars have drifted left.
                let bar = ((x + drift) / barWidth) % colors.count
                let (r, g, b) = colors[bar]
                let idx = row + x * 4
                buf[idx + 0] = UInt8(Double(b) * breath)
                buf[idx + 1] = UInt8(Double(g) * breath)
                buf[idx + 2] = UInt8(Double(r) * breath)
            }
        }
    }

    /// The bottom quarter: a dark field with a highlight sweeping across it,
    /// plus the pulse dot that acts as a liveness indicator.
    private func drawBottomSection(_ buf: UnsafeMutableBufferPointer<UInt8>,
                                   shift: Int, breath: Double) {
        let top = height * 75 / 100
        let sweepW = max(8, width / 16)
        let sweepX = Int(UInt64(shift) * UInt64(width) / UInt64(Self.gradientPeriod))

        for y in top..<height {
            let row = y * width * 4
            for x in 0..<width {
                // A soft vertical ramp, so this band moves too.
                let v = 24 + (y - top) * 40 / max(1, height - top)
                var (r, g, b) = (UInt8(v), UInt8(v), UInt8(v))
                if x >= sweepX && x < sweepX + sweepW {
                    r = 90; g = 110; b = 130
                }
                let idx = row + x * 4
                buf[idx + 0] = UInt8(Double(b) * breath)
                buf[idx + 1] = UInt8(Double(g) * breath)
                buf[idx + 2] = UInt8(Double(r) * breath)
            }
        }

        // Pulse dot, frame indicator.
        let pulse = UInt8((sin(Double(frameIndex) * 0.2) * 0.5 + 0.5) * 255.0)
        let dotX = width - 20
        let dotY = top + 5
        for dy in 0..<10 {
            for dx in 0..<10 {
                let dist = sqrt(Double((dx - 5) * (dx - 5) + (dy - 5) * (dy - 5)))
                if dist < 5.0, (dotY + dy) < height, (dotX + dx) < width {
                    let idx = ((dotY + dy) * width + (dotX + dx)) * 4
                    buf[idx + 0] = 255
                    buf[idx + 1] = pulse
                    buf[idx + 2] = 0
                }
            }
        }
    }

    /// The old bouncing rectangle, kept: a large high-contrast block in
    /// motion is a decent check that the encoder is actually moving pixels
    /// and that the link is not silently dropping frames.
    private func drawBouncingRect(_ buf: UnsafeMutableBufferPointer<UInt8>,
                                 frame: UInt64, breath: Double) {
        let top = height * 75 / 100
        let rectW = width / 6
        let rectH = (height - top) / 2
        let travelX = Double(width - rectW)
        let travelY = Double((height - top) - rectH)
        let fd = Double(frame)
        let tX = travelX > 0 ? (sin(fd * 0.05) * 0.5 + 0.5) * travelX : 0
        let tY = travelY > 0 ? (sin(fd * 0.03) * 0.5 + 0.5) * travelY : 0
        let rx = Int(tX)
        let ry = top + Int(tY)
        let cr = UInt8((fd / 60.0).truncatingRemainder(dividingBy: 255.0))

        for y in ry..<min(ry + rectH, height) {
            let row = y * width * 4
            for x in rx..<min(rx + rectW, width) {
                let idx = row + x * 4
                buf[idx + 0] = UInt8(Double(200) * breath)
                buf[idx + 1] = UInt8(Double(100) * breath)
                buf[idx + 2] = UInt8(Double(cr) * breath)
            }
        }
    }

    // MARK: - frame counter

    /// 3x5 blocky digits, so a black-and-white screenshot of the panel says
    /// which frame is on it. Cheap way to tell a stalled stream from a slow
    /// one, without reading a log on the other machine.
    private static let digits: [[UInt8]] = [
        [0b111, 0b101, 0b101, 0b101, 0b111],  // 0
        [0b010, 0b110, 0b010, 0b010, 0b111],  // 1
        [0b111, 0b001, 0b111, 0b100, 0b111],  // 2
        [0b111, 0b001, 0b111, 0b001, 0b111],  // 3
        [0b101, 0b101, 0b111, 0b001, 0b001],  // 4
        [0b111, 0b100, 0b111, 0b001, 0b111],  // 5
        [0b111, 0b100, 0b111, 0b101, 0b111],  // 6
        [0b111, 0b001, 0b010, 0b010, 0b010],  // 7
        [0b111, 0b101, 0b111, 0b101, 0b111],  // 8
        [0b111, 0b101, 0b111, 0b001, 0b111],  // 9
    ]

    private func drawFrameCounter(_ buf: UnsafeMutableBufferPointer<UInt8>,
                                 frame: UInt64) {
        let scale = max(1, height / 170)
        let glyphW = 3 * scale
        let glyphH = 5 * scale
        let advance = glyphW + scale
        let digits = String(frame % 100_000)
        let totalW = digits.count * advance - scale

        let originX = max(0, width - totalW - 12)
        let originY = max(0, height * 75 / 100 + 12)

        for (i, ch) in digits.enumerated() {
            guard let d = ch.wholeNumberValue, d >= 0, d <= 9,
                  d < Self.digits.count else { continue }
            let glyph = Self.digits[d]
            let gx = originX + i * advance
            for gy in 0..<glyphH {
                let y = originY + gy
                guard y < height else { continue }
                let row = y * width * 4
                for gxi in 0..<glyphW {
                    let x = gx + gxi
                    guard x < width else { continue }
                    let cellX = gxi / scale
                    let cellY = gy / scale
                    // Bit 2 is the leftmost column of the 3-wide glyph.
                    let on = (glyph[cellY] >> (2 - cellX)) & 1 == 1
                    if on {
                        let idx = row + x * 4
                        buf[idx + 0] = 0
                        buf[idx + 1] = 0
                        buf[idx + 2] = 0
                    }
                }
            }
        }
    }
}
