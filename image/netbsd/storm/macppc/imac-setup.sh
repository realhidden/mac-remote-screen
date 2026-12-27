#!/bin/sh
# Boot macRemoteScreen on a PowerPC Mac whose firmware will not start from the USB stick.
# Run it in Mac OS X on that Mac, with the stick plugged in (it mounts as "bootstrap"):
#
#   sh /Volumes/bootstrap/imac-setup.sh          from the next restart on, boot NetBSD
#   sh /Volumes/bootstrap/imac-setup.sh undo     boot Mac OS X again
#
# The iMac G4's Option-key Startup Manager lists no USB stick, whatever is on it. So the loader
# (ofwboot.xcf) and a kernel go onto this Mac's own startup disk, two files in /, and Open
# Firmware's boot-device is pointed at the loader. The kernel mounts its root from the USB stick
# (sd0a) with its own USB driver, so the stick still holds the whole system and its settings.
# To get back to Mac OS X once: hold Option at power-on and pick the Mac OS X disk.
set -e
here=$(cd "$(dirname "$0")" && pwd)
saved=/mrs-boot.osx

if [ "${1:-}" = undo ]; then
    [ -f "$saved" ] || { echo "nothing to undo: $saved is missing"; exit 1; }
    . "$saved"
    sudo nvram boot-device="$dev"
    sudo nvram boot-file="$file"
    sudo rm -f /ofwboot.xcf /netbsd "$saved"
    echo "Mac OS X boots again (boot-device $(nvram boot-device | cut -f2-))"
    exit 0
fi

for f in ofwboot.xcf netbsd; do
    [ -f "$here/$f" ] || { echo "$here/$f is missing: is this the macRemoteScreen stick?"; exit 1; }
done
cur=$(nvram boot-device | cut -f2-)
case "$cur" in
    *ofwboot.xcf*) echo "already set up (boot-device $cur); copying the files again" ;;
    *)
        # boot-device is this Mac's startup volume, e.g. .../disk@0:3,\\:tbxi. Keep it (and
        # boot-file) for undo; the files go onto the same volume, so the disk path is reused.
        printf 'dev=%s\nfile=%s\n' "'$cur'" "'$(nvram boot-file | cut -f2-)'" | sudo tee "$saved" >/dev/null
        ;;
esac
. "$saved"
disk=${dev%%,*}
echo "copying the loader and the kernel to / (sudo)"
sudo cp "$here/ofwboot.xcf" /ofwboot.xcf
sudo cp "$here/netbsd" /netbsd
sudo nvram boot-device="$disk,\\ofwboot.xcf"
# Just the name: ofwboot opens it on the partition it was loaded from. The full "$disk,\\netbsd"
# form is not found (tested under QEMU's OpenBIOS).
sudo nvram boot-file=netbsd
echo "boot-device: $(nvram boot-device | cut -f2-)"
echo "boot-file:   $(nvram boot-file | cut -f2-)"
echo
echo "Restart with the stick plugged in: NetBSD starts from this disk and runs from the stick."
echo "Mac OS X again: hold Option at power-on and pick it, then run: sh $here/imac-setup.sh undo"
