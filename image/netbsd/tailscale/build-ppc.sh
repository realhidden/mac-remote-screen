#!/bin/bash
# tailscaled/tailscale for NetBSD/macppc (ppc/, on Tailscale's Rust library), cross-built on the build machine:
#
#   image/netbsd/tailscale/build-ppc.sh    -> /work/tailscale/tailscaled-ppc in the volume assemble.sh reads
#
# FEATURES=plain-http OUT=dir: for a test server without TLS, the binary goes to dir on storm instead.
set -euo pipefail
cd "$(dirname "$0")"
. ../storm/host.sh
J=$J/tailscale-ppc
OUT=${OUT:-$VOL/tailscale}
on "mkdir -p $J/ppc $J/registry $OUT"
rsync -a --delete --exclude target ppc/ $AT$J/ppc/
on "docker run --rm -i -v $J:/j -v $J/registry:/root/.cargo/registry -v $OUT:/out \
    -v $VOL/obj-macppc/destdir.macppc:/sysroot:ro -v $VOL/tools-macppc/bin:/nbtools:ro \
    -e FEATURES=${FEATURES:-} mrs-netbsd-cross:nightly bash -s" <<'IN'
set -euo pipefail
T=powerpc-unknown-netbsd; U=powerpc_unknown_netbsd
# GNU ld: see build-mrsd-tier3.sh.
printf '#!/bin/bash\nexec /usr/bin/clang --target=%s --sysroot=/sysroot --ld-path=/nbtools/powerpc--netbsd-ld -L/sysroot/usr/lib -L/sysroot/lib "$@"\n' $T > /tmp/l
chmod +x /tmp/l
export CARGO_TARGET_POWERPC_UNKNOWN_NETBSD_LINKER=/tmp/l CC_$U=clang CFLAGS_$U=--sysroot=/sysroot
cd /j/ppc
CARGO_TARGET_DIR=/j/target cargo +nightly build --locked --release -Zbuild-std=std,panic_abort --target $T --features "$FEATURES" 2>&1 | tail -30
install -m 755 /j/target/$T/release/mrs-tailscale /out/tailscaled-ppc
ls -l /out/tailscaled-ppc
IN
