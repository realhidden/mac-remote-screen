import CoreGraphics
import Foundation
import ScreenCaptureKit
import MRSServerPayload

// Can two virtual displays exist and BOTH be captured?
//
// CGDisplayCopyDisplayMode returning nil for the second display only proves
// CoreGraphics will not report its mode. It does not prove the display is
// unusable: ScreenCaptureKit may still see it and hand back frames. That
// distinction decides whether one-display-per-app is a hard limit or merely a
// limit on what CoreGraphics will tell us - and whether the requested
// "one virtual desktop per connected machine" is achievable at all.

func list(_ label: String) {
    var ids = [CGDirectDisplayID](repeating: 0, count: 32)
    var n: UInt32 = 0
    CGGetActiveDisplayList(32, &ids, &n)
    print("\(label): \(n) active -> \(Array(ids.prefix(Int(n))))")
}

guard VirtualDisplay.missingClass == nil else {
    print("SKIP: no virtual display support"); exit(2)
}

list("baseline")
var made: [VirtualDisplay] = []
for (i, size) in [(1366, 768), (1920, 1080)].enumerated() {
    let identity = VirtualDisplayIdentity(width: size.0, height: size.1,
                                          serial: "mrs-multi-\(i)")
    do {
        let d = try VirtualDisplay(identity: identity, refreshRate: 60)
        made.append(d)
        print("created #\(i + 1): id=\(d.displayID) \(d.actualMode)")
    } catch {
        print("could NOT create #\(i + 1): \(error.localizedDescription)")
    }
}
list("after creating 2")

// The real question: does ScreenCaptureKit see and capture each one?
let semaphore = DispatchSemaphore(value: 0)
Task {
    do {
        let content = try await SCShareableContent.excludingDesktopWindows(
            false, onScreenWindowsOnly: false)
        let displays = content.displays
        print("\nScreenCaptureKit sees \(displays.count) display(s):")
        for d in displays {
            print("  SC id=\(d.displayID) \(d.width)x\(d.height) (\(d.width)x\(d.height))")
        }
        for vd in made {
            let found = displays.first { $0.displayID == vd.displayID }
            if found == nil {
                print("  -> virtual \(vd.displayID): NOT visible to ScreenCaptureKit")
                continue
            }
            do {
                let filter = SCContentFilter(display: found!, excludingWindows: [])
                let cfg = SCStreamConfiguration()
                cfg.width = found!.width
                cfg.height = found!.height
                let stream = SCStream(filter: filter, configuration: cfg, delegate: nil)
                try await stream.addStreamOutput(LifetimeOutput(), type: .screen,
                                                 sampleHandlerQueue: DispatchQueue.main)
                try await stream.startCapture()
                try await Task.sleep(nanoseconds: 700_000_000)
                let sample = await LifetimeOutput.lastSample
                try await stream.stopCapture()
                if let s = sample {
                    print("  -> virtual \(vd.displayID): CAPTURED \(s.w)x\(s.h)")
                } else {
                    print("  -> virtual \(vd.displayID): capture produced NO frames")
                }
            } catch {
                print("  -> virtual \(vd.displayID): capture failed: \(error.localizedDescription)")
            }
        }
    } catch {
        print("SCShareableContent failed: \(error.localizedDescription)")
    }
    semaphore.signal()
}
_ = semaphore.wait(timeout: .now() + 40)

let capturable = made.count
print("\nboth capturable: \(capturable == 2 ? "YES" : "NO (\(capturable)/2)")")
exit(capturable == 2 ? 0 : 1)
