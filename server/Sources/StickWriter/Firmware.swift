import Compression
import CryptoKit
import Foundation

/// Firmware for the old Macs' WiFi and cameras. It is Broadcom's and Apple's and not ours to hand
/// out, so it is cut from their own downloads here, by the recipe driver/firmware/recipe.json
/// (driver/firmware/fetch.py does the same for image builds). What has been made is kept, checked
/// by its hash at every use.
public struct Firmware {
    struct Recipe: Decodable {
        struct Source: Decodable { let url: String, range: String?, sha256: String }
        struct Part: Decodable { let hex: String?, src: String?, member: String?, at: Int?, size: Int?, op: String? }
        struct File: Decodable { let name: String, sha256: String, gunzip: Bool?, parts: [Part] }
        let sources: [String: Source]
        let files: [File]
    }

    let recipe: Recipe
    let cache: URL

    public init(recipe: URL, cache: URL) throws {
        self.recipe = try JSONDecoder().decode(Recipe.self, from: Data(contentsOf: recipe))
        self.cache = cache
    }

    /// Already made: no download needed.
    public var ready: Bool { recipe.files.allSatisfy { cached($0) != nil } }

    private func cached(_ f: Recipe.File) -> Data? {
        guard let d = try? Data(contentsOf: cache.appending(path: f.name)), Self.sha256(d) == f.sha256 else { return nil }
        return d
    }

    /// All files. `say` hears what is being downloaded.
    public func files(say: @Sendable (String) -> Void) async throws -> [(name: String, data: Data)] {
        if !ready { try await make(say: say) }
        return try recipe.files.map { f in
            guard let d = cached(f) else { throw StickError("The firmware \(f.name) is damaged.") }
            return (f.name, d)
        }
    }

    private func make(say: @Sendable (String) -> Void) async throws {
        let tmp = FileManager.default.temporaryDirectory.appending(path: "mrs-firmware-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmp) }

        for (i, (name, s)) in recipe.sources.sorted(by: { $0.key < $1.key }).enumerated() {
            say("Downloading firmware, \(i + 1) of \(recipe.sources.count)…")
            let to = tmp.appending(path: name)
            // curl, not URLSession: one source has no https, and what counts is the hash.
            let range = s.range.map { ["-r", $0] } ?? []
            guard try await tool("/usr/bin/curl", ["-fsSL", "--retry", "2", "--connect-timeout", "20", "-o", to.path] + range + [s.url]) != nil
            else { throw StickError("Could not download the firmware from \(URL(string: s.url)?.host() ?? s.url).") }
            guard Self.sha256(try Data(contentsOf: to)) == s.sha256 else {
                throw StickError("The firmware at \(URL(string: s.url)?.host() ?? s.url) is not the file it was.")
            }
        }

        say("Preparing the firmware…")
        var sources: [String: Data] = [:]
        for f in recipe.files {
            var out = Data()
            for p in f.parts {
                if let hex = p.hex { out.append(Self.bytes(hex: hex)); continue }
                guard let src = p.src, let at = p.at, let size = p.size else { throw StickError("Unknown firmware recipe.") }
                let key = src + ":" + (p.member ?? "")
                if sources[key] == nil {
                    let file = tmp.appending(path: src)
                    if let member = p.member {
                        sources[key] = try await tool("/usr/bin/tar", ["-xOf", file.path, member])
                    } else {
                        sources[key] = try Self.xz(Data(contentsOf: file))
                    }
                }
                guard let d = sources[key], at + size <= d.count else { throw StickError("The firmware for \(f.name) is cut short.") }
                out.append(Self.convert(d.subdata(in: at..<at + size), p.op ?? "copy"))
            }
            if f.gunzip == true {
                let gz = tmp.appending(path: "part.gz")
                try out.write(to: gz)
                out = try await tool("/usr/bin/gunzip", ["-c", gz.path]) ?? Data()
            }
            guard Self.sha256(out) == f.sha256 else { throw StickError("The firmware \(f.name) did not come out right.") }
            let to = cache.appending(path: f.name)
            try FileManager.default.createDirectory(at: to.deletingLastPathComponent(), withIntermediateDirectories: true)
            try out.write(to: to, options: .atomic)
        }
    }

    static func sha256(_ d: Data) -> String { SHA256.hash(data: d).map { String(format: "%02x", $0) }.joined() }

    static func bytes(hex: String) -> Data {
        let c = Array(hex.utf8).map { UInt8($0 < 58 ? $0 - 48 : $0 - 87) }
        return Data(stride(from: 0, to: c.count - 1, by: 2).map { c[$0] << 4 | c[$0 + 1] })
    }

    static func convert(_ d: Data, _ op: String) -> Data {
        let b = [UInt8](d)
        func swap(_ n: Int) -> Data { Data(stride(from: 0, to: b.count, by: n).flatMap { b[$0..<min($0 + n, b.count)].reversed() }) }
        switch op {
        case "swap16": return swap(2)
        case "swap32": return swap(4)
        case "iv":
            // {u16 register, u16 width, u32 value} little-endian, into b43-fwcutter's packed form.
            var out = Data()
            for r in stride(from: 0, to: b.count - 7, by: 8) {
                let wide = b[r + 2] == 4
                out.append(contentsOf: [b[r + 1] | (wide ? 0x80 : 0), b[r]])
                out.append(contentsOf: wide ? [b[r + 7], b[r + 6], b[r + 5], b[r + 4]] : [b[r + 5], b[r + 4]])
            }
            return out
        default: return d
        }
    }

    /// The first xz stream; whatever follows it does not count.
    static func xz(_ d: Data) throws -> Data {
        var at = 0, out = Data()
        let f = try InputFilter(.decompress, using: .lzma) { (n: Int) -> Data? in
            defer { at = min(d.count, at + n) }
            return at < d.count ? d.subdata(in: at..<min(d.count, at + n)) : nil
        }
        while let part = try f.readData(ofLength: 1 << 20), !part.isEmpty { out.append(part) }
        return out
    }
}

public struct StickError: LocalizedError {
    public let errorDescription: String?
    public init(_ s: String) { errorDescription = s }
}

/// A program's output, or nil when it failed.
public func tool(_ path: String, _ args: [String]) async throws -> Data? {
    try await Task.detached {
        let p = Process(), out = Pipe()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = args
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        try p.run()
        let d = out.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return p.terminationStatus == 0 ? d : nil
    }.value
}
