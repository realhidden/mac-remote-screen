#!/bin/bash
# Cross-toolchain + base system for another NetBSD port, from the same pinned
# source tree the amd64 image uses. Runs in `netbsd-kernel-build` with the
# mrs-netbsd-storm volume at /work. Long (toolchain: ~30 min, base: ~40 min on
# 12 cores); safe to re-run, it resumes (-u).
#
#   MACHINE=i386   ./build-world.sh     -> /work/obj-i386/destdir.i386
#   MACHINE=macppc ./build-world.sh     -> /work/obj-macppc/destdir.macppc
set -uo pipefail
M=${MACHINE:?set MACHINE}
JOBS=${JOBS:-8}
SRC=/work/src; TOOLS=/work/tools-$M; OBJ=/work/obj-$M
LOG=/out/world-$M.log
say() { echo "==> $(date +%H:%M:%S) $*" | tee -a "$LOG"; }
mkdir -p "$TOOLS" "$OBJ" /out
cd "$SRC"
say "tools for $M"
./build.sh -j "$JOBS" -u -m "$M" -T "$TOOLS" -O "$OBJ" tools >>"$LOG" 2>&1 || { say "tools FAILED"; exit 1; }
say "base system for $M"
# postinstall noise at the end of `build` is expected in a container (see the
# amd64 job); what matters is that the libraries and binaries were produced.
./build.sh -j "$JOBS" -u -m "$M" -T "$TOOLS" -O "$OBJ" build >>"$LOG" 2>&1 || say "build returned non-zero (continuing; checking output)"
D=$(ls -d "$OBJ"/destdir.* 2>/dev/null | head -1)
[ -n "$D" ] && [ -f "$D/bin/sh" ] && [ -f "$D/usr/sbin/wpa_supplicant" ] && say "OK: $D" || { say "FAILED: no usable destdir"; exit 1; }
