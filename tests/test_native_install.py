"""Compile the file-only backend. No device files, mounts or privileges."""
import gzip
import io
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import uuid
import zlib

from test_install_disk import m

STORM = Path(m.__file__).parent
SIZE = 16384
SECTOR = 512


def gpt_target(kind, end=4095):
    disk = bytearray(SIZE*SECTOR)
    struct.pack_into("<B3xII", disk, 450, 238, 1, SIZE-1)
    disk[510:512] = b"\x55\xaa"
    entries = bytearray(16384)
    struct.pack_into("<16s16sQQQ72s", entries, 0, uuid.UUID(kind).bytes_le, uuid.uuid4().bytes_le,
                     2048, end, 0, "Existing OS".encode("utf-16le"))
    disk[2048*512:(end+1)*512] = b"X"*((end+1-2048)*512)
    guid = uuid.uuid4().bytes_le
    for here, other, table in [(1, SIZE-1, 2), (SIZE-1, 1, SIZE-33)]:
        header = bytearray(struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 65536, 92, 0, 0,
                                       here, other, 34, SIZE-34, guid, table, 128, 128,
                                       zlib.crc32(entries)))
        struct.pack_into("<I", header, 16, zlib.crc32(header))
        disk[here*512:here*512+92] = header
        disk[table*512:(table+32)*512] = entries
    return disk


def apple(parts, size):
    disk = bytearray(size*512)
    struct.pack_into(">2sHI", disk, 0, b"ER", 512, size)
    parts = [(1, 63, "Apple", "Apple_partition_map")] + parts
    for i, (start, count, name, kind) in enumerate(parts, 1):
        struct.pack_into(">2sHIII32s32sIII", disk, i*512, b"PM", 0, len(parts), start,
                         count, name.encode(), kind.encode(), 0, count, 0x33)
        if kind == m.PPC:
            disk[i*512+136:i*512+148] = bytes.fromhex("abadbabe0107000080000000")
    return disk


def stick(ppc=False):
    disk = apple([(64, 64, "bootstrap", m.HFS), (128, 64, "root", m.PPC)] if ppc else
                 [(64, 64, "MRSBOOT", m.HFS), (128, 64, "mrs-root", m.INTEL),
                  (192, 64, "mrs-root32", m.INTEL)], 256)
    for start in [66, 126]:
        disk[start*512:start*512+2] = b"BD" if ppc else b"H+"
    for start in ([128] if ppc else [128, 192]):
        struct.pack_into(">I", disk, start*512+9564, 0x11954 if ppc else 0x38200119)
    return disk


def label(start, count, total):
    """A NetBSD disklabel (little-endian) as assemble.sh writes it: a, c = root, d = disk."""
    l = bytearray(148+16*8)
    struct.pack_into("<I", l, 0, 0x82564557)
    struct.pack_into("<6I", l, 40, 512, 32, 64, total//2048, 2048, total)
    struct.pack_into("<IHH", l, 132, 0x82564557, 0, 8)
    for i, (size, offset, kind) in {0: (count, start, 7), 2: (count, start, 0), 3: (total, 0, 0)}.items():
        struct.pack_into("<IIIB", l, 148+16*i, size, offset, 2048, kind)
    struct.pack_into("<H", l, 136, xor(l))
    return l


def xor(l):
    n = 0
    for (v,) in struct.iter_unpack("<H", l):
        n ^= v
    return n


def mbr_target(parts=((0x83, 2048, 1024, 128), (0x0f, 4094, 4098, 0))):
    """A BIOS-booted Linux: /boot, an extended partition, GRUB before sector 2048."""
    disk = bytearray(SIZE*SECTOR)
    disk[:2048*512] = b"G"*(2048*512)
    disk[446:512] = bytes(64)+b"\x55\xaa"
    for i, (kind, start, count, flag) in enumerate(parts):
        struct.pack_into("<B3sB3sII", disk, 446+16*i, flag, b"abc", kind, b"def", start, count)
        end = min(start+count, SIZE)
        disk[start*512:end*512] = b"L"*((end-start)*512)
    return disk


def fat():
    d = bytearray(100*512)
    d[54:59] = b"FAT16"
    d[510:512] = b"\x55\xaa"
    d[99*512:] = b"E"*512
    return d


class Native(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.exe = Path(tmp.name)/"installer"
        cls.source = Path(tmp.name)/"source"
        cls.target = Path(tmp.name)/"target"
        cls.esp = Path(tmp.name)/"efi.gz"
        cls.esp.write_bytes(gzip.compress(fat()))
        subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-DMRS_TEST",
                        str(STORM/"mrs-install.c"), "-lz", "-o", cls.exe], check=True)

    looks = {}

    def invoke(self, src, dst, verb="install", ok=True, root=1, room=16384):
        """Runs the installer. The stick has `room` sectors behind the image for backups."""
        self.source.write_bytes(bytes(src) + bytes(max(0, room*512 - len(src))))
        return self.again(src, dst, verb, ok, root)

    def again(self, src, dst, verb, ok=True, root=1):
        """The same stick, with whatever backups are on it."""
        self.target.write_bytes(dst)
        before = self.source.read_bytes()
        result = subprocess.run([self.exe, verb, self.source, self.target], text=True, capture_output=True,
                                env=dict(os.environ, MRS_ESP=str(self.esp), MRS_ROOT=str(root), **self.looks))
        self.out = result.stdout
        self.assertEqual(result.returncode == 0, ok, result.stderr + result.stdout)
        self.assertEqual(self.source.read_bytes()[:len(src)], src)
        data = self.target.read_bytes()
        if verb == "plan" or not ok:
            self.assertEqual(data, dst)
            self.assertEqual(self.source.read_bytes(), before)
        return data

    def check_undo(self, image, original, installed, root=1):
        self.again(image, installed, "plan", ok=False, root=root)       # already installed ...
        self.assertIn("ours ", self.out) if b"ER" != original[:2] else None
        self.assertIn("undo\n", self.out)                               # ... but can be undone
        self.assertEqual(self.again(image, installed, "undo", root=root), original)
        self.assertIn("done\n", self.out)
        self.again(image, installed, "undo", ok=False)                  # the record is used up
        # A second round reuses its place.
        size = len(self.source.read_bytes().rstrip(b"\0"))
        self.again(image, original, "install", root=root)
        self.assertEqual(self.again(image, self.target.read_bytes(), "undo", root=root), original)
        self.assertLessEqual(len(self.source.read_bytes().rstrip(b"\0")), size)

    def verify(self, image, installed, parts):
        source, payloads = m.load_payloads(io.BytesIO(image), len(image)//512)
        for p, data in zip(m.plan(source, parts), payloads):
            self.assertEqual(installed[p.start*512:(p.start+p.count)*512], data)

    def test_linux_and_mac(self):
        for kind in ["0fc63daf-8483-4772-8e79-3d69d8477de4", m.GPT_APFS, m.GPT_HFS]:
            original = gpt_target(kind)
            image = stick()
            self.invoke(image, original, verb="plan")
            data = self.invoke(image, original)
            parts = m.gpt(io.BytesIO(data), SIZE)
            self.assertEqual(data[:512], original[:512])
            self.assertEqual(data[1024:1152], original[1024:1152])
            self.assertEqual(data[34*512:4096*512], original[34*512:4096*512])
            self.verify(image, data, parts)
            self.check_undo(image, original, data)
            self.invoke(image, data, ok=False)

    def test_ppc(self):
        original = apple([(64, 4032, "Mac OS", m.HFS), (4096, SIZE-4096, "", "Apple_Free")], SIZE)
        original[64*512:4096*512] = b"M"*((4096-64)*512)
        image = stick(True)
        data = self.invoke(image, original)
        parts = m.apm(io.BytesIO(data), SIZE)
        self.assertEqual(data[64*512:4096*512], original[64*512:4096*512])
        self.assertEqual(data[1032:1536], original[1032:1536])
        self.assertEqual(parts[-1].kind, "Apple_Free")
        self.verify(image, data, parts)
        self.check_undo(image, original, data)

    def test_one_stick_for_both(self):
        """merge-multi.py: each Mac installs its own half of the stick."""
        d = self.source.parent
        halves = [stick(True), stick()]
        for i, half in enumerate(halves):       # tell the partitions apart
            for j in range(3):
                half[(64+64*j)*512+4096:(64+64*j)*512+4104] = b"stick%d-%d" % (i, j)
            (d/f"half{i}").write_bytes(half)
        subprocess.run([sys.executable, STORM/"merge-multi.py", d/"half0", d/"half1", d/"both"], check=True,
                       stdout=subprocess.DEVNULL)
        image = (d/"both").read_bytes()
        parts = m.apm(io.BytesIO(image), len(image)//512)
        self.assertEqual([p.name for p in parts], ["Apple", "bootstrap", "root", "MRSBOOT", "mrs-root", "mrs-root32"])
        old = [p for half in halves for p in m.apm(io.BytesIO(half), 256)[1:]]
        for i, (new, was) in enumerate(zip(parts[1:], old)):
            half = halves[i > 1]
            self.assertEqual(image[new.start*512:(new.start+new.count)*512], half[was.start*512:(was.start+was.count)*512])
            self.assertEqual((new.kind, new.bzb), (was.kind, was.bzb))

        original = gpt_target(m.GPT_HFS)
        for root in (1, 2):
            data = self.invoke(image, original, root=root)
            self.assertNotIn("bootstrap", self.out)
            self.verify(image, data, m.gpt(io.BytesIO(data), SIZE))
            self.check_undo(image, original, data, root=root)

        original = apple([(64, 4032, "Mac OS", m.HFS), (4096, SIZE-4096, "", "Apple_Free")], SIZE)
        with patch.object(self, "looks", {"MRS_PPC": "1"}), patch.object(m.platform, "machine", lambda: "Power Macintosh"):
            data = self.invoke(image, original)
            self.assertNotIn("MRSBOOT", self.out)
            self.verify(image, data, m.apm(io.BytesIO(data), SIZE))
            self.check_undo(image, original, data)

    def test_apple_map_refusals(self):
        image = stick(True)
        for start, count, kind in [(4096, 40, "Apple_Free"), (4096, 8192, "Apple_HFS"),
                                   (4088, 1024, "Apple_Free"), (4096, SIZE, "Apple_Free")]:
            original = apple([(64, 4032, "OS", m.HFS), (start, count, "", kind)], SIZE)
            self.invoke(image, original, ok=False)
        original = apple([(64, 4032, "OS", m.HFS), (4096, 8192, "", "Apple_Free")], SIZE)
        original[4*512] = 1
        self.invoke(image, original, ok=False)

    def test_mbr(self):
        original = mbr_target()
        image = stick()
        for root, start in [(1, 128), (2, 192)]:
            struct.pack_into("<148x", image, start*512+512)
            image[start*512+512:start*512+512+276] = label(51200, 64, 60000)
            image[start*512+5000] = root
        self.invoke(image, original, verb="plan")
        for root, start in [(1, 128), (2, 192)]:
            data = self.invoke(image, original, root=root)
            # Aligned, behind the extended partition (which ends at 8192); boot code, GRUB,
            # flags and the existing entries untouched.
            esp, ffs = 8192, 10240
            self.assertEqual(data[:478], original[:478])
            self.assertEqual(data[510:esp*512], original[510:esp*512])
            self.assertEqual(struct.unpack_from("<B3xB3xII", data, 478), (0, 0xef, esp, 100))
            self.assertEqual(struct.unpack_from("<B3xB3xII", data, 494), (0, 0xa9, ffs, 64))
            want = fat()
            struct.pack_into("<I", want, 28, esp)
            self.assertEqual(data[esp*512:(esp+100)*512], want)
            got = data[ffs*512:(ffs+64)*512]
            self.assertEqual(got[512:512+276], label(ffs, 64, SIZE))
            self.assertEqual(got[1024:], image[(start+2)*512:(start+64)*512])
            self.assertEqual(got[4*1024+904], root)
            self.assertFalse(any(data[(ffs+64)*512:]))
            self.check_undo(image, original, data, root)
            self.invoke(image, data, ok=False)

    def test_mbr_refusals(self):
        image = stick()
        self.invoke(image, mbr_target(), ok=False)          # root without a disklabel
        image[129*512:129*512+276] = label(51200, 64, 60000)
        self.invoke(image, mbr_target())
        linux = (0x83, 2048, 1024, 128)
        for parts in [(),                                   # empty map
                      (linux, (0x83, 4096, 100, 0), (0x83, 5000, 100, 0)),   # one free slot
                      (linux, (0x0f, 4094, SIZE-4094, 0)),  # no space
                      (linux, (0x0f, 4094, SIZE, 0)),       # past the end
                      (linux, (0x83, 3000, 1024, 0)),       # overlap
                      (linux, (0xee, 4096, 100, 0)),        # hybrid
                      (linux, (0xef, 4096, 100, 0)),
                      (linux, (0xa9, 4096, 100, 0)),
                      (linux, (0x83, 4096, 100, 1))]:
            with self.subTest(parts=parts):
                self.invoke(image, mbr_target(parts), ok=False)
        for sector in (1, SIZE-1):
            disk = mbr_target()
            disk[sector*512:sector*512+8] = b"EFI PART"
            self.invoke(image, disk, ok=False)
        disk = mbr_target()
        disk[511] = 0
        self.invoke(image, disk, ok=False)
        image[129*512+200] ^= 1                             # label checksum
        self.invoke(image, mbr_target(), ok=False)

    def test_backup(self):
        original, image = gpt_target(m.GPT_HFS), stick()
        original[5000*512:5100*512] = os.urandom(100*512)           # leftovers in the free space
        self.invoke(image, original, room=8396, ok=False)           # no room on the stick
        installed = self.invoke(image, original)
        # The partition map was changed since: undoing would lose that change.
        changed = bytearray(installed)
        changed[1024+56] ^= 1
        self.again(image, changed, "undo", ok=False)
        # A damaged backup is noticed before anything is written.
        saved = bytearray(self.source.read_bytes())
        saved[(8192+8+100)*512] ^= 1
        good = self.source.read_bytes()
        self.source.write_bytes(saved)
        self.again(image, installed, "undo", ok=False)
        self.source.write_bytes(good)
        # Another Mac's drive gets its own record behind the first one, and both can be undone.
        other = gpt_target(m.GPT_APFS)
        other_installed = self.again(image, other, "install")
        self.assertEqual(self.again(image, installed, "undo"), original)
        self.assertEqual(self.again(image, other_installed, "undo"), other)

    def test_bootfiles(self):
        image = stick()
        image[129*512:129*512+276] = label(51200, 64, 60000)
        newer = image.copy()
        newer[80*512:81*512] = b"N"*512                              # in the HFS+ boot volume
        for original, at, disk in [(gpt_target(m.GPT_APFS), 4096+16, "GPT"), (mbr_target(), 8192+99, "MBR")]:
            installed = self.invoke(image, original)
            self.assertIn(f"map {disk}\n", self.out)
            want = bytearray(installed)
            if disk == "GPT":
                want[at*512:(at+1)*512] = b"N"*512
            else:
                newer_fat = fat()
                newer_fat[99*512:] = b"F"*512
                self.esp.write_bytes(gzip.compress(newer_fat))
                want[at*512:(at+1)*512] = b"F"*512
            self.assertEqual(self.invoke(newer, installed, "bootfiles"), want)
            self.invoke(image, installed, "plan", ok=False)
            self.assertEqual("installed testa\n" in self.out, disk == "MBR")   # GPT: a wedge, asked from the kernel
            self.esp.write_bytes(gzip.compress(fat()))
            self.invoke(newer, original, "bootfiles", ok=False)      # nothing installed there

    def test_name_and_icon_of_the_drive(self):
        """The stick says USB on the Option screen; the drive's copy of its boot volume does not."""
        with tempfile.TemporaryDirectory() as d:
            self.looks = {"MRS_LOOKS": d}
            files = {"VolumeIcon.icns": (70, 5000), "disk_label": (84, 1337), "disk_label_2x": (90, 5357)}
            image = stick()
            image[129*512:129*512+276] = label(51200, 64, 60000)
            image[82*512:82*512+512] = b"disk_label"[:1]*512            # starts like one, is not one
            plain = image.copy()
            for n, (name, (at, size)) in enumerate(files.items()):
                for kind, disk in [("usb", image), ("disk", plain)]:
                    data = (kind[:1]*600).encode() + bytes((i*7+n) % 251 for i in range(size-600))
                    Path(d, kind).mkdir(exist_ok=True)
                    Path(d, kind, name).write_bytes(data)
                    disk[at*512:at*512+size] = data
            boot = slice(4096*512, (4096+64)*512)
            original = gpt_target(m.GPT_APFS)
            installed = self.invoke(image, original)
            self.assertEqual(installed[boot], plain[64*512:128*512])
            self.check_undo(image, original, installed)
            # An update keeps it, and repairs a drive that was installed with the stick's.
            self.assertEqual(self.invoke(image, installed, "bootfiles"), installed)
            old = bytearray(installed)
            old[boot] = image[64*512:128*512]
            self.assertEqual(self.invoke(image, old, "bootfiles"), installed)
            # Sizes that differ, or no such files (an older stick): copied as it is.
            Path(d, "disk", "disk_label").write_bytes(b"d"*1000)
            want = plain.copy()
            want[84*512:84*512+1337] = image[84*512:84*512+1337]
            self.assertEqual(self.invoke(image, original)[boot], want[64*512:128*512])
            self.looks = {"MRS_LOOKS": d+"/none"}
            self.assertEqual(self.invoke(image, original)[boot], image[64*512:128*512])
            self.invoke(stick(ppc=True), original, ok=False)

    def test_stick_without_the_alternate_header(self):
        image = stick()
        image[129*512:129*512+276] = label(51200, 64, 60000)
        image[126*512:127*512] = bytes(512)
        whole = image.copy()
        whole[126*512:127*512] = image[66*512:67*512]
        for original in (gpt_target(m.GPT_APFS), mbr_target()):
            got = self.invoke(image, original)
            if original[450] == 0xee:
                self.assertEqual(got[4096*512:(4096+64)*512], whole[64*512:128*512])

    def test_bad_source(self):
        original = gpt_target(m.GPT_HFS)
        for offset in (64*512+1024, 128*512+9564, 192*512+9564, 3*512+84, 4*512+16):
            image = stick()
            image[offset] ^= 1
            self.invoke(image, original, ok=False)

    def test_refusals(self):
        original = gpt_target(m.GPT_APFS)
        self.invoke(stick(), gpt_target(m.GPT_HFS, SIZE-34), ok=False)
        self.invoke(stick(True), original, ok=False)
        for offset in (466, 512, 1024, (SIZE-1)*512):
            broken = original.copy()
            broken[offset] ^= 1
            self.invoke(stick(), broken, ok=False)
        self.invoke(stick()[:1024], original, ok=False)


if __name__ == "__main__":
    unittest.main()
