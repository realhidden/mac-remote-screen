import Compression
import CryptoKit
import CStick
import Foundation

/// Writes the system to a stick, checks it, and adds its owner's settings.
public struct StickWriter {
    public enum Step: Equatable, Sendable {
        case writing(Double), checking(Double), finishing
    }

    private static let chunk = 4 << 20

    let stick: Stick
    public init(_ stick: Stick) { self.stick = stick }

    /// `image` is an .img.xz or an .img; nil leaves the system on the stick as it is and only
    /// writes the settings. `imageSize` is the image's size unpacked, for the progress.
    public func write(image: URL?, imageSize: Int, setup: StickSetup, eject: Bool = true, step: @escaping @Sendable (Step) -> Void) async throws {
        let stick = stick
        let work = Task.detached(priority: .userInitiated) {
            let awake = ProcessInfo.processInfo.beginActivity(options: [.userInitiated, .idleSystemSleepDisabled], reason: "Writing a USB stick")
            defer { ProcessInfo.processInfo.endActivity(awake) }
            let block = MountBlock(stick.id)
            defer { withExtendedLifetime(block) {} }
            guard try await tool("/usr/sbin/diskutil", ["unmountDisk", stick.id]) != nil else {
                throw StickError("The stick is in use. Close what has files open on it, and try again.")
            }
            let disk = try Self.open(stick.id)
            defer { try? disk.close() }
            if let image {
                guard imageSize <= stick.size else { throw StickError("The stick is too small.") }
                try Self.copy(image, imageSize, to: disk, step: step)
            }
            step(.finishing)
            try Self.write(setup, to: disk)
            guard fsync(disk.fileDescriptor) == 0 || errno == ENOTTY || errno == ENOTSUP || errno == EINVAL else { throw Self.failed("write to") }
            try disk.close()
            if eject { _ = try await tool("/usr/sbin/diskutil", ["eject", stick.id]) }
        }
        try await withTaskCancellationHandler { try await work.value } onCancel: { work.cancel() }
    }

    private static func open(_ id: String) throws -> FileHandle {
        let path = "/dev/r" + id
        var fd = Foundation.open(path, O_RDWR)      // a disk image is ours already
        if fd < 0 { fd = mrs_authopen(path) }
        guard fd >= 0 else { throw StickError("macOS did not allow writing to the stick.") }
        return FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    }

    private static func failed(_ what: String) -> StickError {
        StickError("Could not \(what) the stick: \(String(cString: strerror(errno))). Try another stick or port.")
    }

    private static func copy(_ image: URL, _ size: Int, to disk: FileHandle, step: (Step) -> Void) throws {
        let file = try FileHandle(forReadingFrom: image)
        defer { try? file.close() }
        let unpack = image.pathExtension == "xz"
            ? try InputFilter(.decompress, using: .lzma) { (n: Int) -> Data? in try file.read(upToCount: n) } : nil
        var done = 0, wrote = SHA256()
        while true {
            try Task.checkCancellation()
            // The raw disk takes whole blocks only, so fill every chunk to the brim.
            var part = Data(capacity: chunk)
            while part.count < chunk {
                let want = chunk - part.count
                guard let d = try unpack.map({ try $0.readData(ofLength: want) }) ?? file.read(upToCount: want), !d.isEmpty else { break }
                part.append(d)
            }
            if part.isEmpty { break }
            guard part.count % 512 == 0, done + part.count <= size else { throw StickError("The image is damaged.") }
            try put(part, at: done, to: disk)
            wrote.update(data: part)
            done += part.count
            step(.writing(Double(done) / Double(size)))
        }
        guard done == size else { throw StickError("The image is damaged.") }

        var read = SHA256(), at = 0
        while at < size {
            try Task.checkCancellation()
            let d = try get(min(chunk, size - at), at: at, from: disk)
            read.update(data: d)
            at += d.count
            step(.checking(Double(at) / Double(size)))
        }
        guard Array(read.finalize()) == Array(wrote.finalize()) else {
            throw StickError("The stick does not hold what was written to it. Try another stick or port.")
        }
    }

    private static func write(_ setup: StickSetup, to disk: FileHandle) throws {
        guard let p = PartitionMap.find(StickSetup.partition, in: try get(64 * 512, at: 0, from: disk)) else {
            throw StickError("This stick has no place for settings. Write the whole stick instead.")
        }
        let data = setup.encoded()
        guard data.count <= p.size else { throw StickError("The settings do not fit on the stick.") }
        try put(data, at: p.offset, to: disk)
        guard try get(data.count, at: p.offset, from: disk) == data else {
            throw StickError("The stick does not hold what was written to it. Try another stick or port.")
        }
    }

    private static func put(_ d: Data, at offset: Int, to disk: FileHandle) throws {
        try d.withUnsafeBytes { b in
            var n = 0
            while n < b.count {
                let w = pwrite(disk.fileDescriptor, b.baseAddress! + n, b.count - n, off_t(offset + n))
                guard w > 0 else { throw failed("write to") }
                n += w
            }
        }
    }

    private static func get(_ size: Int, at offset: Int, from disk: FileHandle) throws -> Data {
        var d = Data(count: size)
        try d.withUnsafeMutableBytes { b in
            var n = 0
            while n < size {
                let r = pread(disk.fileDescriptor, b.baseAddress! + n, size - n, off_t(offset + n))
                guard r > 0 else { throw failed("read") }
                n += r
            }
        }
        return d
    }
}
