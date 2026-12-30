#!/usr/bin/env python3
"""What the Mac app gives an iMac G3, run by emulated ones: the script and what it loads come from
the app's own TFTP server, the root from the stick. One gets no answer from the app at first, one
has no stick and one a wrong disk, until the right one is plugged in; one is a G5, which our kernel
does not run on. Each has to say so.

  tests/qemu-netboot-g3.py out/release STICK

STICK: an image from release.sh, unpacked. OpenBIOS has no network, so the test fetches the files
the way Open Firmware does (blocks of 512, no options) and leaves them in the machine's memory;
the script's word "fetch" takes them from there. Everything else is as on the iMac.
"""
import os, re, socket, struct, subprocess, sys, tempfile, threading, time
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
REL, STICK = map(os.path.abspath, sys.argv[1:3])
W = tempfile.mkdtemp(prefix="mrs-netboot-g3-")
flag, fails = f"{W}/serving", []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if not ok else ""), flush=True)
    if not ok:
        fails.append(name)


def tftp(port, name):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.settimeout(5)
        s.sendto(b"\0\1" + name.encode() + b"\0octet\0", ("127.0.0.1", port))
        data, want = b"", 1
        while True:
            p, who = s.recvfrom(2048)
            op, n = struct.unpack(">HH", p[:4])
            if op != 3:
                raise SystemExit(f"{name}: {p[4:]!r}")
            s.sendto(struct.pack(">HH", 4, n), who)
            if n == want & 0xffff:
                data, want = data + p[4:], want + 1
                if len(p) < 516:
                    return data


for f in "ofwboot.xcf", "netbsd-g3.gz":
    os.stat(f"{REL}/{f}")
folder = f"{W}/netboot"
os.makedirs(folder)
for f in os.listdir(REL):
    os.symlink(f"{REL}/{f}", f"{folder}/{f}")
os.symlink(f"{ROOT}/image/netbsd/storm/macppc/mrsnet.fth", f"{folder}/mrsnet.fth")
server = subprocess.Popen(["swift", "test", "--skip-build", "--filter", "testServesTheEmulator"], cwd=f"{ROOT}/server", stdout=open(f"{W}/server.log", "w"),
                          stderr=subprocess.STDOUT, env=dict(os.environ, MRS_NETBOOT=folder, MRS_NETBOOT_FLAG=flag, NO_COLOR="1"))
try:
    for _ in range(150):
        if os.path.exists(flag) or server.poll() is not None:
            break
        time.sleep(0.2)
    check("the app's server runs", os.path.exists(flag), open(f"{W}/server.log").read()[-800:])
    if fails:
        sys.exit(1)
    port = 20000 + int(open(flag).read()) % 20000 + 1
    got = {f: tftp(port, f) for f in ("mrsnet.fth", "ofwboot.xcf", "netbsd-g3.gz")}
finally:
    if os.path.exists(flag):
        os.remove(flag)
    server.wait(20)

script = got["mrsnet.fth"].decode()
check("the script has both addresses and old line ends", "@SERVER@" not in script and "@CLIENT@" not in script and "\n" not in script
      and script.count("enet:127.0.0.1,") == 2 and script.count(",127.0.0.1\"") == 2, script[:900])
for f in "ofwboot.xcf", "netbsd-g3.gz":
    check(f"{f} arrives whole", got[f] == open(f"{REL}/{f}", "rb").read())
    open(f"{W}/{f}", "wb").write(got[f])

lines = script.split("\r")
a = next(i for i, l in enumerate(lines) if l.startswith(": fetch"))
b = next(i for i in range(a, len(lines)) if lines[i].strip() == ";")
lines[a:b + 1] = ["0 value there?", ": fetch ( path len addr -- size )", "there? 0= if -1 throw then", ">r 2drop",
                  f"r@ 1000000 = if 3000000 {len(got['ofwboot.xcf']):x} else 3100000 {len(got['netbsd-g3.gz']):x} then",
                  "swap over r> swap move", ";"]
open(f"{W}/blank.img", "wb").truncate(8 << 20)


class Mac:
    """An emulated G3 with Open Firmware's prompt and the kernel's messages on its serial port."""

    def __init__(self, name, disk, qemu="ppc", cpu="750"):
        self.name, self.out, self.mark, self.ok = name, b"", 0, True
        self.mon, sock = f"{W}/{name}.mon", f"{W}/{name}.serial"
        self.q = subprocess.Popen([f"qemu-system-{qemu}", "-M", "mac99", "-cpu", cpu, "-m", "256", "-nographic", "-prom-env", "auto-boot?=false",
                                   "-device", f"loader,file={W}/ofwboot.xcf,addr=0x3000000,force-raw=on", "-device", f"loader,file={W}/netbsd-g3.gz,addr=0x3100000,force-raw=on",
                                   "-drive", f"id=right,if=none,file={STICK},format=raw,snapshot=on", "-drive", f"id=wrong,if=none,file={W}/blank.img,format=raw,snapshot=on",
                                   *(["-device", f"usb-storage,drive={disk},id=first"] if disk else []),
                                   "-netdev", "user,id=n0", "-device", "sungem,netdev=n0", "-monitor", f"unix:{self.mon},server,nowait",
                                   "-serial", f"unix:{sock},server=on,wait=on"], stdin=subprocess.DEVNULL, stderr=open(f"{W}/{name}.err", "w"))
        self.c = socket.socket(socket.AF_UNIX)
        for _ in range(100):
            try:
                self.c.connect(sock)
                break
            except OSError:
                time.sleep(0.1)
        self.c.settimeout(0.2)

    def monitor(self, line):
        with socket.socket(socket.AF_UNIX) as m:
            m.connect(self.mon)
            time.sleep(0.2)
            m.sendall(line.encode() + b"\n")
            time.sleep(0.5)

    def read(self, secs, until):
        """Until what it says since `mark` matches."""
        end = time.time() + secs
        while time.time() < end:
            try:
                self.out += self.c.recv(65536)
            except TimeoutError:
                pass
            if re.search(until, self.out[self.mark:]):
                return True
        return False

    def type(self, line):
        self.mark = len(self.out)
        self.c.sendall(line.encode() + b"\r")

    def expect(self, what, secs, sign):
        """After a failure the rest is not worth waiting for."""
        if self.ok:
            self.ok = self.read(secs, sign)
            check(f"{self.name}: {what}", self.ok, self.out[self.mark:][-700:])

    def up_to_the_prompt(self, says=rb"3\. Type mrs-net and press Return\."):
        self.expect("Open Firmware's prompt", 40, rb"0 >\s*$")
        for l in lines:
            if self.ok and l.strip() and not l.startswith("\\"):
                self.type(l)
                self.read(5, rb"\n\d+ >\s*$")
        self.mark = 0
        self.expect("the script says what to do", 1, says)

    def end(self):
        self.q.terminate()
        open(f"{W}/{self.name}.txt", "wb").write(self.out)


UP = rb"filesystems up"


def normal():
    m = Mac("stick", "right")
    try:
        m.up_to_the_prompt()
        m.type("mrs-net")
        m.expect("without the app it says so", 5, rb"No answer from the Mac app at 127\.0\.0\.1")
        m.expect("and can try again", 5, rb"\n0 >\s*$")
        m.type("-1 to there?")
        m.read(5, rb"\n\d+ >\s*$")
        m.type("mrs-net")
        m.expect("both files are counted", 10, rb"1 of 2 .*KB\s+2 of 2 .*KB")
        m.expect("the kernel finds the stick", 60, rb"Found the USB stick")
        m.expect("the system comes up from it", 40, UP)
        if m.ok:
            said = m.out[m.mark:]
            check("stick: the hardware's list stays in the log", b"at mainbus0" not in said and b"missing" not in said, said[-700:])
    finally:
        m.end()


def missing():
    m = Mac("no-stick", None)
    try:
        m.up_to_the_prompt()
        m.type("-1 to there?")
        m.read(5, rb"\n\d+ >\s*$")
        m.type("mrs-net")
        m.expect("it says that the stick is missing", 75, rb"The USB stick is missing")
        m.monitor("device_add usb-storage,drive=right,id=late")
        m.expect("it goes on when that is plugged in", 30, rb"Found the USB stick")
        m.expect("the system comes up from it", 40, UP)
    finally:
        m.end()


def wrong():
    m = Mac("wrong-disk", "wrong")
    try:
        m.up_to_the_prompt()
        m.type("-1 to there?")
        m.read(5, rb"\n\d+ >\s*$")
        m.type("mrs-verbose")
        m.expect("all of the kernel's messages, when asked for", 40, rb"at mainbus0")
        m.expect("it says that the disk is a wrong one", 75, rb"is not a MacRemoteScreen stick")
        m.monitor("device_del first")
        time.sleep(3)
        m.monitor("device_add usb-storage,drive=right,id=late")
        m.expect("it goes on with the right one", 30, rb"Found the USB stick")
        m.expect("the system comes up from it", 40, UP)
    finally:
        m.end()


def g5():
    m = Mac("g5", None, "ppc64", "970fx")
    try:
        m.up_to_the_prompt(rb"This Mac has a G5 processor")
        m.type("mrs-net")
        m.expect("it loads nothing", 5, rb"This Mac has a G5[^>]*\n0 >\s*$")
        check("g5: and does not even ask", b"1 of 2" not in m.out[m.mark:], m.out[m.mark:][-700:])
    finally:
        m.end()


runs = [threading.Thread(target=t) for t in (normal, missing, wrong, g5)]
for t in runs:
    t.start()
for t in runs:
    t.join()
print("artifacts in", W)
sys.exit(1 if fails else 0)
