#!/usr/bin/env python3
"""Sound on a clone-mode stream, on real NetBSD under QEMU: the Mac's sound reaches the
appliance's speakers (HDA codec, wav backend) and the microphone path reaches the server.

  tests/qemu-audio.py [IMG]     (image built with MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1,
                                 kernel with audio: kernel/mkconf.py keeps audio + hdaudio + hdafg)

The server sends a 440 Hz tone (MRS_AUDIO_TONE) instead of capturing real sound; the check
is that QEMU's wav output holds a tone, i.e. samples went through mrsd -> /dev/audio -> HDA.
The microphone check counts bytes the server received (MRS_MIC_DRYRUN); QEMU's `none` backend
records silence, which is enough to prove the path.
"""
import array, os, struct, subprocess, sys, time, wave
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
ARCH = os.environ.get("ARCH", "amd64")            # amd64 | i386
CPU = os.environ.get("CPU", "max" if ARCH == "amd64" else "coreduo")
IMG = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd.img")
OUT = os.environ.get("OUT", "/tmp/mrs-audio")
os.makedirs(OUT, exist_ok=True)
fails = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + (f"  {detail}" if detail and not ok else ""))
    if not ok:
        fails.append(name)


wav = os.path.join(OUT, "speaker.wav")
if os.path.exists(wav):
    os.remove(wav)
srv_log = open(os.path.join(OUT, "server.log"), "w")
env = dict(os.environ, MRS_FORCE_CLONE="1", MRS_INPUT_DRYRUN="1", MRS_AUDIO_TONE="1", MRS_MIC_DRYRUN="1")
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", "4931", "--width", "1024", "--height", "768"],
                       stdout=srv_log, stderr=subprocess.STDOUT, env=env)
q = Qemu(IMG, cpu=CPU, arch=ARCH, extra=["-audiodev", f"wav,id=a0,path={wav}",
                     "-audiodev", "none,id=a1",
                     "-device", "intel-hda", "-device", "hda-output,audiodev=a0", "-device", "hda-micro,audiodev=a1"]).start()
try:
    q.wait_serial(r"\[MRS 17\] first decoded frame", 150)
    check("stream started", True)
    check("handshake offered audio", "audio: speakers on" in q.log() or "[MRS 60]" in q.log(), q.log()[-800:])
    time.sleep(12)
    log = q.log()
    check("speakers opened", "speakers open" in log, log[-1200:])
    s = open(os.path.join(OUT, "server.log")).read()
    check("microphone bytes reached the server", "[audio] mic" in s, s[-600:])
finally:
    q.stop()
    srv.terminate()
    open(os.path.join(OUT, "serial.log"), "w").write(q.log())

# Is there a tone in what the HDA codec played? QEMU only fixes up the wav header on a clean
# exit, so read the PCM after the 44-byte header ourselves (48 kHz, 16 bit, stereo).
try:
    raw = open(wav, "rb").read()[44:]
    data = array.array("h", raw[: len(raw) // 2 * 2])
    peak = max((abs(v) for v in data), default=0)
    check("QEMU played samples", len(data) > 2 * 48000, f"{len(data) // 2} frames")
    check("they hold a signal (tone), not silence", peak > 2000, f"peak {peak}")
except Exception as e:
    check("wav readable", False, str(e))
print("artifacts in", OUT)
sys.exit(1 if fails else 0)
