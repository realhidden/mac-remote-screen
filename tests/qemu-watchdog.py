#!/usr/bin/env python3
"""A stuck picture loop puts what it hangs on on the screen (client/src/watchdog.rs,
kernel/mrs_bootwdog.c): leave mrsd alone past the watchdog's minute, freeze it, look.

  tests/qemu-watchdog.py [IMG]   (IMG built with MRS_SSHD=1 MRS_SERIAL=1)
"""
import os, re, subprocess, sys, time
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd.img")
OUT = os.environ.get("OUT", "/tmp/mrs-watchdog")
PORT = int(os.environ.get("SSH_PORT", "2242"))
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""), flush=True)
    if not ok:
        fails.append(name)


def ssh(cmd):
    return subprocess.run(["ssh", "-p", str(PORT), "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
                           "-o", "ConnectTimeout=10", "root@127.0.0.1", cmd], capture_output=True, text=True, timeout=30)


q = Qemu(IMG, ssh_port=PORT).start()
try:
    q.wait_serial(r"\[MRS\] rc: done", 120)
    for _ in range(20):
        if ssh("true").returncode == 0:
            break
        time.sleep(1)
    r = ssh("wdogctl; grep -h 'MRS 35' /var/log/mrsd.log; dmesg | grep -i 'hw.mrs' ; sysctl hw.mrs.nmitest ddb.onpanic")
    print(r.stdout)
    check("armed", "swwdog0" in r.stdout and "armed" in r.stdout, r.stdout + r.stderr)
    time.sleep(int(os.environ.get("QUIET", "75")))
    check("quiet while the loop turns", "timer expired" not in q.log() and ssh("true").returncode == 0)
    r = ssh("pkill -STOP -f '^/usr/local/bin/mrsd'; sleep 1; ps -axo pid,stat,ucomm,args | grep '[m]rsd --display'")
    print(r.stdout)
    check("frozen", " T" in r.stdout, r.stdout + r.stderr)
    time.sleep(68)
    try:
        alive = ssh("true").returncode == 0
    except subprocess.TimeoutExpired:
        alive = False
    check("fires when it stops", not alive)
    q.screenshot(os.path.join(OUT, "stuck.png"))
    # The kernel console is not on the serial port: its message buffer is in memory.
    mem = os.path.join(OUT, "mem.bin")
    q.monitor(f"pmemsave 0 0x80000000 \"{mem}\"", 8)
    m = re.search(rb"picture loop, waits for \w+:\s[ -~\n]{0,600}", open(mem, "rb").read())
    os.unlink(mem)
    check("names mrsd's threads", m is not None)
    print(m.group().decode() if m else "")
    print("look at " + os.path.join(OUT, "stuck.png"))
finally:
    open(os.path.join(OUT, "serial.log"), "w").write(q.log())
    q.stop()
print("failed: " + ", ".join(fails) if fails else "all passed")
sys.exit(bool(fails))
