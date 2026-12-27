// swift make-icon.swift: AppIcon.icns, from the logo old Macs show in their Option screen.
import AppKit

let here = URL(filePath: #filePath).deletingLastPathComponent()
let logo = NSBitmapImageRep(data: try! Data(contentsOf: here.appending(path: "../../image/netbsd/storm/bootpicker/logo.png")))!
let side = 1024

func bitmap(_ n: Int, _ draw: (CGContext) -> Void) -> NSBitmapImageRep {
    let r = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: n, pixelsHigh: n, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                             isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    draw(NSGraphicsContext(bitmapImageRep: r)!.cgContext)
    return r
}

let big = bitmap(side) { c in
    // macOS's own tile: 824 points of 1024.
    let tile = CGPath(roundedRect: CGRect(x: 100, y: 100, width: 824, height: 824), cornerWidth: 185, cornerHeight: 185, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -10), blur: 20, color: CGColor(gray: 0, alpha: 0.3))
    c.addPath(tile); c.setFillColor(CGColor(red: 0.2, green: 0.45, blue: 0.7, alpha: 1)); c.fillPath()
    c.restoreGState()
    c.saveGState()
    c.addPath(tile); c.clip()
    let blue = [CGColor(red: 0.36, green: 0.62, blue: 0.86, alpha: 1), CGColor(red: 0.13, green: 0.32, blue: 0.58, alpha: 1)]
    c.drawLinearGradient(CGGradient(colorsSpace: CGColorSpaceCreateDeviceRGB(), colors: blue as CFArray, locations: [0, 1])!,
                         start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    c.restoreGState()
    c.interpolationQuality = .high
    c.draw(logo.cgImage!, in: CGRect(x: 172, y: 172, width: 680, height: 680))
}

let set = FileManager.default.temporaryDirectory.appending(path: "AppIcon-\(getpid()).iconset")
try! FileManager.default.createDirectory(at: set, withIntermediateDirectories: true)
for pt in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let n = pt * scale
        let r = n == side ? big : bitmap(n) { c in
            c.interpolationQuality = .high
            c.draw(big.cgImage!, in: CGRect(x: 0, y: 0, width: n, height: n))
        }
        try! r.representation(using: .png, properties: [:])!.write(to: set.appending(path: "icon_\(pt)x\(pt)\(scale == 2 ? "@2x" : "").png"))
    }
}
let p = try! Process.run(URL(filePath: "/usr/bin/iconutil"), arguments: ["-c", "icns", set.path, "-o", here.appending(path: "AppIcon.icns").path])
p.waitUntilExit()
if CommandLine.arguments.count > 1 { try! big.representation(using: .png, properties: [:])!.write(to: URL(filePath: CommandLine.arguments[1])) }
try? FileManager.default.removeItem(at: set)
exit(p.terminationStatus)
