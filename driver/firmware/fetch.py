#!/usr/bin/env python3
"""Get the firmware we may not hand out: cut it from its owners' own downloads.

  fetch.py [directory]      default: this one, where the image build looks for it

recipe.json says which bytes of which download make up each file, and what the result must be.
The Mac app follows the same recipe when it writes a stick (server/Sources/StickWriter/Firmware.swift).
Needs curl.
"""
import gzip, hashlib, json, lzma, os, struct, subprocess, sys, tarfile, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def swap(b, n):
    return b"".join(b[i:i + n][::-1] for i in range(0, len(b), n))


def initvals(b):
    """Broadcom's {u16 register, u16 width, u32 value} records in b43-fwcutter's packed form."""
    out = b""
    for reg, width, value in struct.iter_unpack("<HHI", b):
        out += struct.pack(">HI", reg | 0x8000, value) if width == 4 else struct.pack(">HH", reg, value)
    return out


OPS = {"copy": lambda b: b, "swap16": lambda b: swap(b, 2), "swap32": lambda b: swap(b, 4), "iv": initvals}


def main(out):
    recipe = json.load(open(f"{HERE}/recipe.json"))
    with tempfile.TemporaryDirectory() as tmp:
        for name, s in recipe["sources"].items():
            print(f"{s['owner']}: {s['url'].rsplit('/', 1)[-1]}" + (f" ({s['range']})" if "range" in s else ""), flush=True)
            subprocess.run(["curl", "-fsSL", "-o", f"{tmp}/{name}", *(["-r", s["range"]] if "range" in s else []), s["url"]], check=True)
            if hashlib.sha256(open(f"{tmp}/{name}", "rb").read()).hexdigest() != s["sha256"]:
                sys.exit(f"{s['url']} is not the file it was")
        cache = {}

        def data(src, member):
            if (src, member) not in cache:
                if member:
                    with tarfile.open(f"{tmp}/{src}") as t:
                        cache[src, member] = t.extractfile(member).read()
                else:   # a range may end inside the next stream: only the first one counts
                    cache[src, member] = lzma.LZMADecompressor().decompress(open(f"{tmp}/{src}", "rb").read())
            return cache[src, member]

        for f in recipe["files"]:
            b = b""
            for p in f["parts"]:
                b += bytes.fromhex(p["hex"]) if "hex" in p else \
                    OPS[p["op"]](data(p["src"], p.get("member"))[p["at"]:p["at"] + p["size"]])
            if f.get("gunzip"):
                b = gzip.decompress(b)
            if hashlib.sha256(b).hexdigest() != f["sha256"]:
                sys.exit(f"{f['name']}: not the expected result")
            path = os.path.join(out, f["name"])
            os.makedirs(os.path.dirname(path), exist_ok=True)
            open(path, "wb").write(b)
    print(f"{len(recipe['files'])} files in {out}")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else HERE)
