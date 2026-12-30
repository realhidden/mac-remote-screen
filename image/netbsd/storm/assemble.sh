#!/bin/bash
# Assemble the appliance disk image from the NetBSD build tree. Runs inside the
# `netbsd-kernel-build` container on the build machine:
#
#   /work   docker volume mrs-netbsd-storm: src tree, toolchain, destdir
#   /in     this repository (read-only), plus $KERNEL and $MRSD staged by build.sh
#   /out    where the image goes
#
# No sysinst, no QEMU, no root needed: the root filesystem is built with
# nbmakefs from an explicit manifest. Anything not named here is not in the
# image - there is no postfix, cron, man pages, compiler or rc.d to remove,
# because nothing adds them.
#
# Layout (MBR, UEFI-bootable, dd-able to any stick):
#   p1  FAT16 ESP, active: /EFI/BOOT/BOOT{X64,IA32}.EFI, /EFI/NetBSD/boot.cfg
#   p2  0xA9 NetBSD: FFSv2 root with a disklabel 'a'
set -euo pipefail

ARCH=${ARCH:-amd64}     # amd64 | i386
case "$ARCH" in
    amd64) T=/work/tools/bin;        DEST=/work/obj/destdir.amd64;    MACHINE_ARCH=x86_64; FDISK=$T/x86_64--netbsd-fdisk;  EFIS="bootx64 bootia32"; IMGNAME=mrs-netbsd.img;  MRSD_DEFAULT=/in/out/mrsd ;;
    i386)  T=/work/tools-i386/bin;   DEST=/work/obj-i386/destdir.i386; MACHINE_ARCH=i386;   FDISK=$T/i486--netbsdelf-fdisk; EFIS="bootia32";         IMGNAME=mrs-netbsd-i386.img; MRSD_DEFAULT=/in/out/mrsd-i386 ;;
    macppc) T=/work/tools-macppc/bin; DEST=/work/obj-macppc/destdir.macppc; MACHINE_ARCH=powerpc; FDISK=;                           EFIS="";                 IMGNAME=mrs-netbsd-macppc.img; MRSD_DEFAULT=/in/out/mrsd-macppc ;;
    *) echo "unsupported ARCH $ARCH" >&2; exit 1 ;;
esac
# Byte order of the target: the filesystem, password database and disklabel are
# written in it.
ENDIAN=le; PWDB_ENDIAN=-L
[ "$ARCH" = macppc ] && { ENDIAN=be; PWDB_ENDIAN=-B; }
SRC=/work/src
IN=/in
OUT=/out
KERNEL=${KERNEL:-/in/kernel/netbsd}
MRSD=${MRSD:-$MRSD_DEFAULT}
IMG=$OUT/$IMGNAME
MRS_SSHD=${MRS_SSHD:-0}
# MRS_RELEASE=1: an image for everybody. No WiFi, no keys, and none of the firmware we may not
# hand out (driver/firmware/README.md); the Mac app adds them when it writes the stick.
MRS_RELEASE=${MRS_RELEASE:-0}
[ "$MRS_RELEASE" = 1 ] && [ -n "${MRS_WIFI_SSID:-}${MRS_WIFI_PSK:-}${MRS_TS_AUTHKEY:-}${MRS_SERVER:-}" ] &&
    { echo "error: MRS_RELEASE=1 with settings of this place" >&2; exit 1; }
MRS_SERVER=${MRS_SERVER:-}
MRS_IP=${MRS_IP:-}
MRS_MASK=${MRS_MASK:-255.255.255.0}
MRS_SERIAL=${MRS_SERIAL:-0}
ROOT_MB=${ROOT_MB:-0}      # 0 = size to content + slack
ESP_MB=${ESP_MB:-24}

note() { echo "==> $*"; }
die() { echo "error: $*" >&2; exit 1; }

[ -x "$T/nbmakefs" ] || die "no toolchain at $T"
[ -f "$KERNEL" ] || die "no kernel at $KERNEL"
[ -f "$MRSD" ] || die "no mrsd at $MRSD"

W=$(mktemp -d /tmp/mrs-assemble.XXXXXX)
trap 'rm -rf "$W"' EXIT
R=$W/root
SPEC=$W/spec
mkdir -p "$R" "$OUT"
: >"$SPEC"

# ---- manifest helpers ---------------------------------------------------------
spec() {
    if [ "$1" = . ]; then
        echo ". type=$2 uname=root gname=wheel mode=$3" >>"$SPEC"
    else
        echo "./${1#/} type=$2 uname=root gname=wheel mode=$3 ${4:-}" >>"$SPEC"
    fi
}

dir() {
    mkdir -p "$R/$1"
    spec "$1" dir "${2:-0755}"
}

# inst <file on this host> <path in image> [mode]
inst() {
    mkdir -p "$R/$(dirname "$2")"
    cp -L "$1" "$R/$2"
    spec "$2" file "${3:-0755}"
}

link() { # link <target> <path in image>
    mkdir -p "$R/$(dirname "$2")"
    echo "./${2#/} type=link uname=root gname=wheel mode=0777 link=$1" >>"$SPEC"
}

# ---- directory skeleton -------------------------------------------------------
note "skeleton"
spec . dir 0755
for d in bin sbin lib libexec dev etc rescue root tmp usr usr/bin usr/sbin usr/local usr/local/bin \
         var var/run var/log var/db var/tmp var/db/dhcpcd mnt libdata libdata/firmware; do
    dir "$d"
done
chmod 1777 "$R/tmp" "$R/var/tmp"; sed -i 's|^\./tmp type=dir .* mode=0755|./tmp type=dir uname=root gname=wheel mode=1777|; s|^\./var/tmp type=dir .* mode=0755|./var/tmp type=dir uname=root gname=wheel mode=1777|' "$SPEC"
link ../lib usr/lib
link ../libexec usr/libexec   # some base binaries name /usr/libexec/ld.elf_so

# Keep the maintenance-host tool retrievable over SSH even on hosts that
# cannot mount classic HFS. No Python interpreter is needed on the appliance.
INSTALLER=$IN/image/netbsd/storm/install_disk.py
inst "$INSTALLER" usr/local/install_disk.py 0644
# Build the native tool with the same cross tools and destdir as the image.
case "$ARCH" in
    amd64) cc=x86_64--netbsd-gcc ;;
    i386) cc=i486--netbsdelf-gcc ;;
    macppc) cc=powerpc--netbsd-gcc ;;
esac
"$T/$cc" --sysroot="$DEST" -Os -Wall -Wextra -s -o "$W/mrs-install" \
    "$IN/image/netbsd/storm/mrs-install.c" -lz
inst "$W/mrs-install" usr/local/bin/mrs-install

# Logo and name on a Mac's Option screen, for the FAT volume in $1: "usb" or "disk".
BP=$IN/image/netbsd/storm/bootpicker
bootpicker() {
    cp "$BP/$2/VolumeIcon.icns" "$1/.VolumeIcon.icns"
    cp "$BP/$2/disk_label" "$1/EFI/BOOT/.disk_label"
    cp "$BP/$2/disk_label_2x" "$1/EFI/BOOT/.disk_label_2x"
}

# What mrs-install puts on an MBR disk next to the root: the EFI volume of the MBR image below,
# without install_disk.py. An Apple-map stick has no FAT volume to copy it from.
if [ "$ARCH" != macppc ]; then
    FLAVOR=silent; [ "${MRS_DEBUG_BOOT:-0}" = 1 ] && FLAVOR=verbose
    mkdir -p "$W/mbresp/EFI/BOOT"
    for e in $EFIS; do
        [ -f "/work/efi-mrs/$FLAVOR/$e.efi" ] || die "no patched $e (run efiboot/build.sh)"
        cp "/work/efi-mrs/$FLAVOR/$e.efi" "$W/mbresp/EFI/BOOT/$(echo "$e" | tr a-z A-Z).EFI"
    done
    bootpicker "$W/mbresp" disk
    "$T/nbmakefs" -t msdos -o volume_label=MRSBOOT,fat_type=16 -s "${ESP_MB}m" "$W/mrs-efi" "$W/mbresp"
    gzip -9n "$W/mrs-efi"
    dir usr/local/share
    inst "$W/mrs-efi.gz" usr/local/share/mrs-efi.gz 0644
    # mrs-install swaps the stick's for the drive's in the copied boot volume.
    dir usr/local/share/bootpicker
    for k in usb disk; do
        dir usr/local/share/bootpicker/$k
        for f in VolumeIcon.icns disk_label disk_label_2x; do
            inst "$BP/$k/$f" usr/local/share/bootpicker/$k/$f 0644
        done
    done
fi

# ---- static multi-tool ("rescue"): the busybox of NetBSD ----------------------
note "rescue multi-tool"
inst "$DEST/rescue/sh" rescue/rescue 0755
for n in $(ls "$DEST/rescue"); do
    [ "$n" = init.bak ] && continue
    link rescue rescue/$n
    link ../rescue/rescue bin/$n
    link ../rescue/rescue sbin/$n
done

# ---- dynamic binaries we actually need ----------------------------------------
note "dynamic binaries"
BINS=(
    sbin/dhcpcd usr/sbin/wpa_supplicant usr/sbin/wpa_cli usr/sbin/mdnsd usr/bin/dns-sd
    usr/sbin/envstat usr/sbin/pcictl usr/sbin/usbdevs usr/sbin/powerd usr/bin/pkill usr/sbin/ntpdate
    # suspend/resume one device at a time, detach and rescan (S3 bring-up)
    sbin/drvctl
    # the rescue crunch set stops short of these (head/tail/sed/od/touch/cmp/
    # uname/wc/awk are not in rescue.conf) and they are the first thing any
    # debugging session on the box misses
    usr/bin/head usr/bin/tail usr/bin/sed usr/bin/touch usr/bin/cmp
    usr/bin/uname usr/bin/wc usr/bin/od usr/bin/awk
)
[ "$MRS_SSHD" = 1 ] && BINS+=(usr/sbin/sshd usr/bin/ssh-keygen)
for b in "${BINS[@]}"; do
    [ -f "$DEST/$b" ] || { echo "  (skip: $b not built)"; continue; }
    inst "$DEST/$b" "$b"
done
if [ "$MRS_SSHD" = 1 ]; then
    # OpenSSH splits sshd into helpers that live in /usr/libexec (a link to /libexec here).
    for h in sshd-session sshd-auth; do inst "$DEST/usr/libexec/$h" libexec/$h; done
    dir etc/ssh; dir var/chroot; dir var/chroot/sshd
    cat >"$R/etc/ssh/sshd_config" <<'SSHD'
PermitRootLogin prohibit-password
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
PubkeyAuthentication yes
AuthorizedKeysFile .ssh/authorized_keys
SSHD
    spec etc/ssh/sshd_config file 0644
fi
inst "$MRSD" usr/local/bin/mrsd
# Tailscale (~27 MB, static Go binary; on PowerPC, where there is no Go, our own of 7 MB on Tailscale's Rust library).
# MRS_TAILSCALE=0 leaves it out; image/netbsd/tailscale/build.sh and build-ppc.sh put them in the work volume.
# One binary: `tailscale` is a symlink to tailscaled.
MRS_TAILSCALE=${MRS_TAILSCALE:-1}
if [ "$MRS_TAILSCALE" = 1 ]; then
    case "$ARCH" in amd64) TSA=amd64;; i386) TSA=386;; macppc) TSA=ppc;; esac
    if [ -f "/work/tailscale/tailscaled-$TSA" ]; then
        inst "/work/tailscale/tailscaled-$TSA" usr/local/bin/tailscaled 0755
        link tailscaled usr/local/bin/tailscale
        echo "  tailscale: $TSA binary installed"
    else
        echo "ERROR: no tailscaled for $ARCH: run image/netbsd/tailscale/build.sh (PowerPC: build-ppc.sh), or set MRS_TAILSCALE=0" >&2
        exit 1
    fi
fi
# Helper tools are per architecture: out/<tool> for amd64, out/<tool>-<arch> for the tier-3 builds.
for t in mrsbright; do
    src=$IN/out/$t; [ "$ARCH" = amd64 ] || src=$IN/out/$t-$ARCH
    [ -f "$src" ] && inst "$src" usr/local/bin/$t
done
inst "$DEST/libexec/ld.elf_so" libexec/ld.elf_so
# dhcpcd runs its hooks through sh.
inst "$DEST/libexec/dhcpcd-run-hooks" libexec/dhcpcd-run-hooks
dir libexec/dhcpcd-hooks
for h in 01-test 20-resolv.conf 30-hostname; do inst "$DEST/libexec/dhcpcd-hooks/$h" libexec/dhcpcd-hooks/$h 0644; done

# ---- shared libraries: the closure of everything above -----------------------
note "library closure"
needed() { readelf -d "$1" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'; }
find_lib() { for d in "$DEST/lib" "$DEST/usr/lib" "$DEST/usr/lib/private"; do [ -e "$d/$1" ] && { echo "$d/$1"; return 0; }; done; return 0; }
declare -A seen
queue=()
for f in "$R"/usr/local/bin/mrsd "$R"/usr/local/bin/mrs-install "$R"/sbin/dhcpcd "$R"/usr/sbin/* "$R"/usr/bin/* "$R"/libexec/sshd-*; do
    [ -f "$f" ] && queue+=("$f")
done
while [ ${#queue[@]} -gt 0 ]; do
    f=${queue[0]}; queue=("${queue[@]:1}")
    for so in $(needed "$f"); do
        [ -n "${seen[$so]:-}" ] && continue
        seen[$so]=1
        p=$(find_lib "$so")
        [ -n "$p" ] || { echo "  WARNING: $so (needed by ${f#$R}) not found"; continue; }
        inst "$p" "lib/$so" 0755
        queue+=("$R/lib/$so")
    done
done
echo "  libraries: ${!seen[*]}"

# ---- /etc ---------------------------------------------------------------------
note "etc"
for f in rc fstab ttys shells hosts boot.cfg dhcpcd.exit-hook dhcpcd.conf; do
    inst "$IN/image/netbsd/storm/rootfs/etc/$f" etc/$f $([ "$f" = rc ] && echo 0755 || echo 0644)
done
inst "$IN/image/netbsd/storm/rootfs/etc/boot.cfg" boot.cfg 0644
# The lid: powerd runs this, mrsd reads what it writes (client/src/lid.rs).
dir etc/powerd; dir etc/powerd/scripts
inst "$IN/image/netbsd/storm/rootfs/etc/powerd/scripts/lid_switch" etc/powerd/scripts/lid_switch 0755
inst "$IN/image/netbsd/storm/rootfs/etc/powerd/scripts/power_button" etc/powerd/scripts/power_button 0755
# S3 with the USB network adapter re-attached after wake (sh /etc/mrs-sleep)
inst "$IN/image/netbsd/storm/rootfs/etc/mrs-sleep" etc/mrs-sleep 0755
for f in group master.passwd protocols services netconfig; do
    inst "$SRC/etc/$f" etc/$f 0644
done
chmod 600 "$R/etc/master.passwd"
# -d is a root directory: the databases land in $R/etc.
"$T/nbpwd_mkdb" $PWDB_ENDIAN -p -d "$R" "$R/etc/master.passwd"
for f in passwd pwd.db spwd.db; do
    [ -f "$R/etc/$f" ] && spec etc/$f file 0644
done
sed -i 's|^\./etc/master.passwd type=file .* mode=0644|./etc/master.passwd type=file uname=root gname=wheel mode=0600|' "$SPEC"
# Appliance settings.
{
    [ -n "$MRS_SERVER" ] && echo "server=$MRS_SERVER"
    [ -n "$MRS_IP" ] && { echo "ip=$MRS_IP"; echo "mask=$MRS_MASK"; }
    [ "$MRS_SSHD" = 1 ] && echo "sshd=1"
    [ "${MRS_SELFTEST:-0}" = 1 ] && echo "selftest=1"
    [ -n "${MRS_TS_AUTHKEY:-}" ] && echo "tailscale_authkey=$MRS_TS_AUTHKEY"
    [ "$MRS_SERIAL" = 1 ] && echo "debug_tty=/dev/dty00"   # dial-out node: opening it does not wait for carrier
    true
} >"$R/etc/mrs.conf"
spec etc/mrs.conf file $([ -n "${MRS_TS_AUTHKEY:-}" ] && echo 0600 || echo 0644)   # an auth key is a secret
echo "  mrs.conf: $(tr '\n' ' ' <"$R/etc/mrs.conf")"
# The build's stamp: shown on the standby screen, and what an update compares (ui/update.rs).
echo "${MRS_BUILD:-$(date '+%Y-%m-%d %H:%M')}" >"$R/etc/mrs-version"
spec etc/mrs-version file 0644
# Built-in WiFi network (optional); more can be added on the standby screen.
if [ -n "${MRS_WIFI_SSID:-}" ]; then
    {
        echo "ctrl_interface=/var/run/wpa_supplicant"
        echo "update_config=1"
        echo "network={"
        echo "    ssid=\"$MRS_WIFI_SSID\""
        if [ -n "${MRS_WIFI_PSK:-}" ]; then echo "    psk=\"$MRS_WIFI_PSK\""; else echo "    key_mgmt=NONE"; fi
        echo "}"
    } >"$R/etc/wpa_supplicant.conf"
    spec etc/wpa_supplicant.conf file 0600
fi
if [ "$MRS_SSHD" = 1 ] && [ "$MRS_RELEASE" != 1 ] && [ -f "$IN/image/netbsd/storm/ssh_authorized_keys" ]; then
    dir root/.ssh 0700
    inst "$IN/image/netbsd/storm/ssh_authorized_keys" root/.ssh/authorized_keys 0600
fi

# Entropy seed for efiboot's `rndseed`. One per image build, not per machine: good
# enough to get the kernel's entropy pool going on CPUs without RDRAND, not a
# secret.
head -c 64 /dev/urandom >"$R/etc/entropy-seed"
spec etc/entropy-seed file 0600

# ---- WiFi firmware ------------------------------------------------------------
if [ -d "$IN/driver/firmware/bwn" ] && [ "$MRS_RELEASE" != 1 ]; then
    note "bwn firmware"
    dir libdata/firmware/bwn
    dir libdata/firmware/bwn/v4
    for f in "$IN"/driver/firmware/bwn/v4/*; do
        inst "$f" libdata/firmware/bwn/v4/$(basename "$f") 0644
    done
fi
if [ -d "$IN/driver/firmware/bwfm" ]; then
    note "bwfm firmware (BCM43602)"
    dir libdata/firmware/if_bwfm
    for f in "$IN"/driver/firmware/bwfm/brcmfmac*; do
        inst "$f" libdata/firmware/if_bwfm/$(basename "$f") 0644
    done
fi
if [ -d "$IN/driver/firmware/bwi" ] && [ "$MRS_RELEASE" != 1 ]; then
    note "bwi firmware (AirPort Extreme BCM4306, iBook G4)"
    dir libdata/firmware/bwi
    dir libdata/firmware/bwi/v3
    for f in "$IN"/driver/firmware/bwi/v3/*.fw; do
        inst "$f" libdata/firmware/bwi/v3/$(basename "$f") 0644
    done
    # The Broadcom licence travels with the blobs it covers.
    inst "$IN/driver/firmware/bwi/LICENCE.broadcom_bcm43xx" libdata/firmware/bwi/LICENCE 0644
fi

# ---- camera firmware ----------------------------------------------------------
# Apple's, so not in the repo; driver/firmware/fthd/fetch.sh gets it. Only amd64 has the driver.
if [ "$ARCH" = amd64 ] && [ "$MRS_RELEASE" != 1 ]; then
    if [ -f "$IN/driver/firmware/fthd/firmware.bin" ]; then
        note "FaceTime HD camera firmware"
        dir libdata/firmware/fthd
        for f in "$IN"/driver/firmware/fthd/firmware.bin "$IN"/driver/firmware/fthd/*.dat; do
            inst "$f" libdata/firmware/fthd/$(basename "$f") 0644
        done
    else
        echo "  WARNING: no FaceTime HD firmware (run driver/firmware/fthd/fetch.sh); PCIe cameras will not work"
    fi
fi

# ---- kernel and bootloader ----------------------------------------------------
note "kernel"
KERNEL_GZ=${KERNEL_GZ:-0}
MRS_ESP_KERNEL=${MRS_ESP_KERNEL:-0}   # kernel on the ESP only (proves efifs reads the boot volume)
if [ "$MRS_ESP_KERNEL" = 1 ]; then
    gzip -9 -c "$KERNEL" >"$W/netbsd.gz"
    KNAME=netbsd.gz
    mkdir -p "$R"; : # not installed into the root filesystem
elif [ "$KERNEL_GZ" = 1 ]; then
    # efiboot gunzips it: a third of the bytes to read off the stick.
    gzip -9 -c "$KERNEL" >"$W/netbsd.gz"
    inst "$W/netbsd.gz" netbsd.gz 0755
    KNAME=netbsd.gz
else
    inst "$KERNEL" netbsd 0755
    KNAME=netbsd
fi
echo "  kernel: $(( $(stat -c %s "$W/netbsd.gz" 2>/dev/null || stat -c %s "$R/$KNAME") / 1024 )) KiB ($KNAME)"
# Open Firmware's second-stage loader lives in the root filesystem (PowerPC has no ESP).
[ "$ARCH" = macppc ] && inst "$DEST/usr/mdec/ofwboot" ofwboot 0444

# ---- device nodes ---------------------------------------------------------------
note "MAKEDEV"
MACHINE=$ARCH MACHINE_ARCH=$MACHINE_ARCH NETBSDSRCDIR=$SRC \
    "$T/nbawk" -f "$SRC/etc/MAKEDEV.awk" "$SRC/etc/MAKEDEV.tmpl" >"$W/MAKEDEV"
(cd "$W" && sh ./MAKEDEV -s all) | sed -e 's:^\./:./dev/:' >>"$SPEC"
# MAKEDEV lists the directory entries it creates but not /dev itself.
spec dev dir 0755

# ---- size the root filesystem -----------------------------------------------------
USED=$(du -sk "$R" | cut -f1)
[ "$ROOT_MB" = 0 ] && ROOT_MB=$(( USED / 1024 + 48 ))
note "root: ${USED} KiB of files, ${ROOT_MB} MiB filesystem"

sed -i "s|;boot -z|;boot $KNAME -z|; s|;boot -v|;boot $KNAME -v|" "$R/boot.cfg"
if [ "${MRS_DEBUG_BOOT:-0}" = 1 ]; then
    # A flavour for a machine that hangs: a visible menu (verbose boot first, silent second)
    # and a 5 s timeout, so what the kernel last said stays on the screen.
    cat >"$R/boot.cfg" <<BOOTCFG
banner=macRemoteScreen debug boot
menu=Boot verbose:rndseed /etc/entropy-seed;boot $KNAME -v
menu=Boot verbose, no UEFI framebuffer driver:rndseed /etc/entropy-seed;userconf=disable genfb*;boot $KNAME -v
menu=Boot verbose, no ACPI:rndseed /etc/entropy-seed;userconf=disable acpi0;boot $KNAME -v
menu=Boot silent (normal):rndseed /etc/entropy-seed;boot $KNAME -z
timeout=5
default=1
clear=0
BOOTCFG
fi

if [ "$ARCH" = macppc ]; then
# ---- macppc: Apple partition map + HFS boot volume + big-endian FFS root ----------
#
# Open Firmware finds its bootloader by looking for a file of type `tbxi` in the
# blessed folder of an HFS volume (Apple's own scheme; QEMU's OpenBIOS does the
# same, as the first thing it prints shows). So the disk is:
#
#   block 0        driver descriptor map
#   blocks 1-63    the partition map
#   "bootstrap"    Apple_HFS:  ofboot.b (CHRP script, tbxi) + ofwboot.xcf, blessed
#   "root"         NetBSD/MACPPC: the FFS root. The kernel turns this entry into
#                  disklabel partition 'a'; ofwboot then loads /netbsd from it.
note "filesystem (big-endian FFS)"
"$T/nbmakefs" -B be -rx -N "$R/etc" -t ffs -o d=4096,f=1024,b=8192,v=1 -s "${ROOT_MB}m" \
    -F "$SPEC" "$W/root.ffs" "$R"

note "HFS boot volume (CHRP boot script as tbxi, ofwboot.xcf, blessed)"
# What a New World Mac's Open Firmware (and the Option-key picker) runs from the blessed
# folder is the file of type tbxi, and on real hardware that has to be a CHRP boot script,
# not the XCOFF loader itself (yaboot's ofboot.b is the same thing): with ofwboot.xcf as the
# tbxi the iMac G4 showed a "?" after the stick was picked. QEMU's OpenBIOS is happy either
# way. &device;/&partition; are filled in by Open Firmware with where the script came from.
# The Option-key Startup Manager draws a button only for a script with OS-BADGE-ICONS: with the
# loader itself as tbxi the stick was listed, with a badge-less script it was not. Every working
# ofboot.b (yaboot, lorax, T2, DBAN) has one, and "screen" output + release-load-area before the
# boot. The badge is 16x16 ("1010"): the icon, the highlighted icon, the mask (Mac 8-bit palette).
cat >"$W/ofboot.b" <<'CHRP'
<CHRP-BOOT>
<COMPATIBLE>
MacRISC MacRISC3 MacRISC4
</COMPATIBLE>
<DESCRIPTION>
macRemoteScreen (NetBSD/macppc)
</DESCRIPTION>
<BOOT-SCRIPT>
" screen" output
load-base release-load-area
boot &device;:&partition;,\ofwboot.xcf
</BOOT-SCRIPT>
<OS-BADGE-ICONS>
1010
00000000000000000000000000000000
00ffffffffffffffffffffffffffff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffc6c6c6c6c6c6c6c6c6c6c6c6ff00
00ffffffffffffffffffffffffffff00
000000000000ffffffff000000000000
000000000000ffffffff000000000000
00000000ffffffffffffffff00000000
00000000ffffffffffffffff00000000
00000000000000000000000000000000
f8f8f8f8f8f8f8f8f8f8f8f8f8f8f8f8
f8fffffffffffffffffffffffffffff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8ffcecececececececececececefff8
f8fffffffffffffffffffffffffffff8
f8f8f8f8f8f8fffffffff8f8f8f8f8f8
f8f8f8f8f8f8fffffffff8f8f8f8f8f8
f8f8f8f8fffffffffffffffff8f8f8f8
f8f8f8f8fffffffffffffffff8f8f8f8
f8f8f8f8f8f8f8f8f8f8f8f8f8f8f8f8
00000000000000000000000000000000
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
00ffffffffffffffffffffffffffff00
000000000000ffffffff000000000000
000000000000ffffffff000000000000
00000000ffffffffffffffff00000000
00000000ffffffffffffffff00000000
00000000000000000000000000000000
</OS-BADGE-ICONS>
</CHRP-BOOT>
CHRP
# For a Mac whose firmware will not boot from the stick (the iMac G4 lists no USB stick in its
# Startup Manager): a kernel with its root fixed to the stick (sd0a, kernel/build.sh ROOT_ON) and
# macppc/imac-setup.sh, which Mac OS X runs from this volume to put the loader and that kernel on
# the Mac's own disk and point Open Firmware at them.
USBROOT=/kernel/netbsd-usbroot
HFS_MB=4; [ -f "$USBROOT" ] && HFS_MB=16
if [ "$MRS_RELEASE" = 1 ] && [ -f "$USBROOT" ]; then
    # An iMac G3, which does not start from USB at all, gets both from the Mac app (macppc/mrsnet.fth).
    cp "$DEST/usr/mdec/ofwboot.xcf" "$OUT/ofwboot.xcf"
    gzip -9 -n -c "$USBROOT" >"$OUT/netbsd-g3.gz"
fi
truncate -s ${HFS_MB}m "$W/boot.hfs"
hformat -f -l bootstrap "$W/boot.hfs" >/dev/null
hmount "$W/boot.hfs" >/dev/null
hcopy -r "$DEST/usr/mdec/ofwboot.xcf" :ofwboot.xcf
hcopy -r "$W/ofboot.b" :ofboot.b
hcopy -r "$INSTALLER" :install_disk.py
hcopy -r :install_disk.py "$W/check-installer.py"
cmp "$INSTALLER" "$W/check-installer.py"
hattrib -t tbxi -c UNIX :ofboot.b
hattrib -t BINA -c UNIX :ofwboot.xcf
if [ -f "$USBROOT" ]; then
    hcopy -r "$USBROOT" :netbsd
    hcopy -r "$IN/image/netbsd/storm/macppc/imac-setup.sh" :imac-setup.sh   # -r: keep LF for /bin/sh
    echo "  boot volume: netbsd (root on the stick) + imac-setup.sh for booting from the Mac's own disk"
fi
hattrib -b :
hls -l
humount
# Software-locked (drAtrb bit 15, in both MDBs), like a CD: Mac OS X mounts it read-only. The
# iBook G4's 10.4 mounted the writable volume whenever it booted with the stick in, wrote
# .Spotlight-V100 and .Trashes into it, and from then on the Option picker no longer listed the
# stick (Open Firmware could still boot it by hand). Open Firmware only reads it.
python3 - "$W/boot.hfs" <<'PY'
import sys
p = sys.argv[1]; f = open(p, "r+b"); f.seek(0, 2); size = f.tell()
for off in (1024, size - 1024):
    f.seek(off); assert f.read(2) == b"BD", off
    f.seek(off + 10); a = int.from_bytes(f.read(2), "big") | 0x8000
    f.seek(off + 10); f.write(a.to_bytes(2, "big"))
PY

note "Apple partition map"
python3 - "$IMG" "$W/boot.hfs" "$W/root.ffs" <<'PY'
import struct, sys
img, hfs, ffs = sys.argv[1:4]
BLK = 512
boot = open(hfs, "rb").read()
root = open(ffs, "rb").read()
def blocks(n): return (n + BLK - 1) // BLK
MAP_START, MAP_BLOCKS = 1, 63
BOOT_START = 64
BOOT_BLOCKS = blocks(len(boot))
ROOT_START = (BOOT_START + BOOT_BLOCKS + 7) // 8 * 8
ROOT_BLOCKS = blocks(len(root))
TOTAL = ROOT_START + ROOT_BLOCKS + 64

def pm(start, count, name, ptype, status, bootargs=b""):
    e = struct.pack(">2sHIII32s32sIIIIIIIIII16s128s248s",
        b"PM", 0, 3, start, count, name.encode(), ptype.encode(),
        0, count, status, 0, 0, 0, 0, 0, 0, 0, b"", bootargs, b"")
    assert len(e) == BLK, len(e)
    return e

# blockzeroblock: magic, cluster(=frag), type(FS_BSDFFS=7), badblock-inode, flags(root), ...
bzb = struct.pack(">IBBHHHIII", 0xABADBABE, 1, 7, 0, 0x8000, 0, 0, 0, 0)
disk = bytearray(TOTAL * BLK)
disk[0:BLK] = struct.pack(">2sHIHHIH", b"ER", BLK, TOTAL, 0, 0, 0, 0).ljust(BLK, b"\0")
disk[BLK:2*BLK] = pm(MAP_START, MAP_BLOCKS, "Apple", "Apple_partition_map", 0x3)
disk[2*BLK:3*BLK] = pm(BOOT_START, BOOT_BLOCKS, "bootstrap", "Apple_HFS", 0x40000033)
disk[3*BLK:4*BLK] = pm(ROOT_START, ROOT_BLOCKS, "root", "NetBSD/MACPPC", 0x40000033, bzb)
disk[BOOT_START*BLK:BOOT_START*BLK+len(boot)] = boot
disk[ROOT_START*BLK:ROOT_START*BLK+len(root)] = root
open(img, "wb").write(disk)
print(f"  map 1-63, bootstrap {BOOT_START}+{BOOT_BLOCKS}, root {ROOT_START}+{ROOT_BLOCKS}, total {TOTAL} blocks")
PY
SIZE=$(stat -c %s "$IMG")
else
# ---- ESP contents -------------------------------------------------------------------
ESPD=$W/esp
mkdir -p "$ESPD/EFI/BOOT" "$ESPD/EFI/NetBSD"
cp "$INSTALLER" "$ESPD/install_disk.py"
# The stock efiboot wedges on Apple firmware reading boot.cfg, so the loaders on the ESP are
# the patched ones from efiboot/build.sh (no boot.cfg at all; boot flags are built in).
FLAVOR=silent; [ "${MRS_DEBUG_BOOT:-0}" = 1 ] && FLAVOR=verbose
for e in $EFIS; do
    up=$(echo "$e" | tr a-z A-Z)
    if [ -f "/work/efi-mrs/$FLAVOR/$e.efi" ]; then
        cp "/work/efi-mrs/$FLAVOR/$e.efi" "$ESPD/EFI/BOOT/$up.EFI"
        echo "  $e: patched loader ($FLAVOR)"
    else
        echo "  WARNING: no patched $e in /work/efi-mrs/$FLAVOR (run efiboot/build.sh); using the stock loader, which hangs on Apple firmware"
        cp "$DEST/usr/mdec/$e.efi" "$ESPD/EFI/BOOT/$up.EFI"
    fi
done
[ "$MRS_ESP_KERNEL" = 1 ] && cp "$W/netbsd.gz" "$ESPD/netbsd.gz"
# (no boot.cfg on the ESP: the patched loader does not read one)
bootpicker "$ESPD" usb

# ---- assemble the disk ---------------------------------------------------------------
INIT_MB=1
note "filesystems"
rm -f "$IMG"
"$T/nbmakefs" -N "$R/etc" -t msdos -o volume_label=MRSBOOT,fat_type=16 \
    -O "${INIT_MB}m" -s "${ESP_MB}m" "$IMG" "$ESPD"
FFS_OFF=$(( (INIT_MB + ESP_MB) ))
"$T/nbmakefs" -B $ENDIAN -rx -N "$R/etc" -t ffs -O "${FFS_OFF}m" \
    -o d=4096,f=2048,b=16384,v=2 -s "${ROOT_MB}m" -F "$SPEC" "$IMG" "$R"

# For Macs started over the network (the Mac app, server/Sources/NetBoot): the same system without
# its kernel, which comes next to it, and without Tailscale, a third of it. It lives in memory.
if [ "$MRS_RELEASE" = 1 ] && [ "$ARCH" != macppc ]; then
    note "root for starting over the network"
    cp -al "$R" "$W/netroot"
    rm -f "$W/netroot/$KNAME" "$W"/netroot/usr/local/bin/tailscale*
    grep -v -E "^\./($KNAME|usr/local/bin/tailscaled?) " "$SPEC" >"$W/netspec"
    "$T/nbmakefs" -B $ENDIAN -rx -N "$R/etc" -t ffs -o d=4096,f=2048,b=16384,v=2 -b 8m -F "$W/netspec" "$W/netroot.ffs" "$W/netroot" | tail -1
    N=; [ "$ARCH" = i386 ] && N=32
    # What the loader's xz-embedded reads: CRC-32, the x86 filter (as for the stick's kernel).
    xz -T0 --check=crc32 --x86 --lzma2=preset=9 -c "$W/netroot.ffs" >"$OUT/netroot$N.xz"
    xz --check=crc32 --x86 --lzma2=preset=9 -c "$KERNEL" >"$OUT/netbsd$N.xz"
    ls -l "$W/netroot.ffs" "$OUT/netroot$N.xz" "$OUT/netbsd$N.xz"
fi

SIZE=$(stat -c %s "$IMG")
ALIGN=$((4 * 1024 * 1024))
ALIGNED=$(( ((SIZE + ALIGN - 1) / ALIGN) * ALIGN + 1024 * 1024 ))
[ "$SIZE" -lt "$ALIGNED" ] && dd if=/dev/zero bs=1 count=$((ALIGNED - SIZE)) >>"$IMG" 2>/dev/null
SIZE=$(stat -c %s "$IMG")

note "partition table"
ESP_START=$(( INIT_MB * 2048 ))
ESP_SECS=$(( ESP_MB * 2048 ))
FFS_START=$(( FFS_OFF * 2048 ))
TOTAL=$(( SIZE / 512 ))
FFS_SECS=$(( TOTAL - FFS_START ))
"$FDISK" -f -i -F "$IMG" >/dev/null
"$FDISK" -f -a -u -0 -s 14/$ESP_START/$ESP_SECS -F "$IMG" >/dev/null
"$FDISK" -f -u -1 -s 169/$FFS_START/$FFS_SECS -F "$IMG" >/dev/null
"$FDISK" -F "$IMG" | sed -n '1,14p'

note "disklabel"
cat >"$W/label" <<LABEL
type: SCSI
disk: STORAGE DEVICE
label: mrs
flags: removable
bytes/sector: 512
sectors/track: 32
tracks/cylinder: 64
sectors/cylinder: 2048
cylinders: $(( TOTAL / 2048 ))
total sectors: $TOTAL
rpm: 3600
interleave: 1
trackskew: 0
cylinderskew: 0
headswitch: 0
track-to-track seek: 0
drivedata: 0

8 partitions:
#     size      offset     fstype [fsize bsize cpg/sgs]
 a:   $FFS_SECS $FFS_START 4.2BSD  2048 16384 0
 c:   $FFS_SECS $FFS_START unused     0     0
 d:   $TOTAL    0          unused     0     0
LABEL
DL=(env MACHINE=$ARCH MACHINE_ARCH=$MACHINE_ARCH "$T/nbdisklabel" -M $ARCH -B le)
"${DL[@]}" -m -R -F "$IMG" "$W/label"
"${DL[@]}" -F "$IMG" | sed -n '1,25p' || true

fi

# ---- remote-patchability guarantee -------------------------------------------
# The staging tree is checked here; the finished image is checked by apm-stick.sh, which is the
# step that can actually mount the volumes it writes.  An appliance whose sshd will not take our
# key is only fixable by holding the stick: the rescue root has no mount_hfs, so the HFS+ boot
# volume cannot be repaired on the machine and there is no password fallback (PasswordAuthentication
# no in sshd_config). A build that ships such an image must fail here, not cost a flash cycle
# (2026-10-27: a kernel15 stick booted fine and still rejected the key its own image contained).
if [ "$MRS_RELEASE" = 1 ]; then
    note "verify that nothing private or not ours is in the staging root"
    found=$(cd "$R" && find etc/wpa_supplicant.conf root/.ssh etc/ssh/ssh_host_* libdata/firmware/bwn libdata/firmware/bwi \
        libdata/firmware/fthd var/lib/tailscale 2>/dev/null || true)   # find fails on what is not there
    [ -z "$found" ] || die "in a release image: $found"
fi
note "verify remote access in the staging root"
if [ "$MRS_SSHD" = 1 ] && [ "$MRS_RELEASE" != 1 ]; then
    fail=
    [ -x "$R/usr/sbin/sshd" ] || fail="$fail usr/sbin/sshd(missing)"
    for h in libexec/sshd-session libexec/sshd-auth; do
        [ -f "$R/$h" ] || fail="$fail $h(missing)"
    done
    [ -f "$R/etc/ssh/sshd_config" ] || fail="$fail etc/ssh/sshd_config(missing)"
    ak=$R/root/.ssh/authorized_keys
    if [ ! -f "$ak" ]; then
        fail="$fail root/.ssh/authorized_keys(missing)"
    elif command -v ssh-keygen >/dev/null 2>&1; then
        if ssh-keygen -lf "$ak" >"$W/kp" 2>&1; then
            echo "  staging keys: $(tr '\n' ';' <"$W/kp")"
        else
            fail="$fail root/.ssh/authorized_keys(unparseable)"
        fi
    else
        # The build container has no ssh-keygen: check the format by hand - at least one line
        # of "<keytype> <base64> [comment]" (sshd would skip anything else).
        if awk '!/^[[:space:]]*(#|$)/ && $1 ~ /^(ssh-|ecdsa-|sk-)/ && $2 ~ /^[A-Za-z0-9+\/=]+$/ {n++} END {exit n ? 0 : 1}' "$ak"; then
            echo "  staging keys: $(grep -vc '^[[:space:]]*\(#\|$\)' "$ak") line(s), format ok (no ssh-keygen here)"
        else
            fail="$fail root/.ssh/authorized_keys(unparseable)"
        fi
    fi
    # sshd resolves a relative AuthorizedKeysFile under /root. Assert the pairing between what the
    # config names and where the file actually is - checking both exist separately proves nothing.
    if [ -f "$R/etc/ssh/sshd_config" ]; then
        akline=$(grep -i '^AuthorizedKeysFile' "$R/etc/ssh/sshd_config" | awk '{print $2}')
        echo "  AuthorizedKeysFile: ${akline:-<sshds default .ssh/authorized_keys>}"
        case "$akline" in
            "") [ -f "$ak" ] || fail="$fail authorized-keys-path" ;;
            /*) [ -f "$R${akline}" ] || fail="$fail authorized-keys-path(${akline})" ;;
            *)  [ -f "$R/root/${akline}" ] || fail="$fail authorized-keys-path(root/${akline})" ;;
        esac
    fi
    if [ -n "$fail" ]; then
        echo "assemble: FATAL: this image is not remotely patchable:$fail" >&2
        echo "  It would boot, but sshd could not be logged into; only a physical re-burn fixes that." >&2
        exit 1
    fi
fi

note "done: $IMG ($((SIZE / 1024 / 1024)) MiB)"
ls -la "$IMG"
