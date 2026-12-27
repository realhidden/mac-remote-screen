#!/usr/bin/env python3
"""An emulated Intel Mac without any disk starts from the network, with the app's own server
(NetBoot) handing out the system.

  tests/qemu-netboot.py out/release LOADERS [amd64|i386 ...]

LOADERS: bootx64.efi and bootia32.efi: QEMU's firmware takes no fat file, as Macs do. Its own TFTP
stands in for the first step (BSDP and TFTP have tests of their own); everything after that, the
kernel and the root, comes from the app's code.
"""
import os, socket, subprocess, sys, tempfile, time
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
sys.path.insert(0, os.path.join(ROOT, "image", "netbsd", "storm"))
from qemu import Qemu

REL, LOADERS = map(os.path.abspath, sys.argv[1:3])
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


server = subprocess.Popen(["swift", "test", "--skip-build", "--filter", "testServesTheEmulator"], cwd=f"{ROOT}/server", stdout=open(f"{W}/server.log", "w"),
                          stderr=subprocess.STDOUT, env=dict(os.environ, MRS_NETBOOT=REL, MRS_NETBOOT_FLAG=flag, NO_COLOR="1"))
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
        a[n] += f",hostfwd=tcp:127.0.0.1:{port}-:4920"
        # The firmware starts over a card it has a driver for; the kernel has one for the other.
        a += ["-netdev", f"user,id=n1,tftp={tftp},bootfile=netboot.efi", "-device", "virtio-net-pci,netdev=n1,bootindex=0,romfile=",
              "-device", "virtio-rng-pci"]     # the firmware wants one for its network, a Core Duo has none
        q.start()
        try:
            t0, up = time.time(), False
            while not up and time.time() - t0 < 100:
                time.sleep(3)
                up = answers(port)
            check(f"{arch}: the client answers, {time.time() - t0:.0f} s after power-on", up)
            time.sleep(4)
            q.screenshot(f"{W}/{arch}.png")
        finally:
            q.stop()
finally:
    if os.path.exists(flag):
        os.remove(flag)
    server.wait(20)
print("artifacts in", W)
sys.exit(1 if fails else 0)
