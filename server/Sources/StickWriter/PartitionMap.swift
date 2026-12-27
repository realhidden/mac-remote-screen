import Foundation

/// The Apple partition map of a stick: just enough to find a partition by its name.
public enum PartitionMap {
    public struct Partition: Equatable {
        public let offset: Int
        public let size: Int
    }

    /// `head` is the first 32 KB (or more) of the disk or image.
    public static func find(_ name: String, in head: Data) -> Partition? {
        let b = [UInt8](head.prefix(64 * 512))
        guard b.count >= 1024, b[0] == 0x45, b[1] == 0x52 else { return nil }   // ER
        func be32(_ at: Int) -> Int { b[at..<at + 4].reduce(0) { $0 << 8 | Int($1) } }
        for e in stride(from: 512, through: b.count - 512, by: 512) {
            guard b[e] == 0x50, b[e + 1] == 0x4d else { break }                 // PM
            if String(decoding: b[e + 16..<e + 48].prefix { $0 != 0 }, as: UTF8.self) == name {
                return Partition(offset: be32(e + 8) * 512, size: be32(e + 12) * 512)
            }
        }
        return nil
    }
}
