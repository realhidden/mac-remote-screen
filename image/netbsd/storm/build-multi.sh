#!/bin/bash
# One stick for every Mac: Intel 64-bit, Intel 32-bit and PowerPC (G3, G4).
#   ./build-multi.sh       -> out/mrs-netbsd-multi.img (and the two sticks it is made of)
# Takes build.sh's knobs (MRS_SSHD, MRS_TAILSCALE, wifi.conf, ...).
set -euo pipefail
cd "$(dirname "$0")"
OUT=${OUTDIR:-out}
ARCH=macppc STEPS=mrsd,image,fetch ./build.sh
./build-x86.sh
python3 merge-multi.py "$OUT/mrs-netbsd-macppc.img" "$OUT/mrs-netbsd-x86-apm.img" "$OUT/mrs-netbsd-multi.img"
