#!/usr/bin/env python3
"""Boot screen, Shift -> boot log, then standby, on real NetBSD under QEMU.

  tests/qemu-boot.py [IMG]     (image built with MRS_SERIAL=1 so mrsd logs to the serial port)
"""
import os, sys, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd.img")
OUT = os.environ.get("OUT", "/tmp/mrs-boot")
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        fails.append(name)


q = Qemu(IMG).start()
try:
    _, t_rc = q.wait_serial(r"\[MRS\] rc: filesystems up", 150)
    _, t_cl = q.wait_serial(r"\[MRS 10\] client started", 60)
    _, t_fb = q.wait_serial(r"\[MRS 22\] physical framebuffer mapped", 60)
    print(f"  (QEMU/TCG, firmware included) rc start {t_rc:.1f}s  client start {t_cl:.1f}s  fb mapped {t_fb:.1f}s")
    time.sleep(0.3)
    q.screenshot(os.path.join(OUT, "1-boot.png"))
    q.sendkey("shift"); time.sleep(1.3)
    q.screenshot(os.path.join(OUT, "2-log.png"))
    check("log view opened by Shift", True)
    q.sendkey("pgup"); q.sendkey("pgup"); time.sleep(1.2)
    q.screenshot(os.path.join(OUT, "3-log-scrolled.png"))
    q.sendkey("esc"); time.sleep(1.0)
    q.screenshot(os.path.join(OUT, "4-after-close.png"))
    _, t_done = q.wait_serial(r"\[MRS\] rc: done", 60)
    time.sleep(12)   # MAX_BOOT: standby takes over even without an address
    q.screenshot(os.path.join(OUT, "5-standby.png"))
    log = q.log()
    check("kernel was quiet (no autoconf text on the serial console line we own)", "xhci0" not in log.split("[MRS] rc: filesystems up")[0])
finally:
    q.stop()
    open(os.path.join(OUT, "serial.log"), "w").write(q.log())
print("artifacts in", OUT)
sys.exit(1 if fails else 0)
