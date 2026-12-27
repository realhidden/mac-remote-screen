import DiskArbitration
import Foundation

/// A USB stick or SD card that may be erased.
public struct Stick: Identifiable, Equatable, Sendable {
    /// "disk4"
    public let id: String
    public let name: String
    public let size: Int
    /// The names of what is on it now.
    public let volumes: [String]
    /// It is one of ours already: it has a place for settings.
    public let isOurs: Bool

    public var title: String {
        let gb = ByteCountFormatter.string(fromByteCount: Int64(size), countStyle: .file)
        return "\(name), \(gb)" + (volumes.isEmpty ? "" : " (\(volumes.joined(separator: ", ")))")
    }
}

public enum Disks {
    /// Every disk that can become a stick: external or a card reader's, writable, and not the one
    /// this Mac runs from. `images` lets disk images in, for the tests.
    public static func sticks(images: Bool = false) async -> [Stick] {
        guard let list = await plist(["list", "-plist"]), let all = list["AllDisksAndPartitions"] as? [[String: Any]] else { return [] }
        let system = await systemDisks()
        var out: [Stick] = []
        for d in all {
            guard let id = d["DeviceIdentifier"] as? String, d["APFSPhysicalStores"] == nil, !system.contains(id),
                  let i = await plist(["info", "-plist", id]), allowed(i, images: images) else { continue }
            let parts = d["Partitions"] as? [[String: Any]] ?? []
            var names = ([d] + parts).compactMap { $0["VolumeName"] as? String }
            for c in all {
                let stores = (c["APFSPhysicalStores"] as? [[String: Any]] ?? []).compactMap { $0["DeviceIdentifier"] as? String }
                if stores.contains(where: { whole($0) == id }) {
                    names += (c["APFSVolumes"] as? [[String: Any]] ?? []).compactMap { $0["VolumeName"] as? String }
                }
            }
            out.append(Stick(id: id, name: (i["MediaName"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "USB stick",
                             size: i["TotalSize"] as? Int ?? i["Size"] as? Int ?? 0,
                             volumes: names.filter { !$0.isEmpty && $0 != "EFI" },
                             isOurs: parts.contains { $0["Content"] as? String == "MRS_Setup" }))
        }
        return out
    }

    static func allowed(_ info: [String: Any], images: Bool) -> Bool {
        guard info["WholeDisk"] as? Bool == true, info["WritableMedia"] as? Bool ?? info["Writable"] as? Bool == true else { return false }
        let bus = info["BusProtocol"] as? String ?? ""
        if bus == "Disk Image" || info["VirtualOrPhysical"] as? String == "Virtual" { return images && bus == "Disk Image" }
        // A card in a built-in reader counts as internal.
        return info["Internal"] as? Bool == false || bus == "Secure Digital"
    }

    /// The disks under the running system, whatever it was started from.
    private static func systemDisks() async -> Set<String> {
        guard let i = await plist(["info", "-plist", "/"]) else { return [] }
        let stores = (i["APFSPhysicalStores"] as? [[String: Any]] ?? []).flatMap { $0.values }.compactMap { $0 as? String }
        return Set((stores + [i["ParentWholeDisk"] as? String].compactMap { $0 }).map(whole))
    }

    /// "disk4s2" -> "disk4"
    static func whole(_ id: String) -> String {
        "disk" + id.dropFirst(4).prefix { $0.isNumber }
    }

    private static func plist(_ args: [String]) async -> [String: Any]? {
        guard let d = try? await tool("/usr/sbin/diskutil", args) else { return nil }
        return try? PropertyListSerialization.propertyList(from: d, format: nil) as? [String: Any]
    }
}

/// While it lives, macOS mounts nothing on this disk. It would mount the boot volume the moment
/// the writing ends, and write to it.
final class MountBlock {
    private let session: DASession?
    private let disk: UnsafeMutablePointer<CChar>

    init(_ id: String) {
        disk = strdup(id)
        session = DASessionCreate(kCFAllocatorDefault)
        guard let session else { return }
        DASessionSetDispatchQueue(session, DispatchQueue(label: "mrs.mountblock"))
        DARegisterDiskMountApprovalCallback(session, nil, { d, context in
            guard let context, let name = DADiskGetBSDName(d) else { return nil }
            let mine = String(cString: context.assumingMemoryBound(to: CChar.self))
            guard Disks.whole(String(cString: name)) == mine else { return nil }
            return Unmanaged.passRetained(DADissenterCreate(kCFAllocatorDefault, DAReturn(kDAReturnBusy), nil))
        }, disk)
    }

    deinit {
        if let session { DASessionSetDispatchQueue(session, nil) }
        // The callback's context: DiskArbitration may be in it right now, so it is not freed.
    }
}
