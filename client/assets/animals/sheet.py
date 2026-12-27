#!/usr/bin/env python3
"""Take the newest gen/<animal>/*.png as <animal>-source.png, run prep, and draw a contact
sheet of every sprite in one colour:  python3 sheet.py out.png [r,g,b]"""
import glob, os, subprocess, sys, struct
from PIL import Image, ImageDraw
HERE = os.path.dirname(os.path.abspath(__file__))
names = [l.split("|")[0] for l in open(os.path.join(HERE, "animals.txt")) if l.strip() and not l.startswith("#")]
tint = tuple(int(x) for x in (sys.argv[2] if len(sys.argv) > 2 else "235,64,52").split(","))
sprites = []
for n in names:
    a = n.lower()
    gen = sorted(glob.glob(os.path.join(HERE, "gen", a, "*.png")))
    if gen:
        os.replace(gen[-1], os.path.join(HERE, f"{a}-source.png"))
        for g in gen[:-1]:
            os.remove(g)
    if os.path.exists(os.path.join(HERE, f"{a}-source.png")):
        subprocess.run([sys.executable, os.path.join(HERE, "prep.py"), a], check=True)
    p = os.path.join(HERE, f"{a}.spr")
    if os.path.exists(p):
        d = open(p, "rb").read(); w, h, k = struct.unpack("<HHB", d[4:9])
        pal = [(d[9 + 4 * i] == 1, tuple(d[10 + 4 * i:13 + 4 * i])) for i in range(k)]
        sprites.append((n, w, h, pal, d[9 + 4 * k:9 + 4 * k + w * h]))
cols, s, cell = 8, 2, 230
img = Image.new("RGB", (cols * cell, ((len(sprites) + cols - 1) // cols) * cell), (0, 0, 0))
dr = ImageDraw.Draw(img)
for n, (name, w, h, pal, idx) in enumerate(sprites):
    ox, oy = (n % cols) * cell + 8, (n // cols) * cell + 8
    sc = min(s, (cell - 30) // max(w, h)) or 1
    for j in range(h):
        for i in range(w):
            p = idx[j * w + i]
            if p == 255:
                continue
            t, v = pal[p]
            c = tuple(min(255, tint[q] * v[0] // 200) for q in range(3)) if t else v
            dr.rectangle([ox + i * sc, oy + j * sc, ox + i * sc + sc - 1, oy + j * sc + sc - 1], fill=c)
    dr.text((ox, oy + cell - 24), name, fill=(200, 200, 210))
img.save(sys.argv[1])
