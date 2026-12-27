"""Offline installer tests. No disk devices, root access or NetBSD build required."""
from dataclasses import replace
import io
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch
import uuid
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "image/netbsd/storm"))
import install_disk as m


def gpt_disk():
    disk = bytearray(512 * 256)
    disk[450] = 0xee
    disk[510:512] = b"\x55\xaa"
    entries = bytearray(128 * 128)
    for i, (name, kind) in enumerate([("Macintosh HD", str(uuid.uuid4())),
                                     ("mrs-root", m.GPT_FFS), ("MRSBOOT", m.GPT_HFS),
                                     ("mrs-root32", m.GPT_FFS)]):
        struct.pack_into("<16s16sQQQ72s", entries, i*128, uuid.UUID(kind).bytes_le,
                         uuid.uuid4().bytes_le, 40+i*40, 79+i*40, 0, name.encode("utf-16le"))
    for here, other, table in [(1, 255, 2), (255, 1, 223)]:
        header = bytearray(struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 65536, 92, 0, 0,
                                       here, other, 34, 222, bytes(16), table, 128, 128,
                                       zlib.crc32(entries)))
        struct.pack_into("<I", header, 16, zlib.crc32(header))
        disk[here*512:here*512+92] = header
        disk[table*512:(table+32)*512] = entries
    return disk


class Installer(unittest.TestCase):
    def test_flashed_stick(self):
        # The map describes the original image, not the physical stick size.
        disk = bytearray(256*512)
        struct.pack_into(">2sHI", disk, 0, b"ER", 512, 128)
        meta = {"disk8": dict(WholeDisk=True, VirtualOrPhysical="Physical",
                              Internal=False, IOKitSize=len(disk))}
        for i, (name, kind) in enumerate([("Apple", "Apple_partition_map"),
                                          ("MRSBOOT", m.HFS), ("mrs-root", m.INTEL)], 1):
            start = 1+(i-1)*32
            struct.pack_into(">2sHIII32s32s", disk, 512*i, b"PM", 0, 3, start,
                             32, name.encode(), kind.encode())
            meta[f"disk8s{i}"] = dict(ParentWholeDisk="disk8", IOKitSize=32*512,
                                      PartitionMapPartitionOffset=start*512)
        for offset in (33*512+1024, 65*512-1024):
            disk[offset:offset+2] = b"H+"
        struct.pack_into(">I", disk, 65*512+9564, 0x38200119)

        def fake_open(path, mode, buffering):
            self.assertEqual((path, mode), ("/dev/rdisk8", "rb"))
            return io.BytesIO(disk)

        with patch.object(m, "open", fake_open, create=True), patch.object(m, "info", meta.get), \
                patch.object(sys, "platform", "darwin"):
            parts, payloads = m.load_stick("disk8", "disk9")
            self.assertEqual([p.name for p in parts], ["MRSBOOT", "mrs-root"])
            self.assertEqual(payloads[1], disk[65*512:97*512])
            with self.assertRaises(ValueError):
                m.load_stick("disk8", "disk8")
            for key, field, value in [("disk8", "Internal", True), ("disk8", "IOKitSize", 4096),
                                      ("disk8s2", "MountPoint", "/Volumes/MRSBOOT")]:
                with patch.dict(meta[key], {field: value}), self.assertRaises(ValueError):
                    m.load_stick("disk8", "disk9")

    def test_gpt(self):
        disk = gpt_disk()
        dest = m.gpt(io.BytesIO(disk), 256)
        src = [replace(dest[i], kind=k) for i, k in [(2, m.HFS), (1, m.INTEL), (3, m.INTEL)]]
        self.assertEqual([p.index for p in m.plan(src, dest)], [3, 2, 4])
        for bad in [dest[:-1], dest + [dest[1]], dest[:-1]+[replace(dest[-1], count=41)],
                    dest[:-1]+[replace(dest[-1], kind=m.GPT_HFS)]]:
            with self.assertRaises(ValueError):
                m.plan(src, bad)
        for offset in [466, 512, 1024, 223*512, 255*512]:
            broken = disk.copy()
            broken[offset] ^= 1
            with self.assertRaises(ValueError):
                m.gpt(io.BytesIO(broken), 256)

    def test_host_preflight(self):
        disk = gpt_disk()
        dest = m.gpt(io.BytesIO(disk), 256)
        src = [replace(dest[i], kind=k) for i, k in [(2, m.HFS), (1, m.INTEL)]]
        metadata = {"disk9": dict(WholeDisk=True, VirtualOrPhysical="Physical", IOKitSize=len(disk))}
        for p in src:
            metadata[f"disk9s{p.index}"] = dict(WholeDisk=False, ParentWholeDisk="disk9",
                IOKitSize=p.count*512, PartitionMapPartitionOffset=p.start*512, WritableMedia=True)

        def fake_open(path, mode, buffering):
            self.assertEqual(mode, "rb")
            if path == "/dev/rdisk9":
                return io.BytesIO(disk)
            self.assertIn(path, ["/dev/rdisk9s3", "/dev/rdisk9s2"])
            f = tempfile.TemporaryFile(buffering=0)
            f.truncate(40*512)
            return f

        with patch.object(m, "open", fake_open, create=True), patch.object(m, "info", metadata.get), \
                patch.object(m, "load_image", return_value=(src, [bytes(40*512)]*2)), \
                patch.object(sys, "platform", "darwin"), patch.object(sys, "argv", ["tool", "img", "disk9"]), \
                patch.object(m.stat, "S_ISCHR", return_value=True), patch("builtins.print"):
            m.main()
            for field, value in [("MountPoint", "/"), ("PartitionMapPartitionOffset", 0),
                                 ("ParentWholeDisk", "disk0"), ("WritableMedia", False)]:
                with patch.dict(metadata["disk9s2"], {field: value}), self.assertRaises(ValueError):
                    m.main()

    def test_ppc(self):
        disk = bytearray(256*512)
        struct.pack_into(">2sHI", disk, 0, b"ER", 512, 256)
        for i, (name, kind) in enumerate([("Apple", "Apple_partition_map"),
                                        ("Mac OS", m.HFS), ("bootstrap", m.HFS),
                                        ("root", m.PPC)], 1):
            struct.pack_into(">2sHIII32s32s", disk, 512*i, b"PM", 0, 4, 1+(i-1)*32,
                             32, name.encode(), kind.encode())
        disk[2184:2196] = bytes.fromhex("abadbabe0107000080000000")
        dest = m.apm(io.BytesIO(disk), 256)
        self.assertEqual(m.plan(dest[2:], dest), dest[2:])
        disk[2184] = 0
        with self.assertRaises(ValueError):
            m.plan(dest[2:], m.apm(io.BytesIO(disk), 256))
        struct.pack_into(">I", disk, 2056, 90)
        with self.assertRaises(ValueError):
            m.apm(io.BytesIO(disk), 256)

    def test_all_or_nothing_preflight(self):
        with tempfile.TemporaryFile(buffering=0) as boot, tempfile.TemporaryFile(buffering=0) as root:
            data = [b"B"*512, b"R"*(m.CHUNK+512)]
            boot.truncate(512)
            root.truncate(len(data[1]))
            root.seek(-1, 2)
            root.write(b"!")
            root.seek(0)
            with self.assertRaises(ValueError):
                m.install([boot, root], data, True)
            boot.seek(0)
            self.assertEqual(boot.read(), bytes(512))
            root.truncate(0)
            root.truncate(len(data[1]))
            for apply in [False, True]:
                boot.seek(0)
                root.seek(0)
                m.install([boot, root], data, apply)
                for f, payload in zip([boot, root], data):
                    f.seek(0)
                    self.assertEqual(f.read(), payload if apply else bytes(len(payload)))


class Resize(unittest.TestCase):
    def setUp(self):
        self.donor = m.Part(2, 409600, 100*2048, "Mac", m.GPT_APFS, uid=b"x"*16)
        self.parts = [m.Part(1, 40, 100, "EFI", "efi"), self.donor]
        self.src = [m.Part(2, 64, 2048, "MRSBOOT", m.HFS), m.Part(3, 2112, 4096, "mrs-root", m.INTEL)]
        self.disk = dict(Internal=False, WritableMedia=True, IOKitSize=1024**3)
        self.changes = []

    def simulate(self, apply=True, confirm=True, corrupt=False, swap=False):
        def answer(prompt):
            if swap:
                self.parts[1] = replace(self.donor, uid=b"y"*16)
            return "resize and install disk9s2" if confirm else ""


        def query(cmd, **kwargs):
            if "list" in cmd:
                return m.plistlib.dumps({"Containers": [{"PhysicalStores": [{"DeviceIdentifier": "disk9s2"}]}]})
            self.assertEqual(cmd[-1], "limits")
            return "Current size: 100 MB (104857600 Bytes)\nMinimum size: 41943040 bytes"

        def run(cmd, check):
            self.changes.append(cmd)
            if "resizeContainer" in cmd or "resizeVolume" in cmd:
                self.parts[1] = replace(self.donor, count=int(cmd[-1][:-1])//512)
                if corrupt:
                    self.parts[0] = replace(self.parts[0], count=99)
            elif cmd[1] == "add":
                self.parts.append(m.Part(int(cmd[3]), int(cmd[5]), int(cmd[7]), "", cmd[9]))
            elif cmd[1] == "label":
                self.parts[-1] = replace(self.parts[-1], name=cmd[5])
            else:
                self.assertEqual(cmd, [m.DISKUTIL, "unmountDisk", "disk9"])

        header = bytearray(512)
        struct.pack_into("<I", header, 80, 128)
        meta = dict(ParentWholeDisk="disk9", IOKitSize=100*m.CHUNK, WritableMedia=True,
                    PartitionMapPartitionOffset=409600*512, Journaled=True, FilesystemType="hfs")
        with patch.object(m, "open", lambda *a, **k: io.BytesIO(bytes(512)+header), create=True), \
                patch.object(m, "gpt", side_effect=lambda *a: list(self.parts)), \
                patch.object(m, "info", return_value=meta), patch.object(m.os, "access", return_value=True), \
                patch.object(m.subprocess, "check_output", side_effect=query), \
                patch.object(m.subprocess, "run", side_effect=run), patch("builtins.print"), \
                patch("builtins.input", side_effect=answer):
            return m.resize(self.src, "disk9", self.disk, "disk9s2", apply)

    def test_preview_cancel_internal(self):
        self.assertIsNone(self.simulate(apply=False))
        with self.assertRaises(ValueError):
            self.simulate(confirm=False)
        self.disk["Internal"] = True
        with self.assertRaises(ValueError):
            self.simulate()
        self.assertFalse(self.changes)

    def test_apfs(self):
        _, parts = self.simulate()
        self.assertEqual(self.changes[0], [m.DISKUTIL, "apfs", "resizeContainer", "disk9s2", "99614720B"])
        self.assertEqual(m.plan(self.src, parts), parts[2:])
        m.check_ranges(parts, 1, self.donor.start+self.donor.count)

    def test_hfs(self):
        self.donor = self.parts[1] = replace(self.donor, kind=m.GPT_HFS)
        self.simulate()
        self.assertEqual(self.changes[0][1], "resizeVolume")

    def test_changed_after_confirmation(self):
        with self.assertRaises(ValueError):
            self.simulate(swap=True)
        self.assertFalse(self.changes)

    def test_dual_root(self):
        self.src.append(m.Part(4, 6208, 4096, "mrs-root32", m.INTEL))
        _, parts = self.simulate()
        self.assertEqual(m.plan(self.src, parts), parts[2:])
        with tempfile.TemporaryFile(buffering=0) as f:
            f.write(b"old data")
            f.seek(0)
            m.install([f], [b"new root"], True, newly_allocated=True)
            f.seek(0)
            self.assertEqual(f.read(), b"new root")

    def test_bad_resize(self):
        with self.assertRaises(ValueError):
            self.simulate(corrupt=True)
        self.assertEqual(len(self.changes), 1)

    def test_limits(self):
        m.check_limits("Current size: 100 bytes\nMinimum size: 60 bytes", 100, 80)
        for text in ["", "Current: 100 Bytes\nMinimum: 99 Bytes",
                     "Current: 100 Bytes\nMinimum: 50 Bytes\nRecommended Minimum: 90 Bytes",
                     "Current: 101 Bytes\nMinimum: 50 Bytes"]:
            with self.assertRaises(ValueError):
                m.check_limits(text, 100, 80)


if __name__ == "__main__":
    unittest.main()
