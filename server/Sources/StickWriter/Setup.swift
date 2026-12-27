import CommonCrypto
import Foundation

/// What a stick gets from its owner. Goes into the partition "mrs-setup"; client/src/setup.rs reads
/// it at boot and describes the format.
public struct StickSetup {
    public static let partition = "mrs-setup"

    public struct WiFi: Equatable {
        public var name: String
        public var password: String
        public init(name: String, password: String) {
            self.name = name
            self.password = password
        }

        /// A network whose key was kept, so the password need not be.
        public init(name: String, key: String) {
            self.init(name: name, password: "")
            kept = key
        }
        private var kept = ""

        /// What is wrong with it, or nil.
        public var problem: String? {
            if name.isEmpty { return "Enter the name of the WiFi network." }
            if name.utf8.count > 32 { return "A WiFi name has at most 32 characters." }
            if password.isEmpty { return nil }   // an open network
            let printable = password.utf8.allSatisfy { (32...126).contains($0) }
            return (8...63).contains(password.utf8.count) && printable ? nil : "A WiFi password has 8 to 63 characters."
        }

        /// The network's key as WPA2 derives it, so the password itself is not on the stick.
        public var key: String {
            guard !password.isEmpty else { return kept }
            var out = [UInt8](repeating: 0, count: 32)
            let salt = [UInt8](name.utf8)
            CCKeyDerivationPBKDF(CCPBKDFAlgorithm(kCCPBKDF2), password, password.utf8.count, salt, salt.count,
                                 CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA1), 4096, &out, out.count)
            return out.map { String(format: "%02x", $0) }.joined()
        }
    }

    public var wifi: WiFi?
    /// Lines of an authorized_keys file.
    public var sshKeys: String
    /// Below /libdata/firmware, "bwn/v4/ucode42.fw".
    public var firmware: [(name: String, data: Data)]

    public init(wifi: WiFi? = nil, sshKeys: String = "", firmware: [(name: String, data: Data)] = []) {
        self.wifi = wifi
        self.sshKeys = sshKeys
        self.firmware = firmware
    }

    /// Whether this is a public key; a private one must never get onto a stick.
    public static func isPublicKey(_ line: String) -> Bool {
        let f = line.split(separator: " ", omittingEmptySubsequences: true)
        guard f.count >= 2, f[0].hasPrefix("ssh-") || f[0].hasPrefix("ecdsa-") || f[0].hasPrefix("sk-") else { return false }
        return Data(base64Encoded: String(f[1])) != nil
    }

    /// The partition's contents, a whole number of blocks.
    public func encoded() -> Data {
        var body = Data()
        func add(_ name: String, _ data: Data) {
            body.append(be: UInt16(name.utf8.count))
            body.append(be: UInt32(data.count))
            body.append(Data(name.utf8))
            body.append(data)
        }
        if let wifi { add("wifi", Data(wifi.name.utf8) + [0] + Data(wifi.key.utf8)) }
        if !sshKeys.isEmpty { add("ssh", Data(sshKeys.utf8)) }
        for f in firmware { add("firmware/" + f.name, f.data) }
        var out = Data("MRSSETUP1".utf8)
        out.append(Data(count: 16 - out.count))
        out.append(be: UInt32(body.count))
        out.append(be: Self.crc32(body))
        out.append(body)
        out.append(Data(count: (512 - out.count % 512) % 512))
        return out
    }

    static func crc32(_ data: Data) -> UInt32 {
        var c = ~UInt32(0)
        for b in data {
            c ^= UInt32(b)
            for _ in 0..<8 { c = (c >> 1) ^ (0xedb8_8320 & (0 &- (c & 1))) }
        }
        return ~c
    }
}

extension Data {
    mutating func append<T: FixedWidthInteger>(be v: T) {
        Swift.withUnsafeBytes(of: v.bigEndian) { append(contentsOf: $0) }
    }
}
