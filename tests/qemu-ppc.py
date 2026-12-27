#!/usr/bin/env python3
"""NetBSD/macppc on QEMU's PowerMac (mac99, G4): Open Firmware -> ofwboot from an HFS
volume -> kernel from a big-endian FFS root -> rc -> mrsd (powerpc) -> standby ->
H.264 stream from the host server -> ADB keyboard input forwarded to the Mac.

  tests/qemu-ppc.py [IMG]
  CPU=750 runs it as a G3, which has no AltiVec. PORT is the server port the image was built with.
  (BOOTDEV=hd:2, the blessed tbxi as the Option picker runs it, hangs QEMU's OpenBIOS at
  "Trying hd:2..." whatever the script holds; real Open Firmware is the test for that path.)

QEMU's PowerMac has an ADB keyboard and mouse (adbkbd/adbms), so the Mac virtual-key-code
translation the old PowerBooks need is exercised for real. mrsd logs only to a file on this
platform, so progress is judged from screenshots and from what the server received.
"""
import os, subprocess, sys, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd-macppc.img")
OUT = os.environ.get("OUT", "/tmp/mrs-ppc")
PORT = os.environ.get("PORT", "4931")
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        fails.append(name)


srv_log = open(os.path.join(OUT, "server.log"), "w")
env = dict(os.environ, MRS_FORCE_CLONE="1", MRS_INPUT_DRYRUN="1")
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", PORT, "--width", "1024", "--height", "768", "--fps", "5"],
                       stdout=srv_log, stderr=subprocess.STDOUT, env=env)
# BOOTDEV=hd:2 names no file: Open Firmware then runs the blessed folder's tbxi (the CHRP
# script), which is the path a real Mac's Option-key picker takes.
BOOTDEV = os.environ.get("BOOTDEV", "hd:2,\\ofboot.b")
q = Qemu.ppc(IMG, mem=256, cpu=os.environ.get("CPU", "g4"), extra=["-prom-env", f"boot-device={BOOTDEV}"]).start()


def server_log():
    return open(os.path.join(OUT, "server.log")).read()


try:
    # Wait for the client to connect (the server logs the connection).
    end = time.time() + int(os.environ.get("BOOT_WAIT", "240"))
    while "client connected" not in server_log() and time.time() < end:
        time.sleep(2)
    check("the PowerPC client booted, got an address and connected", "client connected" in server_log())
    time.sleep(20)
    q.screenshot(os.path.join(OUT, "1-stream.png"))
    # ADB keyboard: 'a' and caps lock reach the server as USB HID usages.
    q.sendkey("a"); q.sendkey("shift-b"); time.sleep(3)
    q.mouse(30, 10); q.monitor("mouse_button 1", wait=0.3); q.monitor("mouse_button 0", wait=0.3); time.sleep(4)
    s = server_log()
    check("ADB key 'a' arrives as HID usage 4", "key(usage: 4, down: true)" in s, s[-500:])
    check("ADB shift arrives as HID usage 225", "usage: 225, down: true" in s)
    check("ADB mouse motion arrives", "mouseRel" in s)
    check("ADB mouse click arrives", "button(button: 0, down: true)" in s)
    q.screenshot(os.path.join(OUT, "2-after-input.png"))
finally:
    q.stop()
    srv.terminate()
print("artifacts in", OUT)
sys.exit(1 if fails else 0)
