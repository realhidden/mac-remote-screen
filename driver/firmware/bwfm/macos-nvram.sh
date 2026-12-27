#!/bin/bash
# Run this ON the MacBook Air 7,2 under macOS, before installing NetBSD.
#
# The BCM43602 gets its board data (MAC address, calibration) from the
# card's OTP/SROM, so the NetBSD driver runs without any NVRAM file.  But
# when something board-specific needs overriding, the firmware takes a
# brcmfmac43602-pcie.txt NVRAM override, and this script collects what
# macOS can tell us about the card to fill one in:
#
#   - the controller's IORegistry properties (PCI IDs, firmware blob names)
#   - the WiFi interface MAC address
#
# Output: ./brcmfmac43602-pcie.txt (macaddr= line ready) and
# ./bwfm-ioreg.txt (the raw properties, for the bring-up notes).
#
# Copy the .txt to the appliance's /libdata/firmware/if_bwfm/ if you want
# the firmware to use it.
set -euo pipefail

OUT=${1:-brcmfmac43602-pcie.txt}
REG=${2:-bwfm-ioreg.txt}

say() { echo "==> $*" >&2; }

# The AirPort controller: the class name changed across macOS versions
# (AirPortBrcm4360 on the era this machine shipped with).
say "locating the AirPort controller in the IORegistry"
ioreg -r -l -w 0 > "$REG.all" 2>/dev/null || ioreg -l -w 0 > "$REG.all"
# Keep only the subtree(s) around the Broadcom PCI device.
grep -i -B4 -A60 '14e4.*43ba\|AirPortBrcm\|AirPort.*PCIe' "$REG.all" > "$REG" || cp "$REG.all" "$REG"

# MAC address of the WiFi interface (en0 on the Air, but find the one that
# is not Ethernet by asking each interface for its media).
MAC=""
for i in $(ifconfig -l); do
    if ifconfig "$i" 2>/dev/null | grep -q 'media:.*\(802\.11\|autoselect.*<full-duplex>\)'; then
        MAC=$(ifconfig "$i" awk '/ether/{print $2}')
        [ -n "$MAC" ] && break
    fi
done
if [ -z "$MAC" ]; then
    MAC=$(networksetup -getmacaddress Wi-Fi 2>/dev/null | awk '/Address/{print $3}') || true
fi
[ -n "$MAC" ] || { say "could not find the WiFi MAC"; exit 1; }
MAC=$(echo "$MAC" | tr 'A-F' 'a-f')

say "WiFi MAC is $MAC"

{
    echo "# brcmfmac43602-pcie NVRAM for a MacBookAir7,2"
    echo "# Generated $(date '+%Y-%m-%d') by $(basename "$0"); see $REG for the"
    echo "# IORegistry evidence. Everything the card's OTP already provides is"
    echo "# left out - add only what needs overriding."
    echo "macaddr=$MAC"
} > "$OUT"

say "wrote $OUT and $REG"
say "install on the appliance as /libdata/firmware/if_bwfm/brcmfmac43602-pcie.txt"
