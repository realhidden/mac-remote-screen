#!/usr/bin/env python3
"""Lid sleep under QEMU: closing the lid drops the stream and keeps it dropped, opening it
brings the stream back.

  tests/qemu-lid.py [IMG]   (build with MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1 MRS_SSHD=1)

QEMU has no lid, so the test writes what powerd's lid_switch script would write
(/var/run/mrs-lid) over ssh (your key from storm/ssh_authorized_keys).
"""
import os, re, subprocess, sys, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd.img")
OUT = os.environ.get("OUT", "/tmp/mrs-lid")
PORT = int(os.environ.get("SSH_PORT", "2222"))
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        fails.append(name)


def server_log():
    return open(os.path.join(OUT, "server.log")).read()


def connects():
    return len(re.findall(r"\[tcp\] client connected", server_log()))


def wait(cond, timeout):
    end = time.time() + timeout
    while time.time() < end:
        if cond():
            return True
        time.sleep(1)
    return cond()


def seen(rx, timeout):
    try:
        q.wait_serial(rx, timeout)
        return True
    except TimeoutError:
        return False


def lid(state):
    subprocess.run(["ssh", "-p", str(PORT), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                    "-o", "ConnectTimeout=10", "-o", "LogLevel=ERROR", "root@127.0.0.1",
                    f"echo {state} >/var/run/mrs-lid"], check=True, timeout=30)


srv_log = open(os.path.join(OUT, "server.log"), "w")
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", "4931", "--width", "1024", "--height", "768", "--fps", "10"],
                       stdout=srv_log, stderr=subprocess.STDOUT)
q = Qemu(IMG, ssh_port=PORT).start()
try:
    q.wait_serial(r"\[MRS\] rc: done", 180)
    check("streaming before the lid closes", wait(lambda: connects() >= 1, 120))
    time.sleep(5)
    lid("closed")
    check("mrsd notices the lid closing", seen(r"lid closed: sleeping", 20))
    check("the stream is dropped", wait(lambda: "dropping the stream" in open(q.serial).read(), 15))
    time.sleep(12)
    q.screenshot(os.path.join(OUT, "1-asleep.png"))
    check("no reconnect while the lid is closed", connects() == 1, f"{connects()} connects")
    lid("open")
    check("mrsd wakes when the lid opens", seen(r"lid open: awake", 20))
    check("the stream comes back", wait(lambda: connects() >= 2, 60), f"{connects()} connects")
    time.sleep(5)
    q.screenshot(os.path.join(OUT, "2-awake.png"))
finally:
    q.stop()
    srv.terminate()
print(f"artifacts in {OUT}")
sys.exit(1 if fails else 0)
