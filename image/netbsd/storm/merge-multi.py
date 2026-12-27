#!/usr/bin/env python3
"""Join the PowerPC stick and the Intel stick into one that starts every Mac.

  merge-multi.py out/mrs-netbsd-macppc.img out/mrs-netbsd-x86-apm.img out/mrs-netbsd-multi.img

Both have an Apple partition map; the new one lists the partitions of both, copied as they are:

  2 bootstrap   3 root                       PowerPC: Open Firmware starts partition 2, the kernel
                                             takes the only NetBSD/MACPPC partition as its root
  4 MRSBOOT     5 mrs-root   6 mrs-root32    Intel: the firmware reads MRSBOOT, the rest goes by name
  7 mrs-setup                                WiFi, ssh key and firmware from the Mac app; empty here.
                                             No system mounts it (client/src/setup.rs)

PowerPC comes first so that its partitions keep their numbers (`boot usb1/disk@1:2,\\ofboot.b`).
"""
import struct, sys

BLK, ALIGN = 512, 2048
PPC = ["bootstrap", "root"]
INTEL = ["MRSBOOT", "mrs-root", "mrs-root32"]
SETUP = (b"mrs-setup", b"MRS_Setup", (8 << 20) // BLK)


def entries(f, names):
    f.seek(BLK)
    n = struct.unpack(">I", f.read(BLK)[4:8])[0]
    found = [f.read(BLK) for _ in range(n - 1)]
    got = [e[16:48].split(b"\0")[0].decode() for e in found]
    if got != names or any(e[:2] != b"PM" for e in found):
        sys.exit(f"{f.name}: expected the partitions {names}, got {got}")
    return found


def main(ppc, intel, out):
    with open(ppc, "rb") as a, open(intel, "rb") as b, open(out, "wb") as o:
        parts = [(a, e) for e in entries(a, PPC)] + [(b, e) for e in entries(b, INTEL)]
        count, pos, table = len(parts) + 2, 64, []
        for f, e in parts:
            start, size = struct.unpack(">II", e[8:16])
            if f is b:
                pos = -(-pos // ALIGN) * ALIGN
            elif pos % 8:
                pos += 8 - pos % 8
            table.append(e[:4] + struct.pack(">II", count, pos) + e[12:])
            f.seek(start * BLK)
            o.seek(pos * BLK)
            left = size * BLK
            while left:
                data = f.read(min(left, 1 << 20))
                if not data:
                    sys.exit(f"{f.name} is cut short")
                o.write(data)
                left -= len(data)
            pos += size
        pos = -(-pos // ALIGN) * ALIGN
        name, kind, size = SETUP
        table.append((b"PM\0\0" + struct.pack(">III", count, pos, size) + name.ljust(32, b"\0") +
                      kind.ljust(32, b"\0") + struct.pack(">III", 0, size, 0x33)).ljust(BLK, b"\0"))
        pos += size
        total = -(-pos // ALIGN) * ALIGN
        o.truncate(total * BLK)
        o.seek(0)
        o.write(struct.pack(">2sHI", b"ER", BLK, total).ljust(BLK, b"\0"))
        a.seek(BLK)
        own = a.read(BLK)      # the map's own entry
        o.write(own[:4] + struct.pack(">I", count) + own[8:])
        o.write(b"".join(table))
    print(f"{out}: {total * BLK >> 20} MiB")


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    main(*sys.argv[1:])
