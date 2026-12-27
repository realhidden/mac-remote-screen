#!/usr/bin/env python3
"""Turn a generated pixel-art animal (<name>-source.png) into <name>.spr for the client.

The source is pixel art drawn big (ChatGPT renders ~12 screen px per sprite px) on flat
black, with the body in neutral greys so it can be recoloured. Black, because the sprite is
drawn on the black standby screen: whatever the generator blends into the edges fades toward
black too, and a dark marking dropped as "background" looks the same as drawn. This finds the pixel grid,
samples each cell (median colour), drops the magenta, and writes a palette-indexed sprite:

    b"SPR1", width u16, height u16, ncolours u8,
    ncolours x (kind u8, r, g, b)      kind 0 = fixed colour, 1 = tint (r = brightness 0-255)
    width*height bytes: palette index, 255 = transparent

"Tint" pixels are the light, nearly grey ones (the fur): the client draws them as the
machine's colour scaled by their brightness, so one sprite serves every colour name.

    python3 client/assets/animals/prep.py leopard      (needs Pillow)
    python3 client/assets/animals/prep.py leopard --preview out.png
"""
import os, struct, sys
from statistics import median
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))


def grid(img, axis):
    """(pixel size, offset) of the art's pixel grid along `axis` (0 = x), to 0.01 px.

    A candidate grid is scored by rebuilding the image from one colour per cell (the cell
    centre) and measuring how far that is from the original: the true grid rebuilds it best.
    Candidates sit around the FFT period of where colours change. Half-pixel steps were not
    enough: 11.5 against a true 11.6 drifts a whole cell over ~100 cells, and the doubled or
    dropped column looked like a non-integer upscale.
    """
    import numpy as np
    a = np.asarray(img).astype(np.int16)
    if axis == 1:
        a = a.transpose(1, 0, 2)
    a = a[::3]                                    # every third line is plenty
    n = a.shape[1]
    edge = (np.abs(np.diff(a, axis=1)).sum(axis=2) > 60).sum(axis=0).astype(float)
    sig = edge - edge.mean()
    f = np.abs(np.fft.rfft(sig))
    freqs = np.fft.rfftfreq(len(sig))
    band = (freqs > 1 / 18) & (freqs < 1 / 6)   # ChatGPT's pixel art: ~7-16 px per art pixel
    p0 = 1 / freqs[band][np.argmax(f[band])]
    lit = a.max(axis=2) > 28                     # ignore the black background
    x = np.arange(n)
    best = None
    for P in np.arange(p0 - 0.6, p0 + 0.6, 0.02):
        for off in np.arange(0, P, P / 8):
            cell = np.floor((x - off) / P)
            centre = np.clip(np.round(off + (cell + 0.5) * P).astype(int), 0, n - 1)
            err = np.abs(a[:, centre] - a).sum(axis=2)[lit].mean()
            if best is None or err < best[0]:
                best = (err, P, off)
    _, P, off = best
    for P2 in np.arange(P - 0.03, P + 0.03, 0.01):  # and finer
        for o2 in np.arange(off - P / 8, off + P / 8, P / 32):
            cell = np.floor((x - o2) / P2)
            centre = np.clip(np.round(o2 + (cell + 0.5) * P2).astype(int), 0, n - 1)
            err = np.abs(a[:, centre] - a).sum(axis=2)[lit].mean()
            if err < best[0]:
                best = (err, P2, o2)
    return float(best[1]), float(best[2]) % float(best[1])


def borders(img, axis, P, off):
    """Cell borders along `axis`, each snapped to the real colour edge nearest to where the
    fitted grid puts it. Generated pixel art is not on a perfect grid - its pixels drift a little
    in size across the image - so a fixed grid, however exact, splits or merges some of them, and
    that reads as a non-integer upscale. Snapping (and carrying the drift forward) makes each art
    pixel exactly one sprite pixel."""
    import numpy as np
    a = np.asarray(img).astype(np.int16)
    if axis == 1:
        a = a.transpose(1, 0, 2)
    n = a.shape[1]
    edge = np.zeros(n + 1)
    edge[1:n] = (np.abs(np.diff(a, axis=1)).sum(axis=2) > 60).sum(axis=0)   # edge[i]: between i-1, i
    out = [off]
    while out[-1] + P < n:
        want = out[-1] + P
        lo, hi = int(want - 0.3 * P), int(want + 0.3 * P) + 1
        lo, hi = max(lo, int(out[-1]) + 1), min(hi, n)
        win = edge[lo:hi]
        # snap only to a clear edge; on flat stretches keep the grid's own spacing
        nxt = lo + int(np.argmax(win)) if win.size and win.max() >= 0.5 * max(edge.max(), 1) * 0.1 else want
        out.append(float(nxt))
    return out


def is_bg(c):
    return max(c) < 28  # black, and the generator's near-black noise


def classify(c):
    r, g, b = c
    mx, mn = max(c), min(c)
    sat = (mx - mn) / mx if mx else 0
    if sat < 0.20 and mx >= 60:  # navy outline (#1b1f3a) is sat 0.53: stays fixed
        return 1, (r + g + b) // 3   # fur: tint by brightness
    return 0, c


def build(name):
    im = Image.open(os.path.join(HERE, f"{name}-source.png")).convert("RGB")
    W, H = im.size
    px = im.load()
    P, ox = grid(im, 0)
    Py, oy = grid(im, 1)
    bx, by = borders(im, 0, P, ox), borders(im, 1, Py, oy)
    cols, rows = len(bx) - 1, len(by) - 1
    cells = []
    for j in range(rows):
        row = []
        for i in range(cols):
            cw, chh = bx[i + 1] - bx[i], by[j + 1] - by[j]
            x0, y0 = int(bx[i] + cw * 0.25), int(by[j] + chh * 0.25)
            x1, y1 = int(bx[i] + cw * 0.75), int(by[j] + chh * 0.75)
            s = [px[x, y] for x in range(x0, max(x1, x0 + 1)) for y in range(y0, max(y1, y0 + 1))]
            c = tuple(int(median(v[k] for v in s)) for k in range(3))
            row.append(None if is_bg(c) else classify(c))
        cells.append(row)
    # crop to the drawn pixels
    ys = [j for j in range(rows) if any(cells[j])]
    xs = [i for i in range(cols) if any(cells[j][i] for j in range(rows))]
    cells = [r[xs[0]:xs[-1] + 1] for r in cells[ys[0]:ys[-1] + 1]]
    h, w = len(cells), len(cells[0])
    # palette: merge near colours (fixed) and near brightnesses (tint)
    pal, idx = [], []
    def key(e):
        kind, v = e
        return (kind, v // 16) if kind == 1 else (kind, tuple(x // 20 for x in v))
    seen = {}
    for r in cells:
        line = []
        for e in r:
            if e is None:
                line.append(255)
                continue
            k = key(e)
            if k not in seen:
                assert len(pal) < 255, "too many colours"
                seen[k] = len(pal)
                pal.append(e)
            line.append(seen[k])
        idx.append(line)
    out = bytearray(b"SPR1") + struct.pack("<HHB", w, h, len(pal))
    for kind, v in pal:
        out += bytes([kind, v, 0, 0]) if kind == 1 else bytes([kind, *v])
    for line in idx:
        out += bytes(line)
    open(os.path.join(HERE, f"{name}.spr"), "wb").write(out)
    print(f"{name}: grid {P:.2f} x {Py:.2f} px, {w}x{h} sprite px, {len(pal)} colours "
          f"({sum(1 for k, _ in pal if k == 1)} tint)")
    return w, h, pal, idx


def preview(w, h, pal, idx, path, colours=((205, 40, 40), (60, 110, 230), (40, 190, 170))):
    s = 3
    img = Image.new("RGB", (len(colours) * (w * s + 20), h * s + 20), (0, 0, 0))
    for n, base in enumerate(colours):
        for j in range(h):
            for i in range(w):
                p = idx[j][i]
                if p == 255:
                    continue
                kind, v = pal[p]
                c = tuple(min(255, base[k] * v // 200) for k in range(3)) if kind == 1 else v
                for dy in range(s):
                    for dx in range(s):
                        img.putpixel((10 + n * (w * s + 20) + i * s + dx, 10 + j * s + dy), c)
    img.save(path)


if __name__ == "__main__":
    w, h, pal, idx = build(sys.argv[1])
    if "--preview" in sys.argv:
        preview(w, h, pal, idx, sys.argv[sys.argv.index("--preview") + 1])
