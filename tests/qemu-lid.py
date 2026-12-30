#!/usr/bin/env python3
"""Lid sleep under QEMU: closing the lid drops the stream and keeps it dropped, opening it
brings the stream back. With suspend=off, a minute with the lid closed switches the machine off.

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


def streaming():
    return open(q.serial).read().split("[MRS] rc: ")[-1].count("first decoded frame") > 0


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


def ssh(cmd, check=True):
    subprocess.run(["ssh", "-p", str(PORT), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                    "-o", "ConnectTimeout=10", "-o", "LogLevel=ERROR", "root@127.0.0.1",
                    cmd], check=check, timeout=30)


def lid(state):
    ssh(f"echo {state} >/var/run/mrs-lid")


srv_log = open(os.path.join(OUT, "server.log"), "w")
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", "4931", "--width", "1024", "--height", "768", "--fps", "10"],
                       stdout=srv_log, stderr=subprocess.STDOUT)
q = Qemu(IMG, ssh_port=PORT).start()
try:
    q.wait_serial(r"\[MRS\] rc: done", 180)
    # The default is S3 after 3 s, which QEMU does not come back from by itself.
    ssh("echo suspend=off >>/etc/mrs.conf; sync; /sbin/reboot", check=False)
    check("starts again with suspend=off", wait(lambda: open(q.serial).read().count("[MRS] rc: done") >= 2, 120))
    before = connects()
    check("streaming before the lid closes", wait(lambda: connects() > before or streaming(), 120))
    time.sleep(5)
    before = connects()
    lid("closed")
    check("mrsd notices the lid closing", seen(r"lid closed: sleeping", 20))
    check("the stream is dropped", wait(lambda: "dropping the stream" in open(q.serial).read(), 15))
    time.sleep(12)
    q.screenshot(os.path.join(OUT, "1-asleep.png"))
    check("no reconnect while the lid is closed", connects() == before, f"{connects() - before} connects")
    lid("open")
    check("mrsd wakes when the lid opens", seen(r"lid open: awake", 20))
    check("the stream comes back", wait(lambda: connects() > before, 60))
    time.sleep(5)
    q.screenshot(os.path.join(OUT, "2-awake.png"))

    # suspend=off: a minute with the lid closed switches the machine off (the 12 s above did not).
    lid("closed")
    closed = time.time()
    check("switches off", wait(lambda: q.p.poll() is not None, 110))
    check("a minute after closing", 55 <= time.time() - closed <= 100, f"{time.time() - closed:.0f} s")
finally:
    q.stop()
    srv.terminate()
print(f"artifacts in {OUT}")
sys.exit(1 if fails else 0)
