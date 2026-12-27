//
//  CShim.swift
//  MRSServerPayload
//
//  A C-callable entry point for the payload library.
//
//  Why this exists: server/Launcher/main.c is a dlopen host that looks up a
//  symbol named "mrs_server_run". The Swift function it wanted to reach,
//  runServer(arguments:), is exported mangled as
//  _$s16MRSServerPayload9runServer9argumentss5NeverOSaySSG_tF
//  and nothing named mrs_server_run exists anywhere in the library, so the
//  launcher printed "missing mrs_server_run: <dlerror>" and exited. That is
//  what made server/install-autostart.sh silently useless: it installs a
//  launcher that can never run anything, and the failure is a line of stderr
//  nobody reads.
//
//  @_cdecl is underscored and therefore technically private to Apple, but it is
//  the mechanism Swift provides for exactly this, and the alternative - a
//  separate C file calling a mangled symbol - is worse: it hard-codes a
//  mangled name that changes with any signature edit, and fails silently at
//  dlopen time if it drifts.
//

import Foundation

/// The C entry point: `int mrs_server_run(int argc, char **argv)`.
///
/// Returns 0. The process is expected to run until it is stopped, so a
/// non-zero return means it could not start at all.
@_cdecl("mrs_server_run")
public func mrs_server_run(
    _ argc: Int32,
    _ argv: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?
) -> Int32 {
    var arguments: [String] = []

    // Walk to the terminating NULL rather than trusting argc: the launcher
    // passes the real argv, and a mismatched argc would truncate the flags.
    if let argv {
        var index: Int32 = 0
        while let pointer = argv[Int(index)] {
            arguments.append(String(cString: pointer))
            index += 1
        }
    } else {
        arguments = CommandLine.arguments
    }

    runServer(arguments: arguments)
    return 0
}
