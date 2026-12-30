#!/bin/bash
# The stick for everybody: no WiFi, no keys, no firmware that is not ours to hand out. The Mac app
# has it inside and adds those for its owner; dd or Etcher write it too.
#   ./release.sh      -> out/release/MacRemoteScreen-stick.img.xz and .img.size
set -euo pipefail
cd "$(dirname "$0")"
export MRS_RELEASE=1 MRS_SSHD=1 OUTDIR=image/netbsd/storm/out/release
export MRS_BUILD=${MRS_BUILD:-"$(date '+%Y-%m-%d %H:%M') $(git rev-parse --short HEAD 2>/dev/null || echo release)"}
unset MRS_WIFI_SSID MRS_WIFI_PSK MRS_TS_AUTHKEY MRS_SERVER MRS_IP
O=out/release
mkdir -p $O
ARCH=macppc STEPS=mrsd,image,fetch ./build.sh
./build-x86.sh
# For Macs started over the network: loader, kernels and roots.
( cd ../../..; . image/netbsd/storm/host.sh
  rsync -az "$AT$J/image/netboot.efi" "$AT$J/image/netbsd.xz" "$AT$J/image/netbsd32.xz" "$AT$J/image/netroot.xz" "$AT$J/image/netroot32.xz" \
    "$AT$J/image/ofwboot.xcf" "$AT$J/image/netbsd-g3.gz" image/netbsd/storm/$O/ )
python3 merge-multi.py $O/mrs-netbsd-macppc.img $O/mrs-netbsd-x86-apm.img $O/MacRemoteScreen-stick.img
python3 release-check.py $O/MacRemoteScreen-stick.img
stat -f %z $O/MacRemoteScreen-stick.img 2>/dev/null >$O/MacRemoteScreen-stick.img.size || stat -c %s $O/MacRemoteScreen-stick.img >$O/MacRemoteScreen-stick.img.size
# macOS's own decoder, which the app uses, takes xz in blocks too.
xz -T0 -9 -k -f $O/MacRemoteScreen-stick.img
ls -la $O
