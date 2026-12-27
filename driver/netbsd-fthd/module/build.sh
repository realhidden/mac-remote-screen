#!/bin/bash
# fthd as a module, to try a change without a new kernel and a reboot. Built on the build machine:
#   driver/netbsd-fthd/module/build.sh [OUTDIR]   -> fthd.kmod and kmod (loads and unloads it)
# On the appliance: ./kmod load ./fthd.kmod; dmesg | tail; ./kmod unload fthd
# Not on a kernel that has the driver built in: the name is taken there.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-/tmp/fthd-module}
. ../../image/netbsd/storm/host.sh
D=$J/fthd-module
mkdir -p "$OUT"
on "mkdir -p $D/in/driver"
rsync -a --delete ./ "$AT$D/in/driver/netbsd-fthd/"
on "set -e; rm -rf $D/out; mkdir $D/out
docker run --rm -v mrs-netbsd-storm:/work -v $D/in:/in:ro -v $D/out:/out netbsd-kernel-build bash -ec '
    . /in/driver/netbsd-fthd/install-tree.sh; SRC=/work/src IN=/in; install_fthd_tree
    M=/work/src/sys/modules/fthd; rm -rf \$M; mkdir \$M
    cp /in/driver/netbsd-fthd/module/Makefile /in/driver/netbsd-fthd/module/fthd.ioconf \$M/
    cd \$M; /work/tools/bin/nbmake-amd64 obj >/dev/null
    /work/tools/bin/nbmake-amd64 clean >/dev/null; /work/tools/bin/nbmake-amd64 dependall
    cp \$(/work/tools/bin/nbmake-amd64 -V .OBJDIR)/fthd.kmod /out/'
docker run --rm -v $D:/j -v /var/lib/docker/volumes/mrs-netbsd-storm/_data/obj/destdir.amd64:/sysroot:ro \
    mrs-netbsd-cross:nightly clang --target=x86_64-unknown-netbsd --sysroot=/sysroot -O2 -fuse-ld=lld \
    -static -o /j/out/kmod /j/in/driver/netbsd-fthd/module/kmod.c"
rsync -a "$AT$D/out/" "$OUT/"
ls -l "$OUT"
