#!/usr/bin/env python3
"""The released stick, written by the Mac app's own code (StickWriter), in emulated Intel Macs: does
it start, and are its owner's WiFi, ssh key and firmware there?

  tests/qemu-stick.py out/release/MacRemoteScreen-stick.img.xz LOADERS [amd64|i386 ...]

LOADERS: bootx64.efi, bootia32.efi, netbsd.gz and netbsd32.gz (QEMU's firmware reads no HFS+, so
they come from a FAT disk next to the stick, as in qemu-install-mbr.py).
"""
import json, os, shutil, subprocess, sys, tempfile, time
ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
sys.path.insert(0, os.path.join(ROOT, "image", "netbsd", "storm"))
from qemu import Qemu

XZ, LOADERS = os.path.abspath(sys.argv[1]), sys.argv[2]
W = tempfile.mkdtemp(prefix="mrs-stick-")
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if not ok else ""), flush=True)
    if not ok:
        fails.append(name)


key, stick = f"{W}/key", f"{W}/stick.img"
subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", key], check=True)
r = subprocess.run(["swift", "test", "--filter", "testMakesAStickForTheEmulator"], cwd=f"{ROOT}/server", capture_output=True, text=True,
                   env=dict(os.environ, MRS_STICK=XZ, MRS_STICK_OUT=stick, MRS_STICK_KEY=key + ".pub", NO_COLOR="1"))
check("the app's code writes the stick", r.returncode == 0 and os.path.getsize(stick) > 0, r.stdout[-1500:])
esp = f"{W}/esp"
os.makedirs(f"{esp}/EFI/BOOT")
for n in ("bootx64", "bootia32"):
    shutil.copy(f"{LOADERS}/{n}.efi", f"{esp}/EFI/BOOT/{n.upper()}.EFI")
for n in ("netbsd.gz", "netbsd32.gz"):
    shutil.copy(f"{LOADERS}/{n}", esp)
recipe = json.load(open(f"{ROOT}/driver/firmware/recipe.json"))

for i, arch in enumerate(sys.argv[3:] or ["amd64", "i386"]):
    if fails:
        break
    port = 2300 + os.getpid() % 500 + i
    q = Qemu(stick, arch=arch, cpu="max" if arch == "amd64" else "coreduo", ssh_port=port, extra=[
        "-drive", f"file=fat:{esp},format=raw,if=none,id=fat,readonly=on",
        "-device", "usb-storage,bus=ehci.0,drive=fat,bootindex=0"])
    q.args = [a.replace(",snapshot=on", "") for a in q.args]
    q.start()

    def ssh(cmd):
        r = subprocess.run(["ssh", "-i", key, "-p", str(port), "-o", "IdentitiesOnly=yes", "-o", "StrictHostKeyChecking=no", "-o", "BatchMode=yes",
                            "-o", f"UserKnownHostsFile={W}/kh{i}", "-o", "ConnectTimeout=4", "-o", "LogLevel=ERROR", "root@127.0.0.1", cmd],
                           capture_output=True, text=True)
        return r.stdout if r.returncode == 0 else None

    try:
        end, log = time.time() + 150, None
        while log is None and time.time() < end:
            time.sleep(3)
            log = ssh("cat /var/log/mrs.log")
        check(f"{arch}: starts and lets the key in", log is not None)
        if log is None:
            q.screenshot(f"{W}/{arch}.png")
            continue
        check(f"{arch}: the log says so", f"setup: {len(recipe['files']) + 2} things" in log, log[-800:])
        conf = ssh("cat /etc/wpa_supplicant.conf; ls -l /etc/wpa_supplicant.conf") or ""
        check(f"{arch}: the WiFi network is saved, its password is not", "ssid=" + b"Emulated Net".hex() in conf and "psk=" in conf
              and "password" not in conf and "-rw-------" in conf, conf)
        have = ssh("cd /libdata/firmware && for d in bwn/v4 bwi/v3 fthd; do ls -l $d; done") or ""
        check(f"{arch}: all firmware is there", all(f["name"].rsplit("/", 1)[1] in have for f in recipe["files"]), have[-600:])
        check(f"{arch}: the client runs", ssh("pgrep mrsd") is not None or "mrsd" in (ssh("ps -ax") or ""))
        q.screenshot(f"{W}/{arch}.png")
    finally:
        q.stop()
print("artifacts in", W)
sys.exit(1 if fails else 0)
