#!/usr/bin/env python3
"""
wlbox-dump.py [--phy] [--force] [snap | watch SECS | phydump | pdbg N]

phydump: every AC-PHY register 0x000-0xfff as "reg value" lines (table
ports 0x00d-0x012 skipped), the same format as tools/phydump.c on the
NetBSD side - diff the two.  pdbg N: N reads of MMIO 0x158 (phydebug),
histogram plus the run sequences around PDBG_TXF (bit 2) onsets, as
tools/psmpc does on NetBSD.  A TX path whose PA never keys shows
40 -> 45*~118 -> 41*~27 -> 40 per try; on wl the PA must key.

The wl half of a ucode42 TX comparison: run on Linux with Broadcom's hybrid
wl.ko (broadcom-sta 6.30.223.271 - the same blob, hence the same ucode42, the
port loads) driving the same BCM4360, and read the cells that stay frozen when
the port's TX is dead.  "dead" is that value with the MAC running (
this script never suspends the MAC, so do not compare with suspended reads):

  SHM byte 0x0084 (word 0x42)   TX-start chain state      dead: 0x0001
  SHM byte 0x10ce (word 0x867)  TX-start commit counter   dead: 0x0000
  SHM byte 0x0866 (word 0x433)  txstart_count             dead: 0x0000
  SHM byte 0x0816 (ShmIndir[0x40B]) protection word       dead: 0x0000
  SHM byte 0x0954 (word 0x4AA)  engine pointer            dead: 0x001d
  macstat txallfrm / txrtsfrm / rxrsptmout (SHM byte 0xE0 block)
          dead: all three +91 per 13 queued frames (7 tries each, 0 acked)

--phy also samples what pawatch reads: PHY RfseqStatus0 0x403,
RfseqTrigger 0x402, OverrideTxPus0 0x720, radio PA2G_CFG1 0x6f/0x26f.

Access is the same select-then-read as d11shm (0x160/0x164 SHM,
0x3fc/0x3fe PHY, 0x3d8/0x3da radio), so it RACES wl's own use of those
windows: keep runs short.  Plain MMIO (0x120/0x128) is race-free.
Needs root and, on kernels with IO_STRICT_DEVMEM, `iomem=relaxed`.
"""
import mmap
import os
import struct
import sys
import time

D11_BASE = 0x18001000           # cfg 0x80 must already point here
SHM = [("w42", 0x0084), ("w867", 0x10ce), ("txstart", 0x0866),
       ("prot40b", 0x0816), ("w4aa", 0x0954)]
MACSTAT = [("txallfrm", 0), ("txrtsfrm", 1), ("rxrsptmout", 42)]


def find_dev():
    root = "/sys/bus/pci/devices"
    for d in sorted(os.listdir(root)):
        p = os.path.join(root, d)
        ven = open(p + "/vendor").read().strip()
        dev = open(p + "/device").read().strip()
        if ven == "0x14e4" and dev == "0x43a0":
            return p
    sys.exit("no 14e4:43a0 found")


class D11:
    def __init__(self, path):
        with open(path + "/config", "rb") as f:
            f.seek(0x80)
            self.win = struct.unpack("<I", f.read(4))[0]
        fd = os.open(path + "/resource0", os.O_RDWR | os.O_SYNC)
        self.mm = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED,
                            mmap.PROT_READ | mmap.PROT_WRITE)
        self.r16 = memoryview(self.mm).cast("H")
        self.r32 = memoryview(self.mm).cast("I")

    def rd16(self, off):
        return self.r16[off >> 1]

    def wr16(self, off, v):
        self.r16[off >> 1] = v

    def rd32(self, off):
        return self.r32[off >> 2]

    def wr32(self, off, v):
        self.r32[off >> 2] = v

    def shm(self, byteoff):
        self.wr32(0x160, (1 << 16) | (byteoff >> 2))
        self.rd32(0x160)
        return self.rd16(0x164 + (byteoff & 2))

    def phy(self, reg):
        self.wr16(0x3fc, reg)
        self.rd16(0x3fc)
        return self.rd16(0x3fe)

    def radio(self, reg):
        self.wr16(0x3d8, reg)
        self.rd16(0x3d8)
        return self.rd16(0x3da)

    def cells(self):
        v = {n: self.shm(o) for n, o in SHM}
        v.update({n: self.shm(0xe0 + 2 * i) for n, i in MACSTAT})
        return v


def snap(d):
    print("cfg 0x80 window 0x%08x" % d.win)
    print("MACCTL 0x%08x  MACINTSTATUS 0x%08x" % (d.rd32(0x120), d.rd32(0x128)))
    for n, v in d.cells().items():
        print("%-11s 0x%04x" % (n, v))


def watch(d, secs, phy):
    first = last = d.cells()
    changes = {n: 0 for n in first}
    regs = [("rfseqst", lambda: d.phy(0x403)), ("trg", lambda: d.phy(0x402)),
            ("txpus", lambda: d.phy(0x720)), ("pa0", lambda: d.radio(0x6f)),
            ("pa1", lambda: d.radio(0x26f))] if phy else []
    nz = {n: 0 for n, _ in regs}
    orv = {n: 0 for n, _ in regs}
    seen = {n: set() for n, _ in regs}
    samples = 0
    end = time.monotonic() + secs
    while time.monotonic() < end:
        cur = d.cells()
        for n in cur:
            if cur[n] != last[n]:
                changes[n] += 1
        last = cur
        for n, f in regs:
            v = f()
            nz[n] += v != 0
            orv[n] |= v
            if len(seen[n]) < 16:
                seen[n].add(v)
        samples += 1
    print("%d samples over %d s, MACCTL 0x%08x" % (samples, secs, d.rd32(0x120)))
    print("%-11s %6s %6s %6s %7s" % ("cell", "first", "last", "delta", "changes"))
    for n in first:
        print("%-11s 0x%04x 0x%04x %6u %7u" % (n, first[n], last[n],
              (last[n] - first[n]) & 0xffff, changes[n]))
    for n, _ in regs:
        print("%-8s nz %u/%u  or 0x%04x  values %s" % (n, nz[n], samples, orv[n],
              " ".join("%04x" % v for v in sorted(seen[n]))))


def phydump(d):
    for r in range(0x1000):
        if 0x00d <= r <= 0x012:
            continue
        print("%03x %04x" % (r, d.phy(r)))


def pdbg(d, n):
    runs = []
    for _ in range(n):
        v = d.rd32(0x158)
        if runs and runs[-1][0] == v:
            runs[-1][1] += 1
        else:
            runs.append([v, 1])
    hist = {}
    for v, c in runs:
        hist[v] = hist.get(v, 0) + c
    for v in sorted(hist):
        print("phydebug %08x %d" % (v, hist[v]))
    shown = 0
    for i in range(1, len(runs)):
        if runs[i][0] & 4 and not runs[i - 1][0] & 4 and shown < 12:
            print("txf@%d: %s" % (i, " ".join(
                "%x*%d" % tuple(r) for r in runs[max(0, i - 6):i + 10])))
            shown += 1


def main():
    args = sys.argv[1:]
    phy = "--phy" in args
    force = "--force" in args
    args = [a for a in args if not a.startswith("--")]
    d = D11(find_dev())
    if d.win != D11_BASE and not force:
        sys.exit("cfg 0x80 = 0x%08x, not the d11 core 0x%08x (wl parked the "
                 "window elsewhere); retry, or --force" % (d.win, D11_BASE))
    if not args or args[0] == "snap":
        snap(d)
    elif args[0] == "watch":
        watch(d, int(args[1]) if len(args) > 1 else 10, phy)
    elif args[0] == "phydump":
        phydump(d)
    elif args[0] == "pdbg":
        pdbg(d, int(args[1]) if len(args) > 1 else 3000000)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
