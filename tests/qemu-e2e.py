#!/usr/bin/env python3
"""End-to-end on real NetBSD under QEMU: boot, standby screen, connect to a host
server in clone mode, forward keyboard/pointer input, HUD/brightness keys.

  tests/qemu-e2e.py [IMG]        (build the image with MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1)
  ARCH=i386 tests/qemu-e2e.py    the 32-bit image on 32-bit UEFI firmware and a Core Duo CPU
  PORT=4932 OUT=... ...          for an image built with another MRS_SERVER port, to run two at once

Starts the Swift CLI server itself (test pattern, MRS_FORCE_CLONE, dry-run input)
and checks what it logged. Screenshots land in $OUT (default /tmp/mrs-e2e).
"""
import os, subprocess, sys, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
ARCH = os.environ.get("ARCH", "amd64")            # amd64 | i386
CPU = os.environ.get("CPU", "max" if ARCH == "amd64" else "coreduo")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    ROOT, "image/netbsd/storm/out", "mrs-netbsd.img" if ARCH == "amd64" else f"mrs-netbsd-{ARCH}.img")
OUT = os.environ.get("OUT", "/tmp/mrs-e2e")
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        fails.append(name)


srv_log = open(os.path.join(OUT, "server.log"), "w")
env = dict(os.environ, MRS_FORCE_CLONE="1", MRS_INPUT_DRYRUN="1")
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", os.environ.get("PORT", "4931"), "--width", "1024", "--height", "768"],
                       stdout=srv_log, stderr=subprocess.STDOUT, env=env)
q = Qemu(IMG, cpu=CPU, arch=ARCH).start()
try:
    m, t = q.wait_serial(r"\[MRS\] rc: done", 120)
    check("rc reached the end", True)
    print(f"  rc done {t:.1f}s after QEMU start")
    m, t = q.wait_serial(r"\[MRS 12k\].*opened in event mode", 30)
    check("keyboard opened in event mode", True)
    check("pointer opened", "wsmouse opened" in q.log())
    time.sleep(3)
    q.screenshot(os.path.join(OUT, "1-standby-or-stream.png"))

    m, t = q.wait_serial(r"\[MRS 17\] first decoded frame", 90)
    check("stream started (leaving standby)", True)
    check("handshake says clone", "stream mode: clone" in q.log())
    time.sleep(2)
    q.screenshot(os.path.join(OUT, "2-stream.png"))

    # Keyboard and pointer forwarding in clone mode.
    q.sendkey("a"); q.sendkey("shift-b"); q.mouse(30, 10); time.sleep(0.5)
    q.monitor("mouse_button 1", wait=0.2); q.monitor("mouse_button 0", wait=0.2)
    q.sendkey("f1"); time.sleep(1)
    s = open(os.path.join(OUT, "server.log")).read()
    check("server got key a", "key(usage: 4, down: true)" in s, s[-600:])
    check("server got shift (usage 225)", "key(usage: 225, down: true)" in s)
    check("server got mouse motion", "mouseRel" in s)
    check("server got left click", "button(button: 0, down: true)" in s)
    check("F1 forwarded to the Mac while the HUD is hidden", "key(usage: 58, down: true)" in s)

    # Caps toggles the HUD *and* reaches the Mac; with the HUD up F1 is brightness, not forwarded.
    n_before = s.count("usage: 58")
    q.sendkey("caps_lock"); time.sleep(1.2)
    s = open(os.path.join(OUT, "server.log")).read()
    check("caps reaches the Mac", "usage: 57, down: true" in s)
    q.screenshot(os.path.join(OUT, "3-hud.png"))
    q.sendkey("f1"); time.sleep(1)
    s = open(os.path.join(OUT, "server.log")).read()
    check("F1 with HUD up is swallowed (not forwarded)", s.count("usage: 58") == n_before)
    check("HUD toggled on", "CapsLock: HUD on" in q.log())
    # F7 opens the detailed view (3-hud-open.png), and is not the Mac's while the HUD is up.
    q.sendkey("f7"); time.sleep(1.5)
    q.screenshot(os.path.join(OUT, "3-hud-open.png"))
    s = open(os.path.join(OUT, "server.log")).read()
    check("F7 with HUD up is swallowed (not forwarded)", "usage: 64" not in s)
finally:
    q.stop()
    srv.terminate()
    open(os.path.join(OUT, "serial.log"), "w").write(q.log())
    print("artifacts in", OUT)
sys.exit(1 if fails else 0)
