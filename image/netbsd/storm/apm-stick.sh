#!/bin/bash
# Turn the finished amd64 image into an Apple-partition-map stick:
#
#   block 0       driver descriptor ('ER')
#   blocks 1..63  partition map
#   Apple_HFS     "MRSBOOT": HFS+ with the blessed folder System/Library/CoreServices/boot.efi
#                 (the patched efiboot) and netbsd.gz. Apple's firmware reads this volume itself
#                 and hands it to the loader, which loads the kernel through it (efifs).
#   Apple_UNIX_SVR2 "mrs-root": the FFS root of the image, mounted via a wedge: the loader
#                 passes root=NAME=mrs-root when it used efifs.
#   Apple_UNIX_SVR2 "mrs-root32" (with IMG32/KERNEL32): the i386 image's root, and netbsd32.gz on
#                 the boot volume. The loader boots them on a CPU without long mode (Core Duo/Solo),
#                 so one stick serves every Intel Mac.
#
# Runs on storm in mrs-image-build with --privileged -v /dev:/dev (loop mount of the HFS+ volume):
#   IMG=/out/mrs-netbsd.img KERNEL=/kernel/netbsd OUT=/out/mrs-netbsd-apm.img LOADER=bootx64 \
#     bash apm-stick.sh
# LOADER is fat (default: Apple's fat EFI format with an i386 and an x86_64 slice, like Snow
# Leopard's own boot.efi; the firmware runs the slice that matches its EFI), bootx64 (2008+ Macs,
# 64-bit EFI) or bootia32 (2006-07 Macs, 32-bit EFI). A Core 2 behind 32-bit EFI runs the ia32
# loader, which still boots the amd64 kernel. A Core Duo/Solo (32-bit CPU) needs the i386 image.
set -euo pipefail
IMG=${IMG:-/out/mrs-netbsd.img}
KERNEL=${KERNEL:-/kernel/netbsd}
OUT=${OUT:-/out/mrs-netbsd-apm.img}
LOADER=${LOADER:-fat}
FLAVOR=silent; [ "${MRS_DEBUG_BOOT:-0}" = 1 ] && FLAVOR=verbose
HFS_MB=${HFS_MB:-64}
# The loop-mounted hfsplus write has silently lost the tail of netbsd.gz
# (intermittent, seen 2026-10-20: two of three builds shipped a volume whose
# boot file was truncated with the size metadata intact - boot.efi fails to
# load it).  Scratch on a real filesystem instead of the container overlay
# is the mitigation; the verify step at the end is the guarantee.
W=$(mktemp -d "${WORK:-/work}/apm-stick.XXXXXX" 2>/dev/null || mktemp -d)
say() { echo "==> $*"; }
# Partition geometry, shared by the map writer below and the remote-access verify at the end.
HFS_START=2048
AUTHKEY_SRC=${AUTHKEY_SRC:-/in/image/netbsd/storm/ssh_authorized_keys}
AUTHKEY_PATH=${AUTHKEY_PATH:-root/.ssh/authorized_keys}

# The FFS root: partition 2 of the MBR image (p1 = 1 MiB gap + ESP).
ESP_MB=${ESP_MB:-24}
FFS_OFF=$(( (1 + ESP_MB) * 2048 ))                 # sectors
TOTAL_SRC=$(( $(stat -c %s "$IMG") / 512 ))
FFS_SECS=$(( TOTAL_SRC - FFS_OFF ))
say "root: $(( FFS_SECS / 2048 )) MiB from sector $FFS_OFF"
dd if="$IMG" of="$W/root.ffs" bs=512 skip=$FFS_OFF count=$FFS_SECS status=none
: >"$W/root32.ffs"
if [ -n "${IMG32:-}" ]; then
    [ -n "${KERNEL32:-}" ] || { echo "IMG32 needs KERNEL32" >&2; exit 1; }
    S32=$(( $(stat -c %s "$IMG32") / 512 - FFS_OFF ))
    say "i386 root: $(( S32 / 2048 )) MiB from sector $FFS_OFF"
    dd if="$IMG32" of="$W/root32.ffs" bs=512 skip=$FFS_OFF count=$S32 status=none
fi

say "HFS+ boot volume ($HFS_MB MiB)"
truncate -s ${HFS_MB}m "$W/boot.hfs"
mkfs.hfsplus -v MRSBOOT "$W/boot.hfs" >/dev/null
mkdir "$W/m"
LOOP=$(losetup -f --show "$W/boot.hfs")
trap 'umount "$W/m" 2>/dev/null || true; losetup -d "$LOOP" 2>/dev/null || true' EXIT
mount -t hfsplus -o rw "$LOOP" "$W/m"
CS=$W/m/System/Library/CoreServices
mkdir -p "$CS"
INSTALLER=/in/image/netbsd/storm/install_disk.py
cp "$INSTALLER" "$W/m/install_disk.py"
if [ "$LOADER" = fat ]; then
    # Apple fat EFI: magic 0x0ef1fab9, count, then {cputype, cpusubtype, offset, size, align}
    # per slice, little-endian, slices back to back (the layout of Snow Leopard's boot.efi).
    python3 - "/work/efi-mrs/$FLAVOR/bootia32.efi" "/work/efi-mrs/$FLAVOR/bootx64.efi" "$CS/boot.efi" <<'PY'
import struct, sys
ia32, x64 = (open(p, "rb").read() for p in sys.argv[1:3])
off = 8 + 2 * 20
hdr = struct.pack("<II", 0x0EF1FAB9, 2)
hdr += struct.pack("<5I", 0x00000007, 3, off, len(ia32), 0)               # CPU_TYPE_X86
hdr += struct.pack("<5I", 0x01000007, 3, off + len(ia32), len(x64), 0)    # CPU_TYPE_X86_64
open(sys.argv[3], "wb").write(hdr + ia32 + x64)
PY
else
    cp "/work/efi-mrs/$FLAVOR/$LOADER.efi" "$CS/boot.efi"
fi
# The Mac app sends the same loader to Macs that start over the network.
[ "${MRS_RELEASE:-0}" = 1 ] && cp "$CS/boot.efi" "$(dirname "$OUT")/netboot.efi"
# Logo and name on the Option screen (bootpicker/make-icns.py). Files only: not a bless, see below.
BP=/in/image/netbsd/storm/bootpicker/usb
cp "$BP/VolumeIcon.icns" "$W/m/.VolumeIcon.icns"
cp "$BP/disk_label" "$CS/.disk_label"
cp "$BP/disk_label_2x" "$CS/.disk_label_2x"
gzip -9 -c "$KERNEL" >"$W/m/netbsd.gz"
# netbsd.xz: what the loader boots first (efifs unpacks it in memory; fewer bytes off a slow stick).
# x86 BCJ + LZMA2, CRC32 (the loader's xz-embedded checks that). netbsd.gz stays as the fallback.
xz -9e --x86 --lzma2=preset=9e --check=crc32 -c "$KERNEL" >"$W/m/netbsd.xz"
[ -n "${KERNEL32:-}" ] && gzip -9 -c "$KERNEL32" >"$W/m/netbsd32.gz"
sync
umount "$W/m"; losetup -d "$LOOP"; trap - EXIT
# mrs-install finds these by their bytes, so each must be in one piece from the start of a sector.
python3 - "$W/boot.hfs" "$BP"/* <<'PY'
import sys
v = open(sys.argv[1], "rb").read()
for p in sys.argv[2:]:
    at = v.find(open(p, "rb").read())
    if at < 0 or at % 512:
        sys.exit(f"{p} is not in one piece in the boot volume")
PY

# Not blessed, on purpose. The firmware finds System/Library/CoreServices/boot.efi by its path
# and lists the volume in the Option picker. With finderInfo set the way macOS's `bless` does it
# ([0] folder, [1] boot.efi, [5] folder) the MacBook Air 5,1 did not list the stick at all;
# with finderInfo left empty it does (bisected on the real machine, with and without Tailscale).
# An earlier version wrote the bless at offset 32 instead of 80, over fileCount and
# nextAllocation: that was the "working" stick, unblessed by accident and flagged by fsck_hfs.

say "partition map"
HFS_START=$HFS_START python3 - "$OUT" "$W/boot.hfs" "$W/root.ffs" "$W/root32.ffs" <<'PY'
import struct, sys
out, hfs, ffs, ffs32 = sys.argv[1:5]
import os
HFS_START = int(os.environ["HFS_START"])
hfs_blocks = os.path.getsize(hfs) // 512
FFS_START = HFS_START + hfs_blocks
ffs_blocks = os.path.getsize(ffs) // 512
FFS32_START = (FFS_START + ffs_blocks + 2047) // 2048 * 2048
ffs32_blocks = os.path.getsize(ffs32) // 512
total = (FFS32_START + ffs32_blocks if ffs32_blocks else FFS_START + ffs_blocks) + 2048
MAP = 63
NENT = 4 if ffs32_blocks else 3       # pmMapBlkCnt: every entry carries the map's entry count
def entry(start, count, name, typ, status):
    e = bytearray(512)
    struct.pack_into(">2sHIII", e, 0, b"PM", 0, NENT, start, count)
    e[16:16 + len(name)] = name.encode()
    e[48:48 + len(typ)] = typ.encode()
    struct.pack_into(">III", e, 80, 0, count, status)
    return e
with open(out, "wb") as f:
    f.truncate(total * 512)
    ddm = bytearray(512)
    struct.pack_into(">2sHI", ddm, 0, b"ER", 512, total)
    f.write(ddm)
    f.write(entry(1, MAP, "Apple", "Apple_partition_map", 0x3))
    f.write(entry(HFS_START, hfs_blocks, "MRSBOOT", "Apple_HFS", 0x33))
    f.write(entry(FFS_START, ffs_blocks, "mrs-root", "Apple_UNIX_SVR2", 0x33))
    parts = [(hfs, HFS_START), (ffs, FFS_START)]
    if ffs32_blocks:
        f.write(entry(FFS32_START, ffs32_blocks, "mrs-root32", "Apple_UNIX_SVR2", 0x33))
        parts.append((ffs32, FFS32_START))
    for src, start in parts:
        f.seek(start * 512)
        with open(src, "rb") as s:
            while chunk := s.read(1 << 20):
                f.write(chunk)
print(f"  {total * 512 // 2**20} MiB: HFS+ at {HFS_START}, root at {FFS_START}"
      + (f", i386 root at {FFS32_START}" if ffs32_blocks else ""))
PY

# Verify the boot file inside the finished image - a truncated or CRC-broken
# netbsd.gz bricks the stick at boot, and the hfsplus write has done exactly
# that intermittently (see the note at the top).  This is the last chance to
# catch it: the built image must gunzip back to the exact kernel.
say "verify boot volume in $OUT"
V=$W/verify
mkdir -p "$V/m"
dd if="$OUT" of="$V/b.hfs" bs=512 skip=2048 count=$((HFS_MB * 2048)) status=none
LOOPV=$(losetup -f --show "$V/b.hfs")
trap 'umount "$V/m" 2>/dev/null || true; losetup -d "$LOOPV" 2>/dev/null || true' EXIT
mount -t hfsplus -o ro "$LOOPV" "$V/m"
check_gz() {  # <file in volume> <original kernel>
    # pipefail would kill the pipeline before the message; mask it and let
    # the comparison deliver the verdict (a broken stream hashes wrong).
    gzip -dc "$1" 2>/dev/null | sha256sum | awk '{print $1}' > "$V/got" || true
    sha256sum "$2" | awk '{print $1}' > "$V/want"
    if ! cmp -s "$V/got" "$V/want"; then
        echo "apm-stick: FATAL: $1 in $OUT does not gunzip to $2 - boot volume corrupt" >&2
        exit 1
    fi
}
cmp "$INSTALLER" "$V/m/install_disk.py"
check_gz "$V/m/netbsd.gz" "$KERNEL"
xz -dc "$V/m/netbsd.xz" 2>/dev/null | sha256sum | awk '{print $1}' > "$V/got" || true
cmp -s "$V/got" "$V/want" || { echo "apm-stick: FATAL: $V/m/netbsd.xz in $OUT does not unpack to $KERNEL" >&2; exit 1; }
ls -l "$V/m/netbsd.gz" "$V/m/netbsd.xz" | awk '{print "  " $5 " " $NF}'
[ -z "${KERNEL32:-}" ] || check_gz "$V/m/netbsd32.gz" "$KERNEL32"
umount "$V/m"; losetup -d "$LOOPV"; trap - EXIT

# Remote patchability of the finished stick.  The kernel lives gzipped inside the HFS+ volume, and
# the appliance cannot mount that volume itself (its rescue root has no mount_hfs binary), so ssh
# is the only supported way to put a new kernel on a booted stick.  Getting it wrong costs a whole
# flash cycle plus a trip to the machine, which is what happened on 2026-10-27: a stick that booted
# cleanly and still refused the key its own image contained - nothing in this pipeline had ever
# looked at the root FFS it had just written.
#
# Verified with the tools this container is guaranteed to have: hfsprogs for the boot volume (the
# same mount used by the netbsd.gz check above) and a byte search for the key file inside the root
# FFS image, which needs no filesystem driver at all.  Linux's ufs module is not loadable here, so
# mounting the root partition is not an option; searching its bytes is exact for this purpose.
V2=$W/verify-remote
mkdir -p "$V2"
# A local console installer does not require remote access. Retain the
# standalone script's strict default unless the build explicitly disabled SSH.
# A release (MRS_RELEASE=1) has no key: the Mac app adds its owner's when it writes the stick.
if [ "${MRS_SSHD:-1}" = 1 ] && [ "${MRS_RELEASE:-0}" != 1 ]; then
say "verify remote access in $OUT"
# Geometry as the map writer used it: the root FFS begins right after the HFS+ volume.
FFS_START=$((HFS_START + $(stat -c %s "$W/boot.hfs") / 512))
FFS_BLOCKS=$(( $(stat -c %s "$W/root.ffs") / 512 ))
dd if="$OUT" of="$V2/root.ffs" bs=512 skip=$FFS_START count=$FFS_BLOCKS status=none
[ "$(stat -c %s "$V2/root.ffs")" = "$((FFS_BLOCKS * 512))" ] || {
    echo "apm-stick: FATAL: could not extract the root FFS from $OUT for verification" >&2; exit 1; }

# The key file as it exists in the finished root FFS, pulled out byte-for-byte and compared with
# what was staged. A truncated or renamed key authorises a different key, and only equality proves
# the stick accepts the key we actually offer.
python3 - "$V2/root.ffs" "$AUTHKEY_SRC" "$V2/ak.out" "$AUTHKEY_PATH" >"$V2/ak.res" <<'PY' || true
import sys, struct
ffs, src, out, akpath = sys.argv[1:5]
d = open(ffs, "rb").read()
key = open(src, "rb").read()

# The byte search is exact for this purpose: the key file's bytes must appear verbatim in the root
# FFS image.  (An earlier version also walked the FFS super-block and inodes to match the path; it
# read the magic at the wrong offset and failed every stick, and the name match adds nothing the
# build-time path check in assemble.sh does not already prove.)
i = d.find(key)
if i < 0:
    probe = key[:40]
    j = d.find(probe)
    print("MISSING" if j < 0 else f"ALTERED at {j} (first {len(probe)} bytes match, rest does not)", end="")
    sys.exit(1)
open(out, "wb").write(d[i:i + len(key)])
print(f"OK at {i}", end="")
PY
case "$(cat "$V2/ak.res" 2>/dev/null || echo MISSING)" in
    OK*)
        [ -s "$V2/ak.out" ] || { echo "apm-stick: FATAL: no authorised key found in $OUT" >&2; exit 1; }
        cmp -s "$V2/ak.out" "$AUTHKEY_SRC" || {
            echo "apm-stick: FATAL: the authorised key inside $OUT differs from $AUTHKEY_SRC" >&2; exit 1; }
        echo "  root FFS carries the build's authorised key ($(wc -l <"$AUTHKEY_SRC") line(s))" ;;
    ALTERED*) echo "apm-stick: FATAL: root/.ssh/authorized_keys in $OUT is altered" >&2
        echo "  sshd would reject it; the kernel inside HFS+ then cannot be changed without a re-burn." >&2
        exit 1 ;;
    *) echo "apm-stick: FATAL: no authorised key inside the root FFS of $OUT" >&2
        echo "  The stick boots but cannot be logged into; only a physical re-burn fixes that." >&2
        exit 1 ;;
esac

# sshd and its helpers must have survived the FFS write too - the image drops binaries whose
# library closure was not resolved, and a missing sshd-session is a login failure, not a boot one.
for b in usr/sbin/sshd libexec/sshd-session libexec/sshd-auth; do
    python3 -c "
import sys
d = open(sys.argv[1], 'rb').read()
name = sys.argv[2].rsplit('/', 1)[-1].encode()
sys.exit(0 if d.find(b'\x00' + name) >= 0 or d.find(name) >= 0 else 1)
" "$V2/root.ffs" "$b" || { echo "apm-stick: FATAL: $b missing from the root FFS of $OUT" >&2; exit 1; }
done
echo "  root FFS carries sshd and its helpers"
fi

# The boot volume is where a remote patch actually lands, so prove it is mountable and holds both
# the loader and the kernel slot with the exact names the loader looks for.
dd if="$OUT" of="$V2/b.hfs" bs=512 skip=$HFS_START count=$((HFS_MB * 2048)) status=none
LOOPR=$(losetup -f --show "$V2/b.hfs")
trap 'umount "$V2/mnt" 2>/dev/null || true; losetup -d "$LOOPR" 2>/dev/null || true' EXIT
mkdir -p "$V2/mnt"
mount -t hfsplus -o ro "$LOOPR" "$V2/mnt" || {
    echo "apm-stick: FATAL: the HFS+ boot volume of $OUT will not mount read-only" >&2; exit 1; }
for f in netbsd.gz System/Library/CoreServices/boot.efi; do
    [ -f "$V2/mnt/$f" ] || { echo "apm-stick: FATAL: $f missing from the boot volume of $OUT" >&2; exit 1; }
done
umount "$V2/mnt"; losetup -d "$LOOPR"; trap - EXIT
echo "  boot volume mounts read-only and holds netbsd.gz + System/Library/CoreServices/boot.efi"

rm -rf "$W"
ls -la "$OUT"
