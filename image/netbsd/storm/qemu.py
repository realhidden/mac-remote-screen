#!/usr/bin/env python3
"""Boot the appliance image under QEMU/UEFI and drive it.

  qemu.py boot  IMG [--wait SECS]     boot, log serial, screendump at the end
  qemu.py shell IMG                   boot and keep running (monitor on ./qemu.sock)

Library use (see tests/): Qemu(img).start(); .wait_serial(rx, t); .screenshot(png);
.sendkey('ret'); .type('text'); .mouse(dx, dy); .stop().

Needs: brew install qemu. The disk is opened with -snapshot, so nothing the guest
writes reaches the image.
"""
import os, re, socket, subprocess, sys, time, shutil, tempfile

FW = {
    "amd64": ("qemu-system-x86_64", "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"),
    # 32-bit UEFI firmware: what the 2006 Core Duo Macs have.
    "i386": ("qemu-system-i386", "/opt/homebrew/share/qemu/edk2-i386-code.fd"),
    # A 64-bit CPU behind 32-bit firmware: the 2006-2008 Core 2 Macs. The amd64
    # image has to go through BOOTIA32.EFI.
    "amd64-efi32": ("qemu-system-x86_64", "/opt/homebrew/share/qemu/edk2-i386-code.fd"),
}
FW_VARS = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"


class Qemu:
    def __init__(self, img, workdir=None, usb_disk=True, mem=2048, extra=(), cpu="max", arch="amd64", ssh_port=None):
        self.img = img
        self.dir = workdir or tempfile.mkdtemp(prefix="mrs-qemu-")
        self.serial = os.path.join(self.dir, "serial.log")
        self.sock = os.path.join(self.dir, "mon.sock")
        self.vars = os.path.join(self.dir, "vars.fd")
        shutil.copy(FW_VARS, self.vars)
        open(self.serial, "w").close()
        disk = (["-device", "usb-ehci,id=ehci", "-device", "usb-storage,bus=ehci.0,drive=hd"]
                if usb_disk else ["-device", "ide-hd,drive=hd,bus=ide.0"])
        qemu_bin, fw_code = FW[arch]
        self.args = [
            qemu_bin, "-machine", "q35", "-cpu", cpu, "-m", str(mem), "-smp", "2",
            "-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={fw_code}",
            "-drive", f"if=pflash,format=raw,unit=1,file={self.vars}",
            "-drive", f"file={img},format=raw,if=none,id=hd,snapshot=on", *disk,
            "-vga", "std", "-display", "none",
            "-netdev", "user,id=n0" + (f",hostfwd=tcp:127.0.0.1:{ssh_port}-:22" if ssh_port else ""),
            "-device", "e1000,netdev=n0",
            "-device", "qemu-xhci,id=xhci", "-device", "usb-kbd,bus=xhci.0", "-device", "usb-mouse,bus=xhci.0",
            "-serial", f"file:{self.serial}",
            "-monitor", f"unix:{self.sock},server,nowait",
            *extra,
        ]
        self.p = None
        self.t0 = None

    @classmethod
    def ppc(cls, img, kernel=None, workdir=None, mem=512, append="", extra=(), nographic=False, cpu="g4"):
        """PowerMac (mac99, G4 or cpu="750": a G3) under OpenBIOS. Boots the disk's own bootxx/ofwboot, or
        `kernel` directly (-kernel) when given."""
        self = cls.__new__(cls)
        self.img = img
        self.dir = workdir or tempfile.mkdtemp(prefix="mrs-qemu-ppc-")
        self.serial = os.path.join(self.dir, "serial.log")
        self.sock = os.path.join(self.dir, "mon.sock")
        open(self.serial, "w").close()
        self.args = [
            "qemu-system-ppc", "-M", "mac99", "-cpu", cpu, "-m", str(mem),
            "-drive", f"file={img},format=raw,if=ide,snapshot=on",
            *(["-nographic"] if nographic else ["-g", "1024x768x32", "-display", "none"]),
            "-netdev", "user,id=n0", "-device", "e1000,netdev=n0",
            "-serial", f"file:{self.serial}",
            "-monitor", f"unix:{self.sock},server,nowait",
        ]
        self.args += list(extra)
        if kernel:
            self.args += ["-kernel", kernel, "-append", append]
        self.p = None
        self.t0 = None
        return self

    def start(self):
        self.p = subprocess.Popen(self.args, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.t0 = time.time()
        for _ in range(100):
            if os.path.exists(self.sock):
                break
            time.sleep(0.1)
        return self

    def log(self):
        return open(self.serial, errors="replace").read()

    def wait_serial(self, rx, timeout=120):
        """Wait for a regex in the serial log; returns (match, seconds since start)."""
        end = time.time() + timeout
        pat = re.compile(rx)
        while time.time() < end:
            m = pat.search(self.log())
            if m:
                return m, time.time() - self.t0
            if self.p.poll() is not None:
                raise RuntimeError("qemu exited: " + (self.p.stderr.read().decode() if self.p.stderr else ""))
            time.sleep(0.25)
        raise TimeoutError(f"no {rx!r} in serial log after {timeout}s; tail:\n" + self.log()[-1500:])

    def monitor(self, cmd, wait=0.15):
        s = socket.socket(socket.AF_UNIX)
        s.connect(self.sock)
        s.settimeout(2)
        try:
            s.recv(4096)
        except Exception:
            pass
        s.sendall((cmd + "\n").encode())
        time.sleep(wait)
        try:
            out = s.recv(65536).decode(errors="replace")
        except Exception:
            out = ""
        s.close()
        return out

    def screenshot(self, png):
        ppm = os.path.join(self.dir, "shot.ppm")
        self.monitor(f"screendump {ppm}", wait=0.6)
        if not os.path.exists(ppm):
            raise RuntimeError("screendump produced nothing")
        subprocess.run(["sips", "-s", "format", "png", ppm, "--out", png], capture_output=True, check=True)
        return png

    def sendkey(self, key, wait=0.12):
        self.monitor(f"sendkey {key}", wait=wait)

    def type(self, text):
        names = {" ": "spc", "-": "minus", "=": "equal", ".": "dot", ",": "comma", "/": "slash", "_": "shift-minus"}
        for ch in text:
            if ch in names:
                self.sendkey(names[ch])
            elif ch.isupper():
                self.sendkey("shift-" + ch.lower())
            else:
                self.sendkey(ch)

    def mouse(self, dx, dy):
        self.monitor(f"mouse_move {dx} {dy}")

    def stop(self):
        if self.p and self.p.poll() is None:
            self.monitor("quit", wait=0.2)
            try:
                self.p.wait(5)
            except Exception:
                self.p.kill()


if __name__ == "__main__":
    mode, img = sys.argv[1], sys.argv[2]
    wait = int(sys.argv[sys.argv.index("--wait") + 1]) if "--wait" in sys.argv else 90
    q = Qemu(img).start()
    print("workdir", q.dir)
    try:
        if mode == "boot":
            time.sleep(wait)
            print(q.log()[-4000:])
            print("screenshot:", q.screenshot(os.path.join(q.dir, "screen.png")))
        else:
            print("monitor:", q.sock, " serial:", q.serial)
            q.p.wait()
    finally:
        q.stop()
