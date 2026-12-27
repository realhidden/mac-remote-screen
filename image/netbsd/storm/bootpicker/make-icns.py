#!/usr/bin/env python3
"""logo.png -> disk/ and usb/: what the Mac's Option screen shows for an installed system and for
the stick (needs macOS's sips). it32/t8mk (128x128, RLE) is for the firmware of old Macs; the PNG
sizes are for everything newer. The names (disk_label, disk_label_2x) were made on an HFS+ volume
with: bless --folder DIR --label "MacRemoteScreen USB"

A file has the same size in both: mrs-install copies the stick's boot volume sector by sector and
puts the disk/ bytes where the usb/ ones are."""
import os, struct, subprocess, tempfile, zlib
here = os.path.dirname(os.path.abspath(__file__))

CELL = 12.8     # the logo is drawn on a 40x40 grid
STICK = [
    "..########..",
    "..#wwwwww#..",
    "..#w#ww#w#..",
    "..#w#ww#w#..",
    "..#wwwwww#..",
    "############",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyyyyyyoo#",
    "#yyyy##yyoo#",
    "#yyyy##yyoo#",
    "#yyyyyyyyoo#",
    "############",
]
INK = {"#": (24, 20, 37), "w": (222, 226, 232), "y": (255, 200, 10), "o": (222, 160, 0)}

def png(size, logo):
    with tempfile.TemporaryDirectory() as d:
        out = d + "/i.png"
        subprocess.run(["sips", "-s", "format", "png", "-z", str(size), str(size), logo, "--out", out],
                       check=True, stdout=subprocess.DEVNULL)
        return open(out, "rb").read()

def rgba(data):
    at, idat = 8, b""
    while at < len(data):
        n, t = struct.unpack(">I4s", data[at:at + 8])
        c = data[at + 8:at + 8 + n]
        if t == b"IHDR":
            w, h, depth, kind = struct.unpack(">IIBB", c[:10])
            assert (depth, kind) == (8, 6), "want 8-bit RGBA"
        elif t == b"IDAT":
            idat += c
        at += 12 + n
    raw, out, prev = zlib.decompress(idat), bytearray(), bytearray(w * 4)
    for y in range(h):
        f, row = raw[y * (w * 4 + 1)], bytearray(raw[y * (w * 4 + 1) + 1:(y + 1) * (w * 4 + 1)])
        for i in range(w * 4):
            a, b, c = (row[i - 4] if i > 3 else 0), prev[i], (prev[i - 4] if i > 3 else 0)
            p = a + b - c
            paeth = min((abs(p - a), 0, a), (abs(p - b), 1, b), (abs(p - c), 2, c))[2]
            row[i] = (row[i] + (0, a, b, (a + b) // 2, paeth)[f]) & 255
        out += row
        prev = row
    return bytes(out)

def rle(b):
    out, i = bytearray(), 0
    while i < len(b):
        n = 1
        while i + n < len(b) and n < 130 and b[i + n] == b[i]:
            n += 1
        if n >= 3:
            out += bytes([n + 125, b[i]])
            i += n
            continue
        j = i
        while j < len(b) and j - i < 128 and not (j + 2 < len(b) and b[j] == b[j + 1] == b[j + 2]):
            j += 1
        out += bytes([j - i - 1]) + b[i:j]
        i = j
    return bytes(out)

def encode(px, w):
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    rows = b"".join(b"\0" + px[i:i + w * 4] for i in range(0, len(px), w * 4))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, len(px) // w // 4, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))

def with_stick(px, w=512, left=27, top=22):
    px = bytearray(px)
    for y in range(w):
        for x in range(w):
            r, c = int(y / CELL) - top, int(x / CELL) - left
            if 0 <= r < len(STICK) and 0 <= c < len(STICK[0]) and STICK[r][c] != ".":
                px[(y * w + x) * 4:(y * w + x) * 4 + 4] = bytes(INK[STICK[r][c]] + (255,))
    return bytes(px)

def icns(logo, pad=0):
    px = rgba(png(128, logo))
    big = png(512, logo)
    if pad:     # a comment in the last picture
        t = b"tEXtComment\0" + b" " * (pad - 20)
        big = big[:-12] + struct.pack(">I", len(t) - 4) + t + struct.pack(">I", zlib.crc32(t)) + big[-12:]
    parts = [(b"it32", bytes(4) + b"".join(rle(px[c::4]) for c in range(3))), (b"t8mk", px[3::4]),
             (b"ic07", png(128, logo)), (b"ic08", png(256, logo)), (b"ic09", big)]
    body = b"".join(t + struct.pack(">I", len(d) + 8) + d for t, d in parts)
    return b"icns" + struct.pack(">I", len(body) + 8) + body

def label(name):
    d = open(f"{here}/{name}", "rb").read()
    w, h = struct.unpack(">HH", d[1:5])
    return w, h, d[5:]

def widen(name, to):
    """Empty columns on both sides, so that the short name takes as many bytes as the long one."""
    w, h, px = label(name)
    left = (to - w) // 2
    rows = b"".join(bytes(left) + px[y * w:y * w + w] + bytes(to - w - left) for y in range(h))
    open(f"{here}/{name}", "wb").write(struct.pack(">BHH", 1, to, h) + rows)

with tempfile.TemporaryDirectory() as d:
    logos = {"disk": here + "/logo.png", "usb": d + "/usb.png"}
    open(logos["usb"], "wb").write(encode(with_stick(rgba(png(512, logos["disk"]))), 512))
    sizes = {k: len(icns(v)) for k, v in logos.items()}
    want = max(sizes.values()) + 64
    for k, v in logos.items():
        out = icns(v, want - sizes[k])
        assert len(out) == want
        open(f"{here}/{k}/VolumeIcon.icns", "wb").write(out)
for n in ("disk_label", "disk_label_2x"):
    widen("disk/" + n, label("usb/" + n)[0])
