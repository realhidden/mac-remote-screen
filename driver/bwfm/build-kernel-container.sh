#!/bin/bash
# Runs INSIDE the build container (see Dockerfile).
# Invoked by build-kernel.sh; not meant to be run directly on the host.
#
# Fetch a NetBSD tree, drop the refreshed bwfm PCIe driver over the in-tree
# 2018 sync, and build a kernel that has it.
#
# Why overwriting and not a new device: `bwfm* at pci?` is already in amd64
# GENERIC, so the stock kernel claims the chip with the old code.  A separate
# bwfm_pci module could not be modload'ed over a built-in driver, and there is
# no if_bwfm_pci module in sys/modules to begin with.  The driver ships as a
# kernel refresh.
set -euo pipefail

SRC=${SRC:-/work/src}
OBJ=${OBJ:-/work/obj}
TOOLS=${TOOLS:-/work/tools}
REPO=/src
CONF=${CONF:-BWFM}

# Build from a tree no newer than this, to match a NetBSD 11.0 userland.
KERNEL_ABI_DATE=${KERNEL_ABI_DATE:-2026-07-30}
BRANCH=${NETBSD_BRANCH:-netbsd-11}

JOBS=${JOBS:-$(nproc)}
DEST=$REPO/kernel

say() { echo "==> $*"; }
die() { echo "error: $*" >&2; exit 1; }

# ─── 1. source tree ───────────────────────────────────────────────────────────
if [ ! -d "$SRC/sys/dev/pci" ]; then
    say "fetching $BRANCH history since 2026-06-01 (a few minutes)"
    rm -rf "$SRC"
    git clone --filter=blob:none --shallow-since=2026-06-01 \
        --branch "$BRANCH" https://github.com/NetBSD/src.git "$SRC"
fi
[ -d "$SRC/sys/dev/pci" ] || die "no NetBSD source tree at $SRC"

PIN=$(git -C "$SRC" rev-list -1 --before="$KERNEL_ABI_DATE" "$BRANCH" 2>/dev/null || true)
if [ -n "$PIN" ]; then
    say "pinning to $PIN ($(git -C "$SRC" log -1 --format=%ad --date=short "$PIN"))"
    git -C "$SRC" checkout -q "$PIN"
else
    say "no commit resolved before $KERNEL_ABI_DATE; using branch HEAD"
fi

# ─── 2. install the refreshed driver over the in-tree sync ───────────────────
say "overwriting sys/dev/pci/if_bwfm_pci.{c,h} with the refreshed driver"
. "$REPO/install-tree.sh"
SRC=$SRC install_bwfm_tree

# files.pci and GENERIC already declare and select bwfm at pci (line 828 of
# GENERIC), so no conf surgery is needed - but the kernel conf must not be
# GENERIC itself, or a plural build rebuilds every conf and picks GENERIC.
CONFFILE="$SRC/sys/arch/amd64/conf/$CONF"
cp "$SRC/sys/arch/amd64/conf/GENERIC" "$CONFFILE"
printf '# bwfm(4) PCIe refresh (BCM43602)\n' >> "$CONFFILE"

# Clean kernel objdir: an incremental build is a known way to get a stale
# kernel without the new driver.
rm -rf "$OBJ/sys/arch/amd64/compile/$CONF"

# ─── 3. toolchain ─────────────────────────────────────────────────────────────
if ! ls -d "$TOOLS"/tooldir.*/bin/nbmake >/dev/null 2>&1; then
    say "building the amd64 toolchain (long: this is the one-time cost)"
    ( cd "$SRC" && ./build.sh -m amd64 -O "$TOOLS" tools )
else
    say "reusing the cached toolchain in $TOOLS"
fi

# ─── 4. build the kernel ──────────────────────────────────────────────────────
# -u matters: build.sh's default operation is "cleandir" and there is no -k;
# -u sets MKUPDATE=yes and skips it.
say "building the $CONF kernel"
( cd "$SRC" && ./build.sh -m amd64 -T "$TOOLS" -O "$OBJ" -u -j "$JOBS" \
    kernel=$CONF )

# ─── 5. collect ───────────────────────────────────────────────────────────────
KERNEL="$OBJ/sys/arch/amd64/compile/$CONF/netbsd"
[ -f "$KERNEL" ] || die "no kernel produced at $KERNEL"

mkdir -p "$DEST"
cp "$KERNEL" "$DEST/netbsd-$CONF"
( cd "$DEST" && sha256sum "netbsd-$CONF" > "netbsd-$CONF.sha256" )
say "staged $DEST/netbsd-$CONF ($(stat -c%s "$KERNEL") bytes)"
