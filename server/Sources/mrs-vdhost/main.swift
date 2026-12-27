import CoreGraphics
import Foundation
import MRSServerPayload

// One virtual display, for as long as this process lives.
//
//   mrs-vdhost WIDTH HEIGHT REFRESH NAME SERIAL
//
// macOS gives a process exactly one usable virtual display: after destroy() a second one never
// gets a mode (docs/VIRTUAL-DISPLAY.md, hazard 6). So the app keeps each screen's display in a
// process of its own, and removing the screen (lid closed, turned off) is ending that process;
// the next one gets a fresh, working display. Prints "display <id>" once it is up, or
// "error <why>"; tears the display down when stdin closes (the app quit or crashed) or on
// SIGTERM.

setvbuf(stdout, nil, _IOLBF, 0)
let a = CommandLine.arguments
guard a.count == 6, let w = Int(a[1]), let h = Int(a[2]), let hz = Double(a[3]) else {
    print("error usage: mrs-vdhost WIDTH HEIGHT REFRESH NAME SERIAL")
    exit(2)
}

let display: VirtualDisplay
do {
    display = try VirtualDisplay(identity: VirtualDisplayIdentity(width: w, height: h, serial: a[5], name: a[4]),
                                 refreshRate: hz)
} catch {
    print("error \(error.localizedDescription)")
    exit(1)
}
guard display.displayID != 0 else {
    print("error the display came up without an id")
    exit(1)
}
print("display \(display.displayID)")

func finish() -> Never {
    display.destroy()
    exit(0)
}

signal(SIGTERM, SIG_IGN)
let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
term.setEventHandler { finish() }
term.resume()
// stdin is the app's end of a pipe: EOF means the app is gone.
DispatchQueue.global().async {
    var byte: UInt8 = 0
    while read(0, &byte, 1) > 0 {}
    DispatchQueue.main.async { finish() }
}
RunLoop.main.run()
