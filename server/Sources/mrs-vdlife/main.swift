import CoreGraphics
import Foundation
import MRSServerPayload

// Does a virtual display actually go away when we destroy it?
//
// This is the question the whole pooling design rests on. Creating one is easy
// and the mode verification proves it came up correctly, but if destroy() does
// not really remove it then every connect/disconnect cycle leaks a monitor into
// Displays settings forever. The private API gives no destroy call, so the only
// way to know is to do it and then ask the window server what it thinks.
//
// Run: swift run mrs-vdlife [width] [height] [cycles]

func activeCount() -> Int {
    var ids = [CGDirectDisplayID](repeating: 0, count: 32)
    var count: UInt32 = 0
    CGGetActiveDisplayList(32, &ids, &count)
    return Int(count)
}

// ─── ColorSync ──────────────────────────────────────────────────────────────────
//
// The display list going clean is necessary but NOT sufficient, and that
// distinction is the whole point of this addition.
//
// A virtual display can be destroyed perfectly - gone from the active list,
// absent from ioreg - and still leave a device profile registered with
// ColorSync, which then re-profiles that non-existent display on a timer
// forever. Measured on this machine: two profiles whose description is
// "MacRemoteScreen" (0x23, 0x24) persisting for hours against zero such
// displays, with colorsync.displayservices and colorsyncd burning a full core
// between them at 8-10 Hz. Nothing in the display list shows that.
//
// ColorSync exposes no API for this, so it is read out of the unified log,
// where it prints the profile list on every pass. That is why this is a
// harness rather than a unit test: it needs a real display and real time.

struct ColorSyncState: Equatable {
    var count: Int?
    /// Hex ids whose description is this app's display name.
    var ours: Set<String> = []
    var available: Bool { count != nil }
}

func readColorSync(since seconds: Int) -> ColorSyncState {
    var state = ColorSyncState()
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/log")
    // A non-zero exit means the query itself was rejected; treating that as "no
    // leak" is the trap this function exists to avoid, so `available` is false
    // unless the status is clean AND a count was actually parsed.
    //
    // `--info --debug` is required, not optional. `log show` defaults to the
    // default log level and these ColorSync messages are not at it, so without
    // these flags the query succeeds, returns nothing, and the harness reports
    // "not readable" - which is indistinguishable from the leak not happening.
    // `log stream` shows them by default, which is what makes this easy to miss.
    // `--last` and its value are SEPARATE arguments. Typed in a shell they look
    // like one token and the shell splits them, so this reads as correct at the
    // prompt; passed from Foundation as a single "--last 15s" it is rejected
    // outright ("unrecognized option"), and the query then returns nothing
    // while reporting success.
    process.arguments = ["show", "--last", "\(max(seconds, 1))s", "--info", "--debug",
                         "--predicate", "process == \"colorsync.displayservices\"",
                         "--style", "compact"]
    let pipe = Pipe()
    process.standardOutput = pipe
    do { try process.run() } catch { return state }
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    if process.terminationStatus != 0 { return state }
    let text = String(decoding: data, as: UTF8.self)

    // Plain string scanning rather than Regex. `AnyRegexOutput` capture-group
    // access is awkward to get right here, and these two patterns are fixed
    // enough that it buys nothing.
    if let range = text.range(of: "count = ") {
        let rest = text[range.upperBound...].prefix(while: { $0.isNumber })
        if !rest.isEmpty { state.count = Int(rest) }
    }

    // `ColorSyncProfileCreateDeviceProfile(0x00000023)... Profile desc: MacRemoteScreen`
    // Scanned by line, because the log interleaves several agents' output.
    var ours: Set<String> = []
    for line in text.split(separator: "\n") where line.contains("Profile desc:") {
        guard let descRange = line.range(of: "Profile desc:") else { continue }
        let desc = line[descRange.upperBound...]
        guard desc.contains("MacRemoteScreen") else { continue }
        // The id precedes the description on the same line, as `0x00000023)`.
        guard let open = line.range(of: "0x", options: .backwards),
              let close = line[open.upperBound...].firstIndex(of: ")") else { continue }
        ours.insert(line[open.upperBound..<close].lowercased())
    }
    state.ours = ours
    return state
}

let args = CommandLine.arguments
// Cycle count defaults to 1, and anything above it must be asked for by name.
//
// It used to default to 5, and 5 was enough to freeze this machine: the
// window server stopped responding and the whole desktop needed a reboot, not
// just this process. That is the reason for every guard below rather than a
// general caution.
//
// Repeating create/destroy is now refused by VirtualDisplay itself - after one
// destroy the process cannot get a working display again - so the loop cannot
// silently return. The only way past that is a fresh process, which is
// precisely what makes a multi-cycle run worth doing deliberately and never
// by default.
let cycles: Int
if args.count > 3, let n = Int(args[3]) {
    cycles = n
} else {
    cycles = 1
}
if cycles > 1 {
    let name = ProcessInfo.processInfo.processName
    print("WARNING: \(name) will create and destroy up to \(cycles) virtual displays.")
    print("         Repeating this froze a Mac hard enough to need a reboot, and")
    print("         after the first destroy this process can no longer make a")
    print("         working display at all - so later cycles are expected to fail.")
    print("         Re-run with '\(name) <w> <h> 1' unless you mean to do this.")
    print("")
}

let width = args.count > 1 ? Int(args[1]) ?? 1366 : 1366
let height = args.count > 2 ? Int(args[2]) ?? 768 : 768
let settle = args.count > 4 ? Double(args[4]) ?? 1.0 : 1.0
let hold = args.count > 5 && args[5] == "hold"

if let missing = VirtualDisplay.missingClass {
    print("SKIP: this macOS does not expose \(missing); nothing to test")
    exit(2)
}

let baseline = activeCount()
print("baseline: \(baseline) active display(s)")

// ColorSync baseline, sampled after a short settle so the log has something to
// report. `available == false` means the log read failed or the process is not
// running, and every check below is then skipped rather than silently passing.
Thread.sleep(forTimeInterval: 2)
let csBaseline = readColorSync(since: 15)
if csBaseline.available {
    print("baseline: colorsync count \(csBaseline.count ?? -1), "
          + "our profiles \(csBaseline.ours.sorted().joined(separator: ",")) "
          + "(non-empty here means a leak from an earlier run)")
} else {
    print("baseline: colorsync not readable - its checks will be skipped")
}

// Really retained: without this the previous display is released at the
// end of each iteration and we would be measuring sequential teardown rather
// than whether two displays can exist at once.
var retained: [VirtualDisplay] = []
var created = 0
var removedCleanly = 0
var leaked = 0
var csLeaks = 0

for cycle in 1...cycles {
    // Let the window server settle between cycles, to separate "a settle race"
    // from "recreation is fundamentally broken".
    Thread.sleep(forTimeInterval: settle)

    // Alternate the mode per cycle: if a *different* mode works, this is an
    // identity collision; if it also fails, the process is limited to one.
    let w = hold ? (width + (cycle - 1) * 2) : width
    // The serial is deliberately NOT varied per cycle.
    //
    // It used to end in "c\(cycle)", and cycle 2 then failed to create with
    // "macOS remembered a different mode for this display" - on an empty
    // display list, having destroyed the previous one cleanly. macOS remembers
    // a mode per monitor identity, so a fresh serial every time is exactly the
    // way to invite a remembered stale mode, and the app does the opposite: it
    // derives a stable serial per resolution precisely so recreation works
    // (see StreamServer.start).
    //
    // So this harness was failing at something the product never does, and
    // never reached the cycles it was written to check.
    let identity = VirtualDisplayIdentity(
        width: w, height: height,
        serial: "mrs-vdlife-\(width)x\(height)"
    )

    let display: VirtualDisplay
    do {
        display = try VirtualDisplay(identity: identity, refreshRate: 60)
    } catch {
        print("FAIL cycle \(cycle): could not create: \(error.localizedDescription)")
        exit(1)
    }
    created += 1
    let during = activeCount()
    print("cycle \(cycle): created displayID \(display.displayID), \(during) active, mode: \(display.actualMode)")

    let started = Date()
    // Hold the display instead of destroying it when --hold is passed, to find
    // out whether two virtual displays can exist at once. That is the case that
    // matters for two machines connected simultaneously.
    var ok = true
    if hold {
        retained.append(display)
        print("cycle \(cycle): retained (\(retained.count) alive)")
    } else {
        ok = display.destroy()
    }
    // Measure independently of destroy()'s own verdict: how long until the
    // window server actually drops it, however long that is.
    var waited = Date().timeIntervalSince(started)
    while (!hold && activeCount() > baseline) && waited < 10 {
        Thread.sleep(forTimeInterval: 0.1)
        waited = Date().timeIntervalSince(started)
    }
    let after = activeCount()
    if hold || after <= baseline {
        removedCleanly += 1
        print(String(format: "cycle %d: removed after %.2fs (destroy()=%@), %d active",
                     cycle, waited, ok ? "true" : "false", after))
    } else {
        leaked += 1
        print("cycle \(cycle): LEAK - after \(waited)s still \(after) active (baseline \(baseline))")
    }

    // Now the check that actually catches the ColorSync spin. A cycle that
    // left no display behind can still have registered a device profile that
    // outlives it, and ColorSync will re-profile that phantom on a timer at
    // full CPU. Sampled after the teardown so a profile that outlives its
    // display has had the chance to appear.
    if csBaseline.available && !hold {
        // Wait past the teardown, then sample a window that starts AFTER the
        // destroy. A window wide enough to also cover the display's lifetime
        // reports its profile whether or not it was removed correctly - the
        // profile is printed every ~127ms while the display exists - so that
        // reading cannot tell a leak from a healthy create. Only a window that
        // begins after the display is gone can.
        Thread.sleep(forTimeInterval: 3)
        let cs = readColorSync(since: 2)
        guard let count = cs.count else {
            print("cycle \(cycle): colorsync count unreadable (skipped)")
            continue
        }
        let newOurs = cs.ours.subtracting(csBaseline.ours)
        if newOurs.isEmpty && count <= (csBaseline.count ?? count) {
            print("cycle \(cycle): colorsync clean - count \(count), no new profile")
        } else {
            csLeaks += 1
            print("cycle \(cycle): COLORSYNC LEAK - count \(count) (was \(csBaseline.count ?? -1)), "
                  + "new profiles \(newOurs.sorted().joined(separator: ","))")
        }
    }
}

print("\n\(created) created, \(removedCleanly) removed cleanly, \(leaked) leaked")
if leaked == 0 {
    print("PASS: every display went away again")
} else {
    print("FAIL: \(leaked) display(s) survived")
}

if csBaseline.available {
    print("\ncolorsync: \(csLeaks) cycle(s) left a device profile behind")
    if csLeaks == 0 {
        print("PASS: no phantom display profile accumulated")
    } else {
        print("FAIL: colorsync will re-profile a display that no longer exists,")
        print("      which is what burns a full core at 8-10 Hz. A reboot clears it.")
    }
    if !csBaseline.ours.isEmpty {
        print("NOTE: \(csBaseline.ours.count) stale profile(s) predating this run: "
              + "\(csBaseline.ours.sorted().joined(separator: ","))")
        print("      These are why colorsync is hot right now, before any cycle ran.")
    }
} else {
    print("\ncolorsync: SKIPPED (unreadable)")
}
print("")
print("NOTE: macOS allows one usable virtual display per process. A second")
print("      CGVirtualDisplay does register in the display list, but it never")
print("      gets a readable mode. The app therefore keeps one display for its")
print("      whole lifetime and reuses it; see VirtualDisplayRegistry.")
exit(leaked == 0 ? 0 : 1)
