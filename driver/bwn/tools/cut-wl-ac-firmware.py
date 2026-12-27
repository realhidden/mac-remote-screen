#!/usr/bin/env python3
"""Cut the AC-PHY firmware and PHY data tables out of Broadcom's wl driver binary.

The wl hybrid driver (broadcom-sta 6.30.223.x) carries its firmware as data
objects in the prebuilt wlc_hybrid.o_shipped, one object per blob with a
symbol name and usually an st_size - the same layout b43-fwcutter walks in
the 5.x drivers that the older cores' blobs come
from.  fwcutter 019 does not know the 6.30.223.271 md5
(and its tables are per-file offsets, so it cannot be pointed at it), so
this cuts by symbol table directly: parse the ELF, locate .rodata, take each
blob's byte range and st_size.

Format conversion, byte for byte what b43-fwcutter does (build_ivs() and
swap_endianness_ucode() in its fwcutter.c): the .fw files are big-endian
with an 8-byte struct b43_fw_header { u8 type; u8 ver; pad[2]; be32 size }.
Microcode: each little-endian u32 of the source array becomes a big-endian
u32; the size field is the body length in bytes.  Initvals: the source is an
array of 8-byte records { u16 reg; u16 size (2 or 4); u32 val }, each record
becoming one b43 IV entry - be16(reg | 0x8000 for 32-bit accesses) followed
by the be32/be16 value; the size field is the record count.  Every check
fwcutter makes on the records is made here too, so a mis-cut dies at the
keyboard, not on the chip.

Blobs cut (d11 core rev -> microcode + initvals pair):

    40 -> ucode40        ac0initvals40  / ac0bsinitvals40
    41 -> ucode41        ac2initvals41  / ac2bsinitvals41
    42 -> ucode42        ac1initvals42  / ac1bsinitvals42
    43 -> ucode43        ac3initvals43  / ac3bsinitvals43
    46 -> ucode46        ac6initvals46  / ac6bsinitvals46

Output: <outdir>/ucodeNN.fw and <outdir>/acN{,bs}initvalsNN.fw, ready for
/libdata/firmware/bwn/v4/ (the names match what bwn(4) asks firmload for,
which matches upstream b43 minus the directory).

The same binary holds the data tables the AC-PHY and radio 2069 need (channel
tuning, TX gain, radio defaults, ...). They go into <outdir>/acphy2069.fw, which
b43_phy_ac loads like firmware. Layout, everything big-endian:

    header   u8 't', u8 version 1, u8 pad[2], u32 number of records
    record   char name[8] (NUL padded), u32 count, u32 width (1, 2 or 4),
             count elements of width bytes, padded to a multiple of 4 bytes

The wl source tree itself: the broadcom-sta source package in Debian non-free
(broadcom-sta_6.30.223.271.orig.tar.xz, which wraps the driver tarball).

Usage: cut-wl-ac-firmware.py <wlc_hybrid.o_shipped> <outdir>
"""
import os
import struct
import sys

BLOBS = [
    "d11ucode40", "d11ucode41", "d11ucode42", "d11ucode43", "d11ucode46",
    "d11ac0initvals40", "d11ac0bsinitvals40",
    "d11ac2initvals41", "d11ac2bsinitvals41",
    "d11ac1initvals42", "d11ac1bsinitvals42",
    "d11ac3initvals43", "d11ac3bsinitvals43",
    "d11ac6initvals46", "d11ac6bsinitvals46",
]


# record name, element width, element count, the binary's symbols holding it
# (several: copies that must agree)
TABLES = [
    ("mcs", 2, 128, ["acphy_mcs_tbl_rev0"]),
    ("txevm", 1, 38, ["acphy_tx_evm_tbl_rev0"]),
    ("phtrack", 4, 22, ["acphy_phasetrack_tbl_rev0"]),
    ("papdeps", 4, 64, ["acphy_papd_comp_epsilon_tbl_core%d_rev0" % c for c in range(3)]),
    ("papdscl", 4, 64, ["acphy_papd_cal_scalars_tbl_core%d_rev0" % c for c in range(3)]),
    ("gain2g", 2, 384, ["acphy_txgain_epa_2g_2069rev0"]),
    ("gain5g", 2, 384, ["acphy_txgain_epa_5g_2069rev0"]),
    ("chan3", 2, 77 * 58, ["chan_tuning_2069rev3"]),
    ("chan4", 2, 77 * 58, ["chan_tuning_2069rev4"]),
    ("pref3", 2, None, ["prefregs_2069_rev3"]),
    ("pref4", 2, None, ["prefregs_2069_rev4"]),
]


def cut_tables(data, syms, sections, path):
    out = bytearray(b"t\x01\x00\x00" + struct.pack(">I", len(TABLES)))
    for name, width, count, names in TABLES:
        raws = []
        for sym in names:
            if sym not in syms:
                sys.exit("symbol %s not found - wrong wl build?" % sym)
            shndx, value, size = syms[sym]
            off = sections[shndx][2] + value
            raws.append(data[off:off + size])
        raw = raws[0]
        if any(x != raw for x in raws[1:]):
            sys.exit("%s: the per-core copies differ" % name)
        vals = list(struct.unpack("<%d%s" % (len(raw) // width, " BH I"[width]), raw))
        if count is None:
            # (address, value) pairs up to the 0xffff terminator
            end = next(i for i in range(0, len(vals), 2) if vals[i] == 0xFFFF)
            vals = vals[:end]
        elif len(vals) != count:
            sys.exit("%s: %d elements, want %d" % (name, len(vals), count))
        body = struct.pack(">%d%s" % (len(vals), " BH I"[width]), *vals)
        out += struct.pack(">8sII", name.encode(), len(vals), width)
        out += body + bytes(-len(body) % 4)
    with open(path, "wb") as f:
        f.write(out)
    print("%-28s %d tables, %d bytes -> %s" % ("(PHY tables)", len(TABLES), len(out), path))


def parse_elf(data):
    """Return ({symbol: (0-based section idx, offset-in-section, size)},
    {0-based idx: (name, type, file offset, size)})."""
    if data[:4] != b"\x7fELF":
        sys.exit("not an ELF file")
    ei_class, ei_data = data[4], data[5]
    if ei_class != 2 or ei_data != 1:
        sys.exit("only little-endian ELF64 is handled (amd64 wl build)")
    (e_shoff,) = struct.unpack_from("<Q", data, 0x28)
    (e_shentsize, e_shnum, e_shstrndx) = struct.unpack_from("<HHH", data, 0x3A)

    raw = []
    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        sh_name, sh_type, _f, _a, sh_offset, sh_size, sh_link = \
            struct.unpack_from("<IIQQQQI", data, off)
        raw.append((sh_name, sh_type, sh_offset, sh_size, sh_link))

    shstr = raw[e_shstrndx]

    def secname(n):
        start = shstr[2] + n
        return data[start:data.index(b"\0", start)].decode()

    sections = {i: (secname(s[0]), s[1], s[2], s[3]) for i, s in enumerate(raw)}

    syms = {}
    for i, (name, sh_type, sh_offset, sh_size, sh_link) in enumerate(raw):
        if sh_type != 2:  # SHT_SYMTAB
            continue
        strtab = raw[sh_link]
        for k in range(sh_size // 24):
            off = sh_offset + k * 24
            st_name, _info, _other, st_shndx, st_value, st_size = \
                struct.unpack_from("<IBBHQQ", data, off)
            if st_name == 0 or st_shndx == 0:
                continue
            start = strtab[2] + st_name
            sym = data[start:data.index(b"\0", start)].decode()
            syms[sym] = (st_shndx, st_value, st_size)
    return syms, sections


def convert_ucode(raw):
    if len(raw) % 4:
        sys.exit("ucode body not a whole number of u32s")
    out = bytearray(raw)
    for i in range(0, len(out), 4):
        out[i:i + 4] = raw[i:i + 4][::-1]  # bswap_32, as fwcutter does
    return bytes(out), len(raw), "%d words" % (len(raw) // 4)


def convert_ivs(sym, raw):
    if len(raw) % 8:
        sys.exit("%s: not a whole number of 8-byte records" % sym)
    out = bytearray()
    count = 0
    for i in range(0, len(raw), 8):
        reg, acc, val = struct.unpack_from("<HHI", raw, i)
        if reg == 0xFFFF:
            # wl terminates the array with a { 0xffff, 0, 0 } record (the
            # 6.30.223.271 arrays have one, sometimes with a zero record
            # after it).  fwcutter's tables simply stop before it.
            break
        if reg & ~0x7FFF:
            sys.exit("%s: record %d reg 0x%04x above 0x7fff" % (sym, count, reg))
        if acc == 4:
            out += struct.pack(">HI", reg | 0x8000, val)
        elif acc == 2:
            if val & ~0xFFFF:
                sys.exit("%s: record %d is 16-bit but value 0x%08x does not fit"
                         % (sym, count, val))
            out += struct.pack(">HH", reg, val)
        else:
            sys.exit("%s: record %d access size %d (want 2 or 4)"
                     % (sym, count, acc))
        count += 1
    return bytes(out), count, "%d IVs" % count


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    path, outdir = sys.argv[1], sys.argv[2]
    data = open(path, "rb").read()
    syms, sections = parse_elf(data)

    rodata = None
    for idx, (name, _t, _o, _s) in sections.items():
        if name == ".rodata":
            rodata = idx
    if rodata is None:
        sys.exit("no .rodata section")
    ro_off = sections[rodata][2]
    ro_size = sections[rodata][3]

    os.makedirs(outdir, exist_ok=True)
    for sym in BLOBS:
        if sym not in syms:
            sys.exit("symbol %s not found - wrong wl build?" % sym)
        shndx, value, size = syms[sym]
        if shndx != rodata:
            sys.exit("symbol %s not in .rodata (section %d)" % (sym, shndx))
        if size == 0:
            # No st_size: fall back to the distance to the next .rodata
            # symbol.  The gap can include padding - as the first cut of the
            # 6.30.223.271 initvals showed (8 bytes too long each) - so
            # prefer st_size and treat this fallback with suspicion.
            size = min((v for (s2, v, _z) in syms.values()
                        if s2 == rodata and v > value), default=ro_size) - value
        raw = data[ro_off + value:ro_off + value + size]

        if "ucode" in sym:
            body, count, label = convert_ucode(raw)
            ftype = b"u"
        else:
            body, count, label = convert_ivs(sym, raw)
            ftype = b"i"

        out = os.path.join(outdir, sym[3:] + ".fw")  # strip "d11"
        with open(out, "wb") as f:
            f.write(ftype + b"\x01\x00\x00" + count.to_bytes(4, "big") + body)
        print("%-28s off 0x%06x %6d bytes %9s -> %s"
              % (sym, value, size, label, out))
    cut_tables(data, syms, sections, os.path.join(outdir, "acphy2069.fw"))


if __name__ == "__main__":
    main()
