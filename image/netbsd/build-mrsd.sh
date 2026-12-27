#!/bin/bash
# Cross-build mrsd for NetBSD, inside the container.
#
# The build runs entirely in the container's own filesystem and the repository
# is mounted read-only. Building on the bind mount does not work on Docker
# Desktop: virtiofs fails mkdir in ways cargo reports as
#
#   error: failed to create directory `.../build/<pkg>-<hash>`
#   File exists (os error 17)
#
# on a directory that does not exist, and rustc has also been seen to SIGBUS
# there. The ppc build in this repo already works around the same problem the
# same way, so this is the established pattern rather than a new idea.
set -euo pipefail

SRC=/src          # repository, read-only
WORK=/work        # container-local copy we actually build in
OUT=/out          # small writable mount for the resulting binary
SYSSTREE=/sysroot

note() { echo "==> $*"; }

note "copying the source into the container filesystem"
rm -rf "$WORK"
mkdir -p "$WORK"
# Everything the workspace needs, but not the build output.
# Everything the workspace needs, and nothing else. In particular
# ./linux-6.6.151 is a full Linux kernel tree that happens to sit in the repo:
# staging it into the container filled the container's disk and the build died
# with a wall of "tar: Cannot write: No space left on device", which reads like
# a full host disk rather than a too-broad tar.
tar -C "$SRC" -cf - \
    --exclude=./target \
    --exclude=./.git \
    --exclude=./linux-* \
    --exclude=./offload-results \
    --exclude=./image/netbsd/mbr/.cross \
    --exclude=./image/netbsd/mbr/.stage \
    . | tar -C "$WORK" -xf -

# C/C++ compilation: the cc crate adds --target automatically from the Rust
# target, so the sysroot is the only thing it needs.
export CC=clang
export CXX=clang++
export CFLAGS="--sysroot=$SYSSTREE"
export CXXFLAGS="--sysroot=$SYSSTREE"

# Final Rust binary linking: use our wrapper script.
export CARGO_TARGET_X86_64_UNKNOWN_NETBSD_LINKER="$WORK/image/netbsd/linker.sh"
chmod +x "$WORK/image/netbsd/linker.sh"

cd "$WORK"

# ─── edge264 ───────────────────────────────────────────────────────────────────
# Built here rather than shipped prebuilt because it has to match the sysroot.
#
# One library for every x86-64 Mac: the decoder is built three times and picks the
# fastest one the CPU supports when a decoder is created (see edge264.c, which does
# the cpuid test itself):
#
#   baseline   -march=x86-64      SSE2 only          Core 2-era and older 64-bit Macs
#   v2         -march=x86-64-v2   SSE3..SSE4.2       Nehalem (2009) and later
#   v3         -march=x86-64-v3   AVX2/BMI/FMA       Haswell (2013) and later
#
# This used to be a single -march=x86-64-v2 build, which is SIGILL on anything
# before Nehalem - i.e. on every 2006-2008 Mac this appliance is meant to revive.
note "building edge264 (baseline + x86-64-v2 + x86-64-v3, runtime dispatch)"
E264=$WORK/vendor/edge264
# Deliberately outside target/: cargo clean --target removes parts of that tree,
# and an archive that vanishes between "ls" and "link" is a confusing failure.
E264LIB=$WORK/edge264-lib
mkdir -p "$E264LIB"
E264_CFLAGS="--target=x86_64-unknown-netbsd --sysroot=$SYSSTREE \
-std=gnu11 -O3 -flax-vector-conversions -Wno-override-init -pthread -fPIC"
clang $E264_CFLAGS -march=x86-64 -DHAS_X86_64_V2 -DHAS_X86_64_V3 \
    -c "$E264/src/edge264.c" -o "$E264LIB/edge264.o"
clang $E264_CFLAGS -march=x86-64-v2 "-DADD_VARIANT(f)=f##_v2" \
    -c "$E264/src/edge264_headers.c" -o "$E264LIB/edge264_headers_v2.o"
clang $E264_CFLAGS -march=x86-64-v3 "-DADD_VARIANT(f)=f##_v3" \
    -c "$E264/src/edge264_headers.c" -o "$E264LIB/edge264_headers_v3.o"
ar rcs "$E264LIB/libedge264.a" "$E264LIB/edge264.o" "$E264LIB/edge264_headers_v2.o" "$E264LIB/edge264_headers_v3.o"
ls -la "$E264LIB/libedge264.a"

export EDGE264_LIB_DIR="$E264LIB"

# Cargo does not track changes to an external linker wrapper, so clean this
# target: a linker fix must never silently reuse an incompatible executable.
cargo clean --target x86_64-unknown-netbsd 2>/dev/null || true
cargo build --release --target x86_64-unknown-netbsd -p mrs-client --features edge264

BIN=$WORK/target/x86_64-unknown-netbsd/release/mrsd
[ -x "$BIN" ] || { echo "error: no mrsd produced" >&2; exit 1; }

# The throughput probe, so the TCP tuning baked into the image can actually be
# measured on the appliance. Same container, same sysroot, one clang.
# Best-effort: the stream does not depend on it.
if [ -f "$SRC/image/netbsd/mrsperf.c" ]; then
    note "building mrsperf"
    if clang --target=x86_64-unknown-netbsd --sysroot="$SYSSTREE" -O2 \
            "$SRC/image/netbsd/mrsperf.c" -o "$OUT/mrsperf" 2>/dev/null; then
        ls -la "$OUT/mrsperf"
    else
        echo "  (mrsperf did not build; not fatal)"
    fi
fi

note "handing the binary back out"
mkdir -p "$OUT"
cp "$BIN" "$OUT/mrsd"
chmod 755 "$OUT/mrsd"
# The appliance-side tools built alongside it, best-effort.
for tool in mrsbright mrsbench e264check; do
    T=$WORK/target/x86_64-unknown-netbsd/release/$tool
    [ -x "$T" ] && cp "$T" "$OUT/$tool" && chmod 755 "$OUT/$tool"
done
file "$OUT/mrsd" 2>/dev/null || true
ls -la "$OUT/mrsd"
echo "=== BUILD OK ==="
