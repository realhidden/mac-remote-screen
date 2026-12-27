#!/usr/bin/env python3
"""Install an MRS Apple-map image into prepared slices or shrink an external GPT volume."""
import argparse
from contextlib import ExitStack
from dataclasses import dataclass, replace
import os
import platform
import plistlib
import re
import stat
import struct
import subprocess
import sys
import uuid
import zlib

SECTOR = 512
CHUNK = 1024 * 1024
HFS = "Apple_HFS"
PPC = "NetBSD/MACPPC"
INTEL = "Apple_UNIX_SVR2"
GPT_HFS = "48465300-0000-11aa-aa11-00306543ecac"
GPT_FFS = "49f48d5a-b10e-11dc-b99b-0019d1879648"
GPT_APFS = "7c3457ef-0000-11aa-aa11-00306543ecac"
DISKUTIL = "/usr/sbin/diskutil"
GPT = "/usr/sbin/gpt"
ALIGN = CHUNK // SECTOR


def require(ok, message):
    if not ok:
        raise ValueError(message)


@dataclass(frozen=True)
class Part:
    index: int
    start: int
    count: int
    name: str
    kind: str
    bzb: bytes = b""
    uid: bytes = b""
    attributes: int = 0


def read(f, sector, count=1):
    f.seek(sector * SECTOR)
    data = f.read(count * SECTOR)
    require(len(data) == count * SECTOR, "short read")
    return data


def check_ranges(parts, first, end):
    for p in sorted(parts, key=lambda p: p.start):
        require(p.count > 0 and first <= p.start < p.start + p.count <= end,
                f"overlap or invalid bounds at partition {p.index}")
        first = p.start + p.count
    return parts


def apm(f, sectors):
    magic, block, total = struct.unpack_from(">2sHI", read(f, 0))
    require((magic, block, total) == (b"ER", SECTOR, sectors), "expected 512-byte Apple map")
    n = struct.unpack_from(">I", read(f, 1), 4)[0]
    require(3 <= n <= 256, "invalid Apple map size")
    parts = []
    for i in range(1, n + 1):
        e = read(f, i)
        num, start, count = struct.unpack_from(">III", e, 4)
        require(e[:2] == b"PM" and num == n, "invalid Apple map entry")
        name, kind = (e[j:j+32].split(b"\0")[0].decode("mac_roman") for j in (16, 48))
        parts.append(Part(i, start, count, name, kind, e[136:148]))
    m = parts[0]
    require(m.kind == "Apple_partition_map" and m.start == 1 and m.count >= n, "bad map extent")
    return check_ranges(parts, 1, sectors)


def gpt(f, sectors):
    # Only conventional, protective-MBR Macs. Hybrid Boot Camp maps are ambiguous.
    mbr = read(f, 0)
    require(mbr[510:] == b"\x55\xaa" and mbr[450:510:16] == b"\xee\0\0\0",
            "expected protective MBR without hybrid partitions")
    def table(lba, other):
        h = bytearray(read(f, lba))
        size, crc = struct.unpack_from("<II", h, 12)
        h[16:20] = bytes(4)
        require(h[:8] == b"EFI PART" and size == 92 and zlib.crc32(h[:size]) == crc,
                "bad GPT header")
        here, backup, lo, hi = struct.unpack_from("<4Q", h, 24)
        pos, n, width, checksum = struct.unpack_from("<QIII", h, 72)
        require((here, backup) == (lba, other) and width == 128 and 0 < n <= 1024
                and n % 4 == 0 and 2 + n//4 <= lo <= hi < sectors-1-n//4
                and pos == (2 if lba == 1 else lba-n//4), "unsupported GPT geometry")
        entries = read(f, pos, n//4)
        require(zlib.crc32(entries) == checksum, "bad GPT entries")
        return lo, hi, h[56:72], entries

    primary = table(1, sectors-1)
    require(primary == table(sectors-1, 1), "GPT copies differ")
    lo, hi, _, entries = primary
    parts = []
    for off in range(0, len(entries), 128):
        e = entries[off:off+128]
        if e[:16] == bytes(16):
            continue
        start, last = struct.unpack_from("<QQ", e, 32)
        parts.append(Part(off//128+1, start, last-start+1, e[56:].decode("utf-16le").rstrip("\0"),
                          str(uuid.UUID(bytes_le=e[:16])), uid=e[16:32],
                          attributes=struct.unpack_from("<Q", e, 48)[0]))
    return check_ranges(parts, lo, hi+1)


def load_image(path):
    with open(path, "rb") as f:
        st = os.fstat(f.fileno())
        require(stat.S_ISREG(st.st_mode) and st.st_size % SECTOR == 0
                and st.st_size <= 1024*CHUNK, "expected a regular MRS image up to 1 GiB")
        return load_payloads(f, st.st_size//SECTOR)


def load_stick(device, target):
    require(sys.platform == "darwin" and re.fullmatch(r"disk[0-9]+", device)
            and device != target, "specify a separate macOS source disk")
    d = info(device)
    require(d["WholeDisk"] and d["VirtualOrPhysical"] == "Physical" and d["Internal"] is False,
            "source must be an external physical disk")
    with open("/dev/r"+device, "rb", buffering=0) as f:
        # flash.sh copies a smaller image verbatim onto a larger USB stick.
        sectors = struct.unpack_from(">I", read(f, 0), 4)[0]
        require(0 < sectors*SECTOR <= min(d["IOKitSize"], 1024*CHUNK), "invalid image size")
        return load_payloads(f, sectors, device)


def load_payloads(f, sectors, device=None):
    parts = apm(f, sectors)[1:]
    layout = [(p.name, p.kind) for p in parts]
    intel = [("MRSBOOT", HFS), ("mrs-root", INTEL)]
    power = [("bootstrap", HFS), ("root", PPC)]
    if layout == power + intel + [("mrs-root32", INTEL)]:       # merge-multi.py: this Mac's half
        parts = parts[:2] if platform.machine() == "Power Macintosh" else parts[2:]
        layout = [(p.name, p.kind) for p in parts]
    ppc = layout == power
    require(ppc or layout in (intel, intel + [("mrs-root32", INTEL)]),
            "unsupported image layout")
    if device:
        for part in parts:
            s = info(f"{device}s{part.index}")
            require(s["ParentWholeDisk"] == device and not s.get("MountPoint")
                    and s["PartitionMapPartitionOffset"] == part.start*SECTOR
                    and s["IOKitSize"] == part.count*SECTOR, "unmount the source stick first")
    payloads = [read(f, p.start, p.count) for p in parts]
    tag = b"BD" if ppc else b"H+"
    require(payloads[0][1024:1026] == payloads[0][-1024:-1022] == tag, "bad HFS headers")
    for data in payloads[1:]:
        require(data[9564:9568] == (b"\x00\x01\x19\x54" if ppc else b"\x38\x20\x01\x19"),
                "unexpected FFS superblock")
    return parts, payloads


def plan(src, dest):
    ppc = src[1].kind == PPC
    targets = []
    if ppc:
        require(sum(p.kind in (PPC, INTEL) for p in dest) == 1, "ambiguous PowerPC root")
    for s in src:
        kind = s.kind if ppc else (GPT_HFS if s.kind == HFS else GPT_FFS)
        matches = [p for p in dest if p.name == s.name]
        require(len(matches) == 1 and matches[0].kind == kind,
                f"need one partition named {s.name} of type {kind}")
        p = matches[0]
        require(p.count == s.count, f"{s.name} needs exactly {s.count} sectors")
        if kind == PPC:
            require(p.bzb == s.bzb and p.bzb[:10] == bytes.fromhex("abadbabe010700008000"),
                    "missing PowerPC FFS root metadata")
        targets.append(p)
    return targets


def info(device):
    result = plistlib.loads(subprocess.check_output([DISKUTIL, "info", "-plist", device]))
    require(result["DeviceIdentifier"] == device and result["DeviceBlockSize"] == SECTOR,
            f"unexpected device or sector size for {device}")
    return result


def resize_layout(src, parts, donor, entries):
    require(donor.kind in (GPT_APFS, GPT_HFS), "need an APFS store or journaled HFS+ partition")
    require(not any(p.name in {s.name for s in src} for p in parts), "MRS name already present")
    slots = [i for i in range(1, entries+1) if all(p.index != i for p in parts)]
    require(len(slots) >= len(src), "not enough GPT entries")
    # Keep every new extent inside the donor's original bounds. Leave alignment
    # slack at both ends so diskutil rounding cannot expose a neighbouring slice.
    end = (donor.start + donor.count) // ALIGN * ALIGN - ALIGN
    targets = []
    for s, slot in reversed(list(zip(src, slots))):
        end = (end - s.count) // ALIGN * ALIGN
        targets.append(Part(slot, end, s.count, s.name, GPT_HFS if s.kind == HFS else GPT_FFS))
    size = ((end - donor.start) // ALIGN - 1) * CHUNK
    require(size > 0, "selected partition too small")
    return size, targets[::-1]


def check_limits(output, current, proposed):
    sizes = {}
    for line in output.splitlines():
        match = re.match(r"^\s*(Current|Minimum|Recommended)\b[^:]*:.*?([0-9]+)\s+bytes\b", line, re.I)
        if match:
            key = match[1].lower()
            sizes[key] = max(sizes.get(key, 0), int(match[2]))
    require(sizes.get("current") == current and sizes.get("minimum", 0) > 0,
            "cannot verify diskutil resize limits")
    require(max(sizes["minimum"], sizes.get("recommended", 0)) <= proposed < current,
            "insufficient space within diskutil limits")


def resize(src, disk, d, device, apply):
    require(src[1].kind != PPC, "PowerPC APM requires prepared slices")
    require(re.fullmatch(disk + r"s[1-9][0-9]*", device), "specify a physical slice on the target disk")
    require(d["Internal"] is False and d["WritableMedia"], "resize requires a writable external target")
    require(os.access(GPT, os.X_OK), "macOS gpt utility required")

    def snapshot():
        with open("/dev/r"+disk, "rb", buffering=0) as f:
            parts = gpt(f, d["IOKitSize"]//SECTOR)
            h = read(f, 1)
            return h[56:72], struct.unpack_from("<I", h, 80)[0], parts

    guid, entries, before = snapshot()
    donor = next((p for p in before if device == f"{disk}s{p.index}"), None)
    require(donor is not None, "slice missing from GPT")
    size, targets = resize_layout(src, before, donor, entries)
    s = info(device)
    require(s["ParentWholeDisk"] == disk and s["IOKitSize"] == donor.count*SECTOR
            and s["PartitionMapPartitionOffset"] == donor.start*SECTOR and s["WritableMedia"],
            "donor geometry mismatch")
    if donor.kind == GPT_APFS:
        containers = plistlib.loads(subprocess.check_output([DISKUTIL, "apfs", "list", "-plist"]))
        stores = [p["DeviceIdentifier"] for c in containers["Containers"]
                  if len(c["PhysicalStores"]) == 1 for p in c["PhysicalStores"]]
        require(stores.count(device) == 1, "need a single-store APFS container")
        command = [DISKUTIL, "apfs", "resizeContainer", device]
    else:
        require(s.get("Journaled") and s.get("FilesystemType") == "hfs", "need journaled HFS+")
        command = [DISKUTIL, "resizeVolume", device]

    def limits():
        output = subprocess.check_output(command + ["limits"], text=True, env=dict(os.environ, LC_ALL="C"))
        print(output)
        check_limits(output, donor.count*SECTOR, size)

    limits()
    print(disk, d.get("MediaName"), uuid.UUID(bytes_le=guid))
    print("Shrink", device, "from", donor.count*SECTOR, "to", size, "bytes")
    for p in targets:
        print(f"{disk}s{p.index}", p.name, "sector", p.start, "length", p.count)
    if not apply:
        print("Resize preview only. No writes.")
        return

    phrase = "resize and install " + device
    print("Back up first. This changes the filesystem and GPT, unmounts the target and writes new slices.")
    require(input(f"Type '{phrase}': ") == phrase, "cancelled")
    limits()
    expected = before

    def verify():
        require(snapshot() == (guid, entries, expected), "target or GPT changed")

    verify()
    subprocess.run(command + [str(size)+"B"], check=True)
    identity, n, after = snapshot()
    shrunk = next((p for p in after if p.index == donor.index), None)
    require(identity == guid and n == entries and shrunk is not None
            and abs(shrunk.count*SECTOR - size) < CHUNK
            and shrunk.start + shrunk.count <= targets[0].start
            and after == [replace(p, count=shrunk.count) if p == donor else p for p in before],
            "unexpected map after resize, stopping before creating partitions")
    expected = after
    for p in targets:
        for action in (["add", "-i", str(p.index), "-b", str(p.start), "-s", str(p.count), "-t", p.kind],
                       ["label", "-i", str(p.index), "-l", p.name]):
            verify()
            subprocess.run([DISKUTIL, "unmountDisk", disk], check=True)
            verify()
            subprocess.run([GPT, *action, "/dev/"+disk], check=True)
            identity, n, actual = snapshot()
            new = next((a for a in actual if a.index == p.index), None)
            require(identity == guid and n == entries and new is not None, "missing new partition")
            if action[0] == "add":
                added = replace(p, name=new.name, uid=new.uid)
                expected = sorted(expected + [added], key=lambda a: a.index)
            else:
                expected = [replace(a, name=p.name) if a.index == p.index else a for a in expected]
            require(actual == expected, "unexpected GPT change")
    return guid, expected


def install(files, payloads, apply, *, newly_allocated=False):
    # Released filesystem blocks can contain old data. Only slices created
    # and verified in this invocation are exempt from the blank check.
    require(len(files) == len(payloads), "incomplete target set")
    if not newly_allocated:
        for f, data in zip(files, payloads):
            for i in range(0, len(data), CHUNK):
                size = min(CHUNK, len(data)-i)
                require(f.read(size) == bytes(size), f"{f.name} isn't completely blank or short read")
    if not apply:
        return
    # Publish the boot volume last.
    for f, data in reversed(list(zip(files, payloads))):
        f.seek(0)
        for i in range(0, len(data), CHUNK):
            buf = data[i:i+CHUNK]
            require(f.write(buf) == len(buf), f"short write on {f.name}")
        os.fsync(f.fileno())
        f.seek(0)
        for i in range(0, len(data), CHUNK):
            require(f.read(min(CHUNK, len(data)-i)) == data[i:i+CHUNK], f"verify failed on {f.name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="MRS image path, or source disk identifier with --stick")
    parser.add_argument("--stick", action="store_true", help="read a flashed APM stick instead of a file")
    parser.add_argument("disk", nargs="?", help="macOS disk identifier, e.g. disk2")
    parser.add_argument("--apply", action="store_true", help="write after interactive confirmation")
    parser.add_argument("--resize", metavar="diskNsM", help="shrink this external GPT physical slice")
    args = parser.parse_args()
    src, data = load_stick(args.image, args.disk) if args.stick else load_image(args.image)
    ppc = src[1].kind == PPC
    print("PowerPC APM" if ppc else "Intel GPT", "requirements (512-byte sectors)")
    for p in src:
        print(p.name, p.count, p.kind if ppc else (GPT_HFS if p.kind == HFS else GPT_FFS))
    disk = args.disk
    if not disk and not args.apply and not args.resize:
        return
    require(sys.platform == "darwin" and re.fullmatch(r"disk[0-9]+", disk or ""),
            "specify a macOS disk identifier")
    d = info(disk)
    require(d["WholeDisk"] and d["VirtualOrPhysical"] == "Physical", "expected physical disk")
    created = None
    if args.resize:
        if args.apply:
            require(os.geteuid() == 0, "resize and install requires root")
        created = resize(src, disk, d, args.resize, args.apply)
        if not args.apply:
            return
    with ExitStack() as stack:
        parent = stack.enter_context(open("/dev/r"+disk, "rb", buffering=0))
        def inspect():
            parts = (apm if ppc else gpt)(parent, d["IOKitSize"]//SECTOR)
            if created:
                require((read(parent, 1)[56:72], parts) == created, "new GPT changed before install")
            return plan(src, parts)
        targets = inspect()
        print(disk, d.get("MediaName"), d["IOKitSize"], "bytes")
        files = []
        for p in targets:
            device = f"{disk}s{p.index}"
            s = info(device)
            require(not s["WholeDisk"] and s["ParentWholeDisk"] == disk and not s.get("MountPoint")
                    and s["PartitionMapPartitionOffset"] == p.start*SECTOR
                    and s["IOKitSize"] == p.count*SECTOR and s["WritableMedia"],
                    f"wrong, mounted or read-only slice {device}")
            print(device, p.name, "sector", p.start, "length", p.count)
            f = stack.enter_context(open("/dev/r"+device, "r+b" if args.apply else "rb", buffering=0))
            require(stat.S_ISCHR(os.fstat(f.fileno()).st_mode), "expected raw slice")
            files.append(f)
        if args.apply and not created:
            phrase = "install " + disk
            require(input(f"Write these slices only? Type '{phrase}': ") == phrase, "cancelled")
        require(inspect() == targets, "partition map changed")
        install(files, data, args.apply, newly_allocated=bool(created))
    print("Installed and verified" if args.apply else "Preflight passed. No writes.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError, EOFError) as err:
        sys.exit(f"install_disk: {err}")
