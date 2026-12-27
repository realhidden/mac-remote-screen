#!/usr/bin/env python3
"""The install screen on real NetBSD under QEMU: boot the Apple-map stick, press I, install next to a
BIOS-booted Linux layout, boot that disk without the stick, plug in a stick with another build and
update, boot again, then undo from the first stick.

  tests/qemu-install-mbr.py STICK LOADERS NEWER [ARCH]

STICK, NEWER: two out/mrs-netbsd-x86-apm.img (or mrs-netbsd-multi.img) built with MRS_SERIAL=1 and different MRS_BUILD stamps.
LOADERS: a directory with bootx64.efi, bootia32.efi, netbsd.gz and netbsd32.gz as on the stick's
MRSBOOT. OVMF cannot read HFS+, so a FAT drive stands in for that volume; the rest is the stick's own.
ARCH: amd64 (default) or i386 (32-bit firmware and CPU: the stick's mrs-root32).
"""
import hashlib, os, re, shutil, struct, sys, tempfile, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

STICK, LOADERS, NEWER = sys.argv[1:4]
ARCH = sys.argv[4] if len(sys.argv) > 4 else "amd64"
CPU = "max" if ARCH == "amd64" else "coreduo"
OUT = os.environ.get("OUT", "/tmp/mrs-install-mbr-" + ARCH)
os.makedirs(OUT, exist_ok=True)
W = tempfile.mkdtemp(prefix="mrs-install-")
TARGET = os.path.join(W, "target.img")
MIB = 2048
TOTAL = 1400 * MIB
# /boot, an extended partition with one logical, then 1 GiB unallocated: a Debian installer layout
# whose LVM was shrunk.
PARTS = [(0x83, 2048, 100*MIB, 0x80), (0x0f, 102*MIB-2, 274*MIB+2, 0)]
FREE = 376 * MIB
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""), flush=True)
    if not ok:
        fails.append(name)


def make_target():
    with open(TARGET, "wb") as f:
        f.truncate(TOTAL * 512)
        for at in (0, 1, 2047, 2048, 50*MIB, 102*MIB-2, 102*MIB, 300*MIB, FREE-1):
            f.seek(at * 512)
            f.write(os.urandom(512))
        f.seek(446)
        f.write(bytes(64) + b"\x55\xaa")
        for i, (kind, start, count, flag) in enumerate(PARTS):
            f.seek(446 + 16*i)
            f.write(struct.pack("<B3xB3xII", flag, kind, start, count))


def digest(first, end, skip=()):
    h = hashlib.sha256()
    with open(TARGET, "rb") as f:
        f.seek(first)
        data = f.read(end - first)
    for a, b in skip:
        data = data[:a] + bytes(b-a) + data[b:]
    h.update(data)
    return h.hexdigest()


def copy_stick(src, name):
    """A 2 GB stick, writable: the backup lands behind the image."""
    p = os.path.join(W, name)
    shutil.copyfile(src, p)
    os.truncate(p, 2_000_000_000)
    with open(p, "r+b") as f:       # as a stick came out of flash.sh once: no alternate HFS+ header
        i = 2                           # partition 2, or 4 on the stick for every Mac
        while f.seek(i*512 + 16) and f.read(8) != b"MRSBOOT\0":
            i += 1
            assert i < 8, "no MRSBOOT on the stick"
        f.seek(i*512 + 8)
        start, count = struct.unpack(">II", f.read(8))
        f.seek((start + count - 2)*512)
        f.write(bytes(512))
    return p


def wait_text(q, rx, timeout):
    """The end of an install job, from mrsd's log."""
    return q.wait_serial(rx, timeout)[0]


make_target()
new = (446+32, 510)     # the two entries the installer may fill
before = digest(0, FREE*512, [new])
whole = digest(0, TOTAL*512)
disk = ["-drive", f"file={TARGET},format=raw,if=none,id=tgt", "-device", "ide-hd,drive=tgt,bus=ide.0"]
stick, newer = copy_stick(STICK, "stick.img"), copy_stick(NEWER, "newer.img")

esp = os.path.join(W, "esp")
os.makedirs(esp + "/EFI/BOOT")
for name in ("bootx64", "bootia32"):
    shutil.copy(f"{LOADERS}/{name}.efi", f"{esp}/EFI/BOOT/{name.upper()}.EFI")
for name in ("netbsd.gz", "netbsd32.gz"):
    shutil.copy(f"{LOADERS}/{name}", esp)


def boot_stick():
    q = Qemu(stick, arch=ARCH, cpu=CPU, extra=disk + [
        "-drive", f"file=fat:{esp},format=raw,if=none,id=fat,readonly=on",
        "-device", "usb-storage,bus=ehci.0,drive=fat,bootindex=0"])
    q.args = [a.replace(",snapshot=on", "") for a in q.args]
    q.start()
    q.wait_serial(r"\[MRS\] rc: done", 120)
    q.wait_serial(r"\[MRS 12k\].*opened in event mode", 30)
    time.sleep(4)
    return q


def boot_disk(extra=()):
    q = Qemu(TARGET, usb_disk=False, arch=ARCH, cpu=CPU, extra=extra)
    q.args = [a.replace(",snapshot=on", "") for a in q.args]
    q.start()
    q.wait_serial(r"\[MRS\] rc: done", 120)
    q.wait_serial(r"\[MRS 12k\].*opened in event mode", 30)
    return q


def finish(q, n):
    q.screenshot(f"{OUT}/{n}.png")
    open(f"{OUT}/{n}.log", "w").write(q.log())
    q.stop()


def install():
    q = boot_stick()
    try:
        q.screenshot(f"{OUT}/1-standby.png")
        q.sendkey("h")
        time.sleep(4)
        q.screenshot(f"{OUT}/1-help.png")
        time.sleep(1)
        q.screenshot(f"{OUT}/1-help-later.png")
        check("the help screen is up and moves", open(f"{OUT}/1-help.png", "rb").read() != open(f"{OUT}/1-help-later.png", "rb").read())
        q.sendkey("esc")
        time.sleep(1)
        q.sendkey("i"); time.sleep(5)
        q.screenshot(f"{OUT}/2-drive.png")
        q.sendkey("ret"); time.sleep(1)
        q.screenshot(f"{OUT}/3-confirm.png")
        check("nothing written before the Y", digest(0, TOTAL*512) == whole)
        q.sendkey("y"); time.sleep(3)
        q.screenshot(f"{OUT}/4-working.png")
        m = wait_text(q, r"\[MRS 70\] Install: (.*)", 200)
        check("install finished", m.group(1).strip() == "done", m.group(1))
        time.sleep(1)
        # The stick's own system goes on: its root is writable again.
        check("stick remounted", "Read-only file system" not in q.log())
    finally:
        finish(q, "5-installed")
    m = open(TARGET, "rb").read(512)
    e = [struct.unpack_from("<B3xB3xII", m, 446+16*i) for i in (2, 3)]
    check("EFI and NetBSD entries in the unallocated space",
          [x[1] for x in e] == [0xef, 0xa9] and all(x[2] >= FREE and x[2]+x[3] <= TOTAL for x in e), str(e))
    check("Linux partitions, GRUB area and boot code untouched", digest(0, FREE*512, [new]) == before)


def update():
    q = boot_disk(["-drive", f"file={newer},format=raw,if=none,id=newer", "-device", "usb-ehci,id=ehci2"])
    try:
        check("boots from the internal disk without the stick", True)
        check("not taken for a USB root", "(internal disk) in standby" not in q.log())
        time.sleep(4)
        q.monitor("device_add usb-storage,bus=ehci2.0,drive=newer,id=plugged")
        m = wait_text(q, r"\[MRS 71\] stick (\S+) with build (.*), running (.*)", 40)
        print("  offered:", m.group(0))
        time.sleep(2)
        q.screenshot(f"{OUT}/6-offer.png")
        q.sendkey("ret")
        m = wait_text(q, r"\[MRS 70\] Update: (.*)", 200)
        check("update finished", m.group(1).strip() == "done", m.group(1))
        n = re.search(r"\[MRS 70\] (\d+) file", q.log())
        check("files were replaced", n and int(n.group(1)) > 0)
        time.sleep(1)
        q.screenshot(f"{OUT}/7-updated.png")
        q.sendkey("ret")                    # Restart
        time.sleep(0.7)
        q.screenshot(f"{OUT}/7-restarting.png")
        end = time.time() + 120             # the serial log goes on after the reboot
        while time.time() < end and q.log().count("[MRS] rc: done") < 2:
            time.sleep(1)
        check("restarts into the updated system", q.log().count("[MRS] rc: done") >= 2)
        time.sleep(12)
        check("same build now: no second offer",
              len(set(re.findall(r"\[MRS 71\].*build (.*), running (.*)", q.log())[-1])) == 1)
    finally:
        finish(q, "8-after-update")
    check("Linux still untouched", digest(0, FREE*512, [new]) == before)


def undo():
    q = boot_stick()
    try:
        q.sendkey("i"); time.sleep(6)
        q.screenshot(f"{OUT}/9-already-installed.png")
        q.sendkey("ret"); time.sleep(1); q.sendkey("y")      # back to the first stick's build
        m = wait_text(q, r"\[MRS 70\] Update: (.*)", 200)
        check("update from the booted stick", m.group(1).strip() == "done", m.group(1))
        time.sleep(1)
        q.sendkey("esc"); time.sleep(1); q.sendkey("i"); time.sleep(6)
        q.sendkey("u"); time.sleep(1)
        q.screenshot(f"{OUT}/10-undo.png")
        q.sendkey("y")
        m = wait_text(q, r"\[MRS 70\] Undo: (.*)", 200)
        check("undo finished", m.group(1).strip() == "done", m.group(1))
        time.sleep(1)
    finally:
        finish(q, "11-undone")
    check("the whole disk is as it was before, byte for byte", digest(0, TOTAL*512) == whole)


for name, f in (("install", install), ("update", update), ("undo", undo)):
    try:
        f()
    except Exception as e:
        check(name, False, str(e)[-900:])
    if fails:
        break
shutil.rmtree(W)
print("artifacts in", OUT)
sys.exit(1 if fails else 0)
