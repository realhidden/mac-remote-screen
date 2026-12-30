import Foundation

// ─── CLI args ────────────────────────────────────────────────────────────────────
struct ServerConfig {
    var port: UInt16 = 4918
    var width: Int = 1920
    var height: Int = 1080
    var fps: Int = 30
    var mode: String = "test" // "test" | "test-frozen" | "capture"
    /// Drive a virtual display at --width x --height instead of capturing this
    /// Mac's own display, so the client's frame needs no scaling.
    var virtualDisplay: Bool = false
    var codec: String = "raw-bgra" // "raw-bgra" | "h264"
    var bitrate: Int = 8_000_000
    var noBonjour: Bool = false
    /// Initial software brightness for the streamed image, 0.0 - 2.0. The
    /// client owns this at runtime over the control channel; this is only where
    /// a stream starts.
    var brightness: Double = 1.0
}

func parseArgs(_ args: [String]) -> ServerConfig {
    var c = ServerConfig()
    var i = 0
    while i < args.count {
        switch args[i] {
        case "--port": i += 1; c.port = UInt16(args[i]) ?? 4918
        case "--width": i += 1; c.width = Int(args[i]) ?? 1920
        case "--height": i += 1; c.height = Int(args[i]) ?? 1080
        case "--fps": i += 1; c.fps = Int(args[i]) ?? 30
        case "--mode": i += 1; c.mode = args[i]
        case "--virtual-display": i += 1; c.virtualDisplay = (args[i] != "0")
        case "--codec": i += 1; c.codec = args[i]
        case "--bitrate": i += 1; c.bitrate = Int(args[i]) ?? 8_000_000
        case "--brightness": i += 1; c.brightness = Double(args[i]) ?? 1.0
        case "--no-bonjour": c.noBonjour = true
        case "--help", "-h":
            print("""
            mrs-server — macRemoteScreen server
              --port N        TCP port (default 4918)
              --width N       frame width (default 1920)
              --height N      frame height (default 1080)
              --fps N         target fps (default 30)
              --mode M        test | test-frozen | capture (default test)
              --virtual-display N   1 = drive a virtual display at WxH (default 0)
              --codec C       h264 | raw-bgra (default raw-bgra)
              --bitrate N     bits per second for h264 (default 8000000)
              --brightness F  initial brightness of the streamed image, 0.0-2.0
                             (default 1.0). Applied to the pixels sent, not to
                             any display; the client can change it at runtime.
              --no-bonjour    skip mDNS advertisement

            The menu bar app (mrs-server-app) drives the same send path.
            """)
            exit(0)
        default:
            print("unknown arg: \(args[i])")
            exit(1)
        }
        i += 1
    }
    return c
}

private extension ServerConfig {
    var stream: StreamConfig {
        var s = StreamConfig()
        s.port = port
        s.width = width
        s.height = height
        s.fps = fps
        s.bitrate = bitrate
        s.source = mode == "capture" ? .screen
            : (mode == "test-frozen" ? .frozenPattern : .testPattern)
        s.useVirtualDisplay = virtualDisplay
        s.useH264 = codec == "h264"
        s.advertise = !noBonjour
        s.brightness = brightness
        return s
    }
}

// ─── CLI reporter ───────────────────────────────────────────────────────────────

/// Line-buffer stdout. Without this a long-running server redirected to a file
/// holds its per-second stats in a block buffer, so the log looks empty for
/// minutes and every measurement taken from it is wrong.
private func lineBufferStandardOutput() {
    setvbuf(stdout, nil, _IOLBF, 0)
}

/// File scope on purpose: `StreamServer.delegate` is weak, so a reporter created
/// inside `runServer` would be deallocated the instant it was assigned and every
/// callback would silently go nowhere. The CLI has therefore never printed a
/// single line of stats. A global lives for the whole process.
private let cliReporter = CLIReporter()

private final class CLIReporter: StreamServerDelegate {
    func streamServerDidStart(_ server: StreamServer) {
        print("[mrs] ready. Press Ctrl-C to stop.")
    }

    func streamServer(_ server: StreamServer, didUpdate stats: StreamStats) {
        print(String(format: "[mrs] %d frames, %d client(s), %.1f fps, %.2f Mbps, uptime %@",
                     stats.framesSent, stats.clients, stats.measuredFPS,
                     stats.measuredMbps, stats.uptimeLabel))
    }

    func streamServer(_ server: StreamServer, didFailWith message: String) {
        // Keep serving: clients reconnect once capture recovers.
        print("[mrs] error: \(message)")
    }
}

// ─── Main ───────────────────────────────────────────────────────────────────────

public func runServer(arguments: [String]) -> Never {
    if arguments.contains("--audio-selftest") { runAudioSelfTest(arguments: arguments) }
    let cli = parseArgs(Array(arguments.dropFirst()))
    let config = cli.stream

    print("mrs-server starting: \(config.resolutionLabel)@\(config.fps) "
          + "source=\(config.source.rawValue) codec=\(config.wireCodec) port=\(config.port)")

    let server = StreamServer()
    lineBufferStandardOutput()
    server.delegate = cliReporter
    do {
        try server.start(config)
    } catch {
        print("mrs-server: \(error.localizedDescription)")
        exit(1)
    }

    // Ctrl-C tears the listener down so the port is released promptly.
    signal(SIGINT, SIG_IGN)
    let intSource = DispatchSource.makeSignalSource(signal: SIGINT)
    intSource.setEventHandler {
        print("\n[mrs] shutting down...")
        // shutdown(), not stop(): shutdown also releases the virtual display.
        // A virtual display whose process dies without releasing it stays
        // registered with ColorSync, and ColorSync then re-profiles that
        // non-existent display on a timer forever - measured here at 8-10 Hz
        // with colorsync.displayservices and colorsyncd together burning a full
        // core, and the loop outlives the process that caused it, so it
        // survives until a reboot.
        server.shutdown()
        exit(0)
    }
    intSource.resume()

    // SIGTERM as well as SIGINT, and this one is not optional.
    //
    // `pkill`, `kill` and every service manager's stop signal SIGTERM by
    // default. With only SIGINT handled, the default way to stop this process
    // killed it outright: no stop(), no display teardown, and a ColorSync
    // device profile left pointing at a display that no longer exists. That is
    // how the two ghost profiles on this machine were made, and why they
    // outlived the app.
    signal(SIGTERM, SIG_IGN)
    let termSource = DispatchSource.makeSignalSource(signal: SIGTERM)
    termSource.setEventHandler {
        print("\n[mrs] terminating...")
        server.shutdown()
        exit(0)
    }
    termSource.resume()

    dispatchMain()
}
