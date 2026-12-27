#!/usr/bin/env python3
"""An emulated Intel Mac without any disk starts from the network, with the app's own server
(NetBoot) handing out the system.

  tests/qemu-netboot.py out/release LOADERS [amd64|i386 ...]

LOADERS: bootx64.efi and bootia32.efi: QEMU's firmware takes no fat file, as Macs do. Its own TFTP
stands in for the first step (BSDP and TFTP have tests of their own); everything after that, the
kernel and the root, comes from the app's code.

PAUSE=50 (seconds): the app says nothing for that long in the middle of the root, while packets that
are none of the loader's business keep coming, as on any home network.
"""
import os, signal, socket, struct, subprocess, sys, tempfile, threading, time, zlib
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
sys.path.insert(0, os.path.join(ROOT, "image", "netbsd", "storm"))
from qemu import Qemu

REL, LOADERS = map(os.path.abspath, sys.argv[1:3])
PAUSE = float(os.environ.get("PAUSE", 0))
W = tempfile.mkdtemp(prefix="mrs-netboot-")
flag, fails = f"{W}/serving", []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if not ok else ""), flush=True)
    if not ok:
        fails.append(name)


def answers(port):
    """mrsd listens on 4920: silent at first, and it hangs up when what comes is no stream. The
    emulator accepts for any guest: one that is not up yet never hangs up, one without mrsd at once."""
    with socket.create_connection(("127.0.0.1", port), 3) as c:
        c.settimeout(2)
        try:
            c.recv(1)
            return False
        except TimeoutError:
            pass
        except OSError:
            return False
        try:
            c.sendall(b"not a stream" * 100)
            return c.recv(1) == b""
        except TimeoutError:
            return False
        except OSError:
            return True


def settings(entries):
    """What StickSetup.encoded() makes (server/Sources/StickWriter/Setup.swift)."""
    body = b"".join(struct.pack(">HI", len(n), len(d)) + n.encode() + d for n, d in entries)
    out = b"MRSSETUP1".ljust(16, b"\0") + struct.pack(">II", len(body), zlib.crc32(body)) + body
    return out + bytes(-len(out) % 512)


def pause(pid, stray, done):
    """The app is not there for a while, and the network is not silent meanwhile."""
    seen = open(f"{W}/server.log").read().count("Loads netroot")
    while open(f"{W}/server.log").read().count("Loads netroot") == seen:
        if done.wait(0.02):
            return
    os.kill(pid, signal.SIGSTOP)
    print(f"  the app is silent for {PAUSE:.0f} s", flush=True)
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as u:
            for _ in range(int(PAUSE * 50)):
                u.sendto(b"not for the loader", ("127.0.0.1", stray))
                if done.wait(0.02):
                    break
    finally:
        os.kill(pid, signal.SIGCONT)


key = f"{W}/key"
subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", key], check=True)
big = os.urandom(1500000)
open(f"{W}/setup", "wb").write(settings([("wifi", b"Emulated Net\0" + b"0123456789abcdef" * 4), ("ssh", open(key + ".pub", "rb").read()), ("firmware/test/big", big)]))
server = subprocess.Popen(["swift", "test", "--skip-build", "--filter", "testServesTheEmulator"], cwd=f"{ROOT}/server", stdout=open(f"{W}/server.log", "w"),
                          stderr=subprocess.STDOUT, env=dict(os.environ, MRS_NETBOOT=REL, MRS_NETBOOT_FLAG=flag, MRS_NETBOOT_SETUP=f"{W}/setup", NO_COLOR="1"))
try:
    for _ in range(150):
        if os.path.exists(flag) or server.poll() is not None:
            break
        time.sleep(0.2)
    check("the app's server runs", os.path.exists(flag), open(f"{W}/server.log").read()[-800:])
    for arch in [] if fails else sys.argv[3:] or ["amd64", "i386"]:
        tftp = f"{W}/{arch}"
        os.makedirs(tftp)
        efi = open(f"{LOADERS}/{'bootx64' if arch == 'amd64' else 'bootia32'}.efi", "rb").read()
        blank = b"MRSNETBOOT server=000.000.000.000 client=000.000.000.000"
        assert efi.count(blank) == 1
        open(f"{tftp}/netboot.efi", "wb").write(efi.replace(blank, b"MRSNETBOOT server=010.000.002.002 client=010.000.002.015"))
        port = 4950 + os.getpid() % 40
        q = Qemu("/dev/null", arch=arch, cpu="max" if arch == "amd64" else "coreduo", mem=1024)
        a = q.args
        at = a.index(f"file=/dev/null,format=raw,if=none,id=hd,snapshot=on")
        del a[at - 1:at + 5]                    # no disk at all
        n = next(i for i, x in enumerate(a) if x.startswith("user,id=n0"))
        a[n] += f",hostfwd=tcp:127.0.0.1:{port}-:4920,hostfwd=tcp:127.0.0.1:{port + 100}-:22"
        # The firmware starts over a card it has a driver for; the kernel has one for the other.
        a += ["-netdev", f"user,id=n1,tftp={tftp},bootfile=netboot.efi,hostfwd=udp:127.0.0.1:{port + 200}-:9999", "-device", "virtio-net-pci,netdev=n1,bootindex=0,romfile=",
              "-device", "virtio-rng-pci"]     # the firmware wants one for its network, a Core Duo has none
        done = threading.Event()
        if PAUSE:
            threading.Thread(target=pause, args=(int(open(flag).read()), port + 200, done)).start()
        q.start()
        try:
            t0, up = time.time(), False
            while not up and time.time() - t0 < 100 + PAUSE:
                if PAUSE and 20 < time.time() - t0 < 30:
                    q.screenshot(f"{W}/{arch}-pause.png")
                time.sleep(3)
                up = answers(port)
            check(f"{arch}: the client answers, {time.time() - t0:.0f} s after power-on", up)
            r = subprocess.run(["ssh", "-i", key, "-p", str(port + 100), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "BatchMode=yes",
                                "-o", f"UserKnownHostsFile={W}/kh-{arch}", "-o", "ConnectTimeout=10", "-o", "ConnectionAttempts=3", "-o", "LogLevel=ERROR", "root@127.0.0.1",
                                "cat /var/log/mrs.log /etc/wpa_supplicant.conf; wc -c /libdata/firmware/test/big; df -h /; sysctl kern.root_device"], capture_output=True, text=True)
            check(f"{arch}: its key gets in", r.returncode == 0, r.stderr)
            check(f"{arch}: WiFi and firmware are there", "setup: 3 things" in r.stdout and b"Emulated Net".hex() in r.stdout and str(len(big)) in r.stdout, r.stdout[-1500:])
            open(f"{W}/{arch}.log", "w").write(r.stdout)
            q.screenshot(f"{W}/{arch}.png")
        finally:
            done.set()
            q.stop()
finally:
    if os.path.exists(flag):
        os.remove(flag)
    server.wait(20)
print("artifacts in", W)
sys.exit(1 if fails else 0)
