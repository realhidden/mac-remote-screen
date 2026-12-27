#!/usr/bin/env python3
"""The same image on CPUs from SSE2-only to AVX2: it must boot, pick the right
decoder path, and decode a live H.264 stream on each.

  tests/qemu-cpus.py [IMG] [cpu ...]     (image built with MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1)

QEMU's TCG emulates exactly the feature set of the named model, so a binary that
needs SSE4.2 and is run on `qemu64` dies with SIGILL - which is what this catches.
"""
import os, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "image", "netbsd", "storm"))
from qemu import Qemu

ROOT = os.path.join(os.path.dirname(__file__), "..")
args = [a for a in sys.argv[1:]]
IMG = args.pop(0) if args and args[0].endswith(".img") else os.path.join(ROOT, "image/netbsd/storm/out/mrs-netbsd.img")
# model -> (expected decoder level, expected SIMD name)
MODELS = {
    "qemu64,-sse3": ("baseline", "SSE2"),  # SSE2 only: a K8-class / early-x86-64 CPU
    "qemu64":   ("baseline", "SSE3"),
    "Conroe":   ("baseline", "SSSE3"),    # Core 2 (Merom, 2006): SSSE3 but no SSE4
    "Penryn":   ("baseline", "SSE4.1"),   # Core 2 (45nm): SSE4.1 but no SSE4.2
    "Nehalem":  ("v2", "SSE4.2"),
    "Haswell":  ("v3", "AVX2"),
}
todo = args or list(MODELS)
OUT = os.environ.get("OUT", "/tmp/mrs-cpus")
os.makedirs(OUT, exist_ok=True)


def run(cpu):
    want_level, want_simd = MODELS[cpu]
    name = cpu.replace(",", "_")
    q = Qemu(IMG, cpu=cpu).start()
    try:
        q.wait_serial(r"\[MRS 10c\] cpu: ", 240)
        line = [l for l in q.log().splitlines() if "[MRS 10c] cpu:" in l][-1]
        ok_cpu = f"{want_simd}, decoder {want_level}" in line
        q.wait_serial(r"\[MRS 17\] first decoded frame", 180)
        time.sleep(3)
        q.screenshot(os.path.join(OUT, f"{name}.png"))
        sigill = "Illegal instruction" in q.log() or "signal 4" in q.log()
        print(f"{'PASS' if ok_cpu and not sigill else 'FAIL'} {cpu:8s} {line.split('cpu:')[1].strip()}  (expected {want_simd}, decoder {want_level})")
        return ok_cpu and not sigill
    except Exception as e:
        print(f"FAIL {cpu}: {e}")
        return False
    finally:
        q.stop()
        open(os.path.join(OUT, f"serial-{name}.log"), "w").write(q.log())


# One server for all (it takes any number of clients); three machines of two CPUs at a time.
srv = subprocess.Popen([os.path.join(ROOT, "server/.build/debug/mrs-server"), "--mode", "test", "--codec", "h264",
                        "--no-bonjour", "--port", "4931", "--width", "1024", "--height", "768"],
                       stdout=open(os.path.join(OUT, "server.log"), "w"), stderr=subprocess.STDOUT)
try:
    with ThreadPoolExecutor(3) as pool:
        ok = list(pool.map(run, todo))
finally:
    srv.terminate()
sys.exit(0 if all(ok) else 1)
