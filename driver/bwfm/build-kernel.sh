#!/bin/bash
# Build a NetBSD/amd64 kernel with the refreshed bwfm(4) PCIe driver, in
# Docker. The source tree and the toolchain live in a Docker volume
# (NETBSD_VOL, default netbsd-build), so only the first run pays for them.
#
#   ./build-kernel.sh
#
# The result is kernel/netbsd-BWFM.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
VOL=${NETBSD_VOL:-netbsd-build}

docker volume inspect "$VOL" >/dev/null 2>&1 || docker volume create "$VOL" >/dev/null
docker build -q -t netbsd-driver-build "$HERE" >/dev/null

# Allocate a TTY only when we have one.
tty_args=
[ -t 0 ] && tty_args=-it

exec docker run --rm $tty_args \
    -v "$VOL:/work" \
    -v "$HERE:/src" \
    -e NETBSD_BRANCH="${NETBSD_BRANCH:-netbsd-11}" \
    -e KERNEL_ABI_DATE="${KERNEL_ABI_DATE:-2026-07-30}" \
    -e CONF="${CONF:-BWFM}" \
    -e JOBS="${JOBS:-$(getconf _NPROCESSORS_ONLN)}" \
    netbsd-driver-build /src/build-kernel-container.sh
