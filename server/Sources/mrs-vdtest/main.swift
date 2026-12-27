import AppKit
import CoreGraphics
import MRSCGShim

// Probe the private virtual display API and report what actually came back.
//
// This exists because the declarations are reverse-engineered and macOS has a
// habit of restoring a remembered mode per monitor identity. Creating a display
// successfully is not evidence that the mode was applied, so read the real mode
// back rather than trusting the descriptor.

func listDisplays(_ label: String) {
    var ids = [CGDirectDisplayID](repeating: 0, count: 16)
    var count: UInt32 = 0
    CGGetActiveDisplayList(16, &ids, &count)
    print("[\(label)] active: \(count) -> \(Array(ids.prefix(Int(count))))")
}

func reportMode(_ id: CGDirectDisplayID) {
    guard let mode = CGDisplayCopyDisplayMode(id) else {
        print("  mode: <could not read>")
        return
    }
    // Points are what the desktop is laid out in; pixels are the framebuffer.
    let w = mode.width
    let h = mode.height
    let pw = mode.pixelWidth
    let ph = mode.pixelHeight
    let hidpi = (pw != w) || (ph != h)
    print("  requested: \(CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "?") x \(CommandLine.arguments.count > 2 ? CommandLine.arguments[2] : "?")")
    print("  actual:    \(w)x\(h) points, \(pw)x\(ph) pixels\(hidpi ? "  <-- HiDPI, points != pixels" : "")")
}

let wantW = UInt(CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "1366") ?? 1366
let wantH = UInt(CommandLine.arguments.count > 2 ? CommandLine.arguments[2] : "768") ?? 768

// Availability first: everything else here is a crash if the classes are gone.
for name in ["CGVirtualDisplay", "CGVirtualDisplayDescriptor",
             "CGVirtualDisplaySettings", "CGVirtualDisplayMode"] {
    guard let cls = NSClassFromString(name) else {
        print("UNAVAILABLE: \(name) is missing from this macOS")
        exit(2)
    }
    print("found class: \(name) -> \(cls)")
}

listDisplays("before")

guard let mode = CGVirtualDisplayMode(width: wantW, height: wantH, refreshRate: 60) else {
    print("FAILED: CGVirtualDisplayMode init returned nil")
    exit(1)
}
let descriptor = CGVirtualDisplayDescriptor()
descriptor.dispatchQueue = DispatchQueue(label: "mrs.vdtest")
// 96dpi-ish physical size is cosmetic, but a zero size is not always accepted.
descriptor.sizeInMillimeters = CGSize(width: Double(wantW) * 25.4 / 96.0,
                                      height: Double(wantH) * 25.4 / 96.0)
descriptor.maxPixelsWide = UInt64(wantW)
descriptor.maxPixelsHigh = UInt64(wantH)
// macOS 14 expects a non-zero vendorID and distinct serial numbers per display.
descriptor.vendorID = 0x4D52  // 'MR'
descriptor.productID = 0x0001
descriptor.serialNum = "mrs-vd-\(wantW)x\(wantH)"
descriptor.name = "MacRemoteScreen"

guard let display = CGVirtualDisplay(descriptor: descriptor) else {
    print("FAILED: CGVirtualDisplay(descriptor:) returned nil")
    exit(1)
}
print("created displayID: \(display.displayID)")

let settings = CGVirtualDisplaySettings()
// hiDPI = false on purpose: we want one point to equal one pixel so the desktop
// is laid out at the appliance's real panel size. With hiDPI the display would
// be wantW/2 points and the UI would come out unusably small.
settings.hiDPI = false
settings.modes = [mode]
print("applySettings: \(display.apply(settings))")

listDisplays("after-create")
print("isActive: \(CGDisplayIsActive(display.displayID) != 0)")
reportMode(display.displayID)

// Re-read after a beat: a remembered mode can arrive late.
Thread.sleep(forTimeInterval: 3)
listDisplays("still-alive")
reportMode(display.displayID)

// A virtual display that comes up black is useless as a monitor, and creation
// succeeding says nothing about whether anything is drawn on it. Sample it.
if let image = CGDisplayCreateImage(display.displayID) {
    let w = image.width, h = image.height
    var buf = [UInt8](repeating: 0, count: w * h * 4)
    let cs = CGColorSpaceCreateDeviceRGB()
    if let ctx = CGContext(data: &buf, width: w, height: h, bitsPerComponent: 8,
                          bytesPerRow: w * 4, space: cs,
                          bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue) {
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        var nonBlack = 0
        var sum = 0.0
        let pixels = w * h
        for i in 0..<pixels {
            let o = i * 4
            let lum = Double(buf[o]) + Double(buf[o + 1]) + Double(buf[o + 2])
            sum += lum
            if lum > 12 { nonBlack += 1 }
        }
        let pct = Double(nonBlack) * 100.0 / Double(pixels)
        print("  content: \(nonBlack)/\(pixels) pixels non-black (\(String(format: "%.1f", pct))%), "
              + "mean luminance \(String(format: "%.1f", sum / Double(pixels) / 3.0))")
        print(pct < 1.0
              ? "  VERDICT: essentially blank — windows must be moved onto it"
              : "  VERDICT: has real content")
    }
} else {
    print("  content: CGDisplayCreateImage returned nil")
}
print("done — display stays alive for the process lifetime")
