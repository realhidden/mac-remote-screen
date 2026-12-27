#!/bin/bash
# (Re)create the build containers on the build machine if any is missing (a docker image prune
# removes them; the mrs-netbsd-storm volume with the trees survives). Run on storm with the
# synced repo as $1; build.sh does that before every build.
#
#   netbsd-kernel-build        Dockerfile.kernel  kernels, worlds, efiboot
#   mrs-image-build            Dockerfile.image   + hfsutils/hfsprogs: image assembly
#   mrs-netbsd-cross(:nightly) Dockerfile.cross   mrsd (amd64 stable, i386/PowerPC nightly -Zbuild-std)
set -euo pipefail
R=${1:?repo dir}
has() { docker image inspect "$1" >/dev/null 2>&1; }
mk() { echo "==> docker build $1"; docker build -q -t "$1" -f "$2" "$(dirname "$2")" >/dev/null; }
has netbsd-kernel-build || mk netbsd-kernel-build "$R/image/netbsd/storm/Dockerfile.kernel"
has mrs-image-build || mk mrs-image-build "$R/image/netbsd/storm/Dockerfile.image"
has mrs-netbsd-cross || mk mrs-netbsd-cross "$R/image/netbsd/Dockerfile.cross"
has mrs-netbsd-cross:nightly || docker tag mrs-netbsd-cross mrs-netbsd-cross:nightly
