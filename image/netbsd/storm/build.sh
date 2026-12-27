#!/bin/bash
# Build the appliance image on the build machine (host.sh) and bring it back.
#
#   ./build.sh                 # cross-build mrsd, assemble, fetch the image
#   KERNEL=/path/on/storm ./build.sh
#   MRS_SERVER=10.0.2.2:4931 MRS_SERIAL=1 ./build.sh      # QEMU test flavour
#
# Nothing NetBSD is built on this machine.
set -euo pipefail
cd "$(dirname "$0")/../../.."
. image/netbsd/storm/host.sh
ARCH=${ARCH:-amd64}     # amd64 | i386 | macppc
case "$ARCH" in
    amd64) SYSROOT=$VOL/obj/destdir.amd64;      MRSD_CMD="mrs-netbsd-cross bash /src/image/netbsd/build-mrsd.sh";                                   IMGNAME=mrs-netbsd.img ;;
    i386)  SYSROOT=$VOL/obj-i386/destdir.i386;  MRSD_CMD="-e TARGET=i686-unknown-netbsd -v $J/cargo:/cargo -e CARGO_TARGET_DIR=/cargo/target -v $J/cargo/registry:/root/.cargo/registry mrs-netbsd-cross:nightly bash /src/image/netbsd/build-mrsd-tier3.sh"; IMGNAME=mrs-netbsd-i386.img ;;
    macppc) SYSROOT=$VOL/obj-macppc/destdir.macppc; MRSD_CMD="-e TARGET=powerpc-unknown-netbsd -v $J/cargo:/cargo -e CARGO_TARGET_DIR=/cargo/target -v $J/cargo/registry:/root/.cargo/registry -v $VOL/tools-macppc/bin:/nbtools:ro -v $J/ffmpeg-ppc:/ffmpeg mrs-netbsd-cross:nightly bash /src/image/netbsd/build-mrsd-tier3.sh"; IMGNAME=mrs-netbsd-macppc.img ;;
    *) echo "unsupported ARCH $ARCH" >&2; exit 1 ;;
esac
KOUT=${KOUT:-kout}      # the folder of the kernels, plus -i386 and -macppc
KERNEL=${KERNEL:-$J/$KOUT$( [ "$ARCH" = amd64 ] || echo "-$ARCH" )/netbsd-MRS.stripped}
STEPS=${STEPS:-mrsd,image,fetch}
# Optional machine-specific settings, kept out of git.
[ "${MRS_RELEASE:-0}" != 1 ] && [ -f image/netbsd/storm/wifi.conf ] && . image/netbsd/storm/wifi.conf   # MRS_WIFI_SSID / MRS_WIFI_PSK
OUTDIR=${OUTDIR:-image/netbsd/storm/out}
# Build stamp, "date time commit", a + for uncommitted changes. Sorts by date.
MRS_BUILD=${MRS_BUILD:-"$(date '+%Y-%m-%d %H:%M') $(git rev-parse --short HEAD 2>/dev/null)$([ -z "$(git status --porcelain 2>/dev/null)" ] || echo +)"}

say() { echo "==> $*"; }
has() { case ",$STEPS," in *",$1,"*) return 0;; esac; return 1; }

say "sync sources to $HOST:$J/src"
on "mkdir -p $J/src $J/out $J/logs $J/kernel $J/image"
rsync -az --delete --exclude target --exclude .git --exclude 'linux-*' --exclude '*.img' \
    --exclude 'server/.build' --exclude 'image/netbsd/storm/out' --exclude '*.iso' \
    --exclude wlc_decompiled.c --exclude ucode42_bf.txt --exclude 'image/netbsd/mbr/.cross' --exclude 'image/netbsd/mbr/.stage' ./ "$AT$J/src/"
on "bash $J/src/image/netbsd/storm/images.sh $J/src"

if has mrsd; then
    say "cross-build mrsd (container mrs-netbsd-cross, sysroot = the source-built destdir)"
    on "cd $J && docker run --rm -v $J/src:/src:ro -v $J/out:/out -v $SYSROOT:/sysroot:ro \
        $MRSD_CMD > logs/mrsd.log 2>&1 || { tail -40 logs/mrsd.log; exit 1; }; tail -2 logs/mrsd.log"
fi

if has image; then
    # sshd is opt-in (MRS_SSHD=1): without it the appliance has NO remote
    # access at all (pubkey-only, no password fallback) - a build without
    # it is almost always a mistake, so say so loudly. Cost a flash cycle
    # on 2026-10-20.
    [ "${MRS_SSHD:-0}" = 1 ] || say "WARNING: MRS_SSHD not set - the image will have NO sshd"
    say "assemble the image"
    # macppc: the USB-root kernel (kernel/build.sh CONF=MRSUSB ROOT_ON=sd0a) rides along for imac-setup.sh.
    USBK=$J/$KOUT-macppc/netbsd-MRSUSB.stripped
    on "set -o pipefail || exit 1; cp '$KERNEL' $J/kernel/netbsd && rm -f $J/kernel/netbsd-usbroot && \
        { [ $ARCH != macppc ] || [ ! -f $USBK ] || cp $USBK $J/kernel/netbsd-usbroot; } && \
        cp -r $J/out $J/src/out 2>/dev/null; cd $J && docker run --rm \
        -v mrs-netbsd-storm:/work -v $J/src:/in:ro -v $J/image:/out \
        -e MRS_BUILD='$MRS_BUILD' -e MRS_RELEASE=${MRS_RELEASE:-0} -e MRS_SSHD=${MRS_SSHD:-0} -e MRS_SERVER='${MRS_SERVER:-}' -e MRS_IP='${MRS_IP:-}' \
        -e MRS_DEBUG_BOOT=${MRS_DEBUG_BOOT:-0} -e MRS_SELFTEST=${MRS_SELFTEST:-0} -e MRS_ESP_KERNEL=${MRS_ESP_KERNEL:-0} -e MRS_TAILSCALE=${MRS_TAILSCALE:-1} -e MRS_TS_AUTHKEY=${MRS_TS_AUTHKEY:-} -e ARCH=$ARCH -e KERNEL_GZ=${KERNEL_GZ:-0} -e MRS_WIFI_SSID='${MRS_WIFI_SSID:-}' -e MRS_WIFI_PSK='${MRS_WIFI_PSK:-}' -e MRS_MASK='${MRS_MASK:-255.255.255.0}' -e MRS_SERIAL=${MRS_SERIAL:-0} \
        -e KERNEL=/kernel/netbsd \
        -v $J/kernel:/kernel:ro \
        mrs-image-build bash /in/image/netbsd/storm/assemble.sh 2>&1 | tee logs/assemble.log | tail -${TAIL:-40}"
fi

if has apm; then
    [ "$ARCH" = macppc ] && { echo "apm: x86 only (the macppc image is Apple-partitioned already)" >&2; exit 1; }
    # APM_I386=1 (amd64 only): the i386 image (built before with ARCH=i386) rides along as a second
    # root plus netbsd32.gz; the loader picks it on a CPU without long mode. -> mrs-netbsd-x86-apm.img
    APMOUT=${IMGNAME%.img}-apm.img; X86=
    if [ "${APM_I386:-0}" = 1 ]; then
        [ "$ARCH" = amd64 ] || { echo "APM_I386=1 goes with ARCH=amd64" >&2; exit 1; }
        K32=${KERNEL32:-$J/$KOUT-i386/netbsd-MRS.stripped}
        X86="-v $K32:/kernel32:ro -e KERNEL32=/kernel32 -e IMG32=/out/mrs-netbsd-i386.img"
        APMOUT=mrs-netbsd-x86-apm.img
    fi
    say "Apple-partition-map stick (HFS+ boot volume), loader ${APM_LOADER:-fat}${X86:+, with the i386 system}"
    on "cd $J && docker run --rm --privileged -v /dev:/dev \
        -v mrs-netbsd-storm:/work -v $J/src:/in:ro -v $J/image:/out -v $J/kernel:/kernel:ro $X86 \
        -e MRS_SSHD=${MRS_SSHD:-0} -e MRS_RELEASE=${MRS_RELEASE:-0} -e LOADER=${APM_LOADER:-fat} -e MRS_DEBUG_BOOT=${MRS_DEBUG_BOOT:-0} -e IMG=/out/$IMGNAME -e OUT=/out/$APMOUT \
        mrs-image-build bash /in/image/netbsd/storm/apm-stick.sh"
    IMGNAME=$APMOUT
fi

if has fetch; then
    say "fetch the image"
    mkdir -p "$OUTDIR"
    rsync -az --progress "$AT$J/image/$IMGNAME" "$OUTDIR/$IMGNAME"
    ls -la "$OUTDIR/$IMGNAME"
fi
