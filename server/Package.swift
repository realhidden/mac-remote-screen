// swift-tools-version: 5.9
import Foundation
import PackageDescription

// Built by x264.sh, which build-app.sh runs. Optional.
let x264 = Package.root + "/.x264/lib/libx264.a"
let haveX264 = FileManager.default.fileExists(atPath: x264)
extension Package { static let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().path }

let package = Package(
    name: "mrs-server",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "MRSServerPayload", type: .dynamic, targets: ["MRSServerPayload"]),
        .executable(name: "mrs-server", targets: ["mrs-server"]),
        .executable(name: "mrs-server-app", targets: ["mrs-server-app"]),
        .executable(name: "mrs-vdtest", targets: ["mrs-vdtest"]),
        .executable(name: "mrs-vdhost", targets: ["mrs-vdhost"]),
    ],
    targets: [
        .target(
            name: "MRSServerPayload",
            // MRSCGShim carries the private virtual display declarations that
            // VirtualDisplay.swift needs. Headers only - the classes themselves
            // live in CoreGraphics and are resolved by name at runtime.
            dependencies: ["MRSCGShim", "CX264"],
            path: "Sources/mrs-server"
        ),
        .target(
            name: "CX264",
            path: "Sources/CX264",
            cSettings: haveX264 ? [.define("HAVE_X264"), .headerSearchPath("../../.x264/include")] : [],
            linkerSettings: haveX264 ? [.unsafeFlags([x264]), .linkedFramework("AudioToolbox")] : []
        ),
        .target(
            name: "MRSCGShim",
            path: "Sources/MRSCGShim"
        ),
        .executableTarget(
            name: "mrs-server",
            dependencies: ["MRSServerPayload"],
            path: "Sources/mrs-server-cli"
        ),
        .executableTarget(
            name: "mrs-server-app",
            dependencies: ["MRSServerPayload", "MRSCGShim", "StickWriter", "NetBoot"],
            path: "Sources/mrs-server-app"
        ),
        // Makes the USB stick the other Macs start from.
        .target(name: "CStick", path: "Sources/CStick"),
        .target(name: "StickWriter", dependencies: ["CStick"], path: "Sources/StickWriter"),
        // Starts them over the network instead.
        .target(name: "NetBoot", path: "Sources/NetBoot"),
        .testTarget(name: "BrightnessTests", dependencies: ["MRSServerPayload"], path: "Tests/BrightnessTests"),
        .testTarget(name: "NetBootTests", dependencies: ["NetBoot"], path: "Tests/NetBootTests"),
        .testTarget(name: "StickWriterTests", dependencies: ["StickWriter"], path: "Tests/StickWriterTests"),
        // Owns one virtual display per process; the app runs one per screen
        // (HostedVirtualDisplay), so a screen can be removed and come back.
        .executableTarget(
            name: "mrs-vdhost",
            dependencies: ["MRSServerPayload"],
            path: "Sources/mrs-vdhost"
        ),
        .executableTarget(
            name: "mrs-vdtest",
            dependencies: ["MRSCGShim"],
            path: "Sources/mrs-vdtest"
        ),
        // Can two virtual displays both be captured? Decides whether
        // one-virtual-desktop-per-machine is achievable.
        .executableTarget(
            name: "mrs-vdmulti",
            dependencies: ["MRSServerPayload"],
            path: "Sources/mrs-vdmulti"
        ),
        // Exercises the real create/destroy path in the library, which is the
        // only way to tell whether a virtual display actually goes away again.
        .executableTarget(
            name: "mrs-vdlife",
            dependencies: ["MRSServerPayload"],
            path: "Sources/mrs-vdlife"
        ),
    ]
)
