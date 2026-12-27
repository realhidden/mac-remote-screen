#!/usr/bin/env python3
"""Compare radiotap signal/noise distributions between two captures.

A continuous TX tone from the card cannot be decoded as an 802.11 frame, but if
it radiates on-channel it must change what a monitor-mode receiver reports: either new
undecodable frames appear, or the noise floor / signal strengths of frames that
are already there shift.  This compares both.
"""
import struct
import sys
from collections import Counter

ITHTAPE = {1: ("b", 1), 2: ("H", 2), 3: ("b", 1), 4: ("B", 1), 5: ("i", 4),
           6: ("b", 1), 7: ("H", 2), 8: ("Q", 2), 9: ("q", 2), 10: ("i", 4),
           11: ("I", 4), 12: ("H", 2), 13: ("H", 2), 14: ("b", 1), 15: ("Q", 2),
           16: ("q", 2), 17: ("b", 1), 18: ("i", 4), 19: ("I", 4), 20: ("b", 1)}
# bit0 is it_tstamp (u64) and bit30 is the extension bit; both are skipped by
# this tool because only signal/noise/flags are compared.  Field alignment is
# relative to the start of the radiotap header body (the u32 present mask).
SKIPPED = {0: 8, 30: 4}


def present(pcap):
    out = []
    with open(pcap, "rb") as f:
        data = f.read()
    magic = data[:4]
    if magic[:2] == b"\xd4\xc3":
        endian = "<"
    elif magic[:2] == b"\xc3\xd4":
        endian = ">"
    else:
        raise SystemExit("not a pcap: %r" % magic)
    off = 24
    while off + 16 <= len(data):
        ts_hi, ts_lo, incl, total = struct.unpack(endian + "IIII", data[off:off + 16])
        off += 16
        pkt = data[off:off + incl]
        off += incl
        if len(pkt) < 8:
            continue
        # radiotap: it_version=0, it_pad=0, it_len LE always (spec fixed LE)
        if pkt[0] != 0:
            out.append((None, None, None, pkt))
            continue
        rtlen = struct.unpack("<H", pkt[2:4])[0]
        if rtlen < 8 or rtlen > len(pkt):
            out.append((None, None, None, pkt))
            continue
        hdr = pkt[4:rtlen]
        it_present = struct.unpack("<I", hdr[:4])[0]
        pos = 8
        fields = {}
        for bit in range(32):
            if not (it_present & (1 << bit)):
                continue
            if bit in SKIPPED:
                size = SKIPPED[bit]
                while pos % min(size, 8):
                    pos += 1
                pos += size
                continue
            typ, size = ITHTAPE[bit]
            # alignment relative to the start of the radiotap header body
            while pos % size:
                pos += 1
            if pos + size > len(hdr):
                break
            fields[bit] = struct.unpack(endian + typ, hdr[pos:pos + size])[0]
            pos += size
        out.append((fields.get(6), fields.get(7), fields.get(8), pkt))
    return out


def stats(name, pkts):
    signals = Counter()
    noise = Counter()
    decoded = 0
    undecodable = 0
    for sig, noi, flags, pkt in pkts:
        if sig is not None:
            signals[sig] += 1
        if noi is not None:
            noise[noi] += 1
        # radiotap RX_FLAGS (bit6) FERR|SCERR bits 0..3 -> bad decode marker
        if flags is not None and (flags & 0x0f):
            undecodable += 1
        else:
            decoded += 1
    n = len(pkts)
    print("== %s: %d packets" % (name, n))
    if signals:
        vals = sorted(signals)
        tot = sum(signals.values())
        mean = sum(v * c for v, c in signals.items()) / tot
        print("   signal dBm range %d..%d  mean %.2f" % (vals[0], vals[-1], mean))
        top = signals.most_common(12)
        print("   common signal values: " + ", ".join("%d:%d" % (v, c) for v, c in top))
    if noise:
        vals = sorted(noise)
        tot = sum(noise.values())
        mean = sum(v * c for v, c in noise.items()) / tot
        print("   noise dBm range %d..%d  mean %.2f" % (vals[0], vals[-1], mean))
        print("   common noise values: " + ", ".join("%d:%d" % (v, c) for v, c in noise.most_common(12)))
    print("   frames with error flags: %d   without: %d" % (undecodable, decoded))
    return signals, noise


def main():
    a = present(sys.argv[1])
    b = present(sys.argv[2])
    sa, na = stats(sys.argv[1], a)
    sb, nb = stats(sys.argv[2], b)
    print("\n== delta (%s minus %s)" % (sys.argv[2], sys.argv[1]))
    print("   packet count: %+d" % (len(b) - len(a)))
    allsig = sorted(set(sa) | set(sb))
    moved = [(v, sb.get(v, 0) - sa.get(v, 0)) for v in allsig]
    moved = [(v, d) for v, d in moved if abs(d) >= 5]
    if moved:
        print("   signal-count shifts (>=5): " + ", ".join("%d:%+d" % (v, d) for v, d in moved))
    else:
        print("   no signal-value distribution shift >=5 counts")
    allnoise = sorted(set(na) | set(nb))
    nmoved = [(v, nb.get(v, 0) - na.get(v, 0)) for v in allnoise]
    nmoved = [(v, d) for v, d in nmoved if abs(d) >= 5]
    if nmoved:
        print("   noise-count shifts (>=5): " + ", ".join("%d:%+d" % (v, d) for v, d in nmoved))
    else:
        print("   no noise-value distribution shift >=5 counts")


def seconds(pcap):
    """Wall-clock span covered by a capture; packet counts are only comparable
    per second because tcpdump is stopped by `timeout`, not by a frame budget."""
    with open(pcap, "rb") as f:
        data = f.read()
    endian = "<" if data[:2] == b"\xd4\xc3" else ">"
    off = 24
    stamps = []
    while off + 16 <= len(data):
        ts_hi, ts_lo, incl, _ = struct.unpack(endian + "IIII", data[off:off + 16])
        off += 16
        stamps.append(ts_hi + ts_lo / 1e6)
        off += incl
    if len(stamps) < 2:
        return 0.0
    return max(stamps) - min(stamps)


def rate_report(files):
    print("\n== per-second rates")
    for path in files:
        pkts = present(path)
        dur = seconds(path)
        buckets = Counter()
        for sig, _noi, _fl, _p in pkts:
            if sig is None:
                buckets["none"] += 1
            elif sig <= -110:
                buckets["<=-110"] += 1
            elif sig == 0:
                buckets["0"] += 1
            else:
                buckets["other"] += 1
        n = len(pkts)
        if dur <= 0:
            dur = 1.0
        parts = ", ".join("%s %.1f/s" % (k, v / dur) for k, v in sorted(buckets.items()))
        print("   %-34s %5d pkts in %5.2fs  total %6.1f/s | %s"
              % (path.rsplit("/", 1)[-1], n, dur, n / dur, parts))


if __name__ == "__main__":
    if sys.argv[1] == "--rates":
        rate_report(sys.argv[2:])
    else:
        main()
