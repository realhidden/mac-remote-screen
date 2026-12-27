#!/bin/bash
# Install uwsp into a NetBSD source tree (sourced by kernel/build.sh with SRC and IN set).
# Idempotent: the files.usb block is replaced between markers.
install_uwsp_tree() {
    local D=$IN/driver/netbsd-uwsp U=$SRC/sys/dev/usb
    [ -f "$D/uwsp.c" ] || { echo "error: no uwsp sources at $D" >&2; return 1; }
    cp "$D/uwsp.c" "$D/uwsp_gesture.h" "$U/"
    sed -i '/^# BEGIN uwsp$/,/^# END uwsp$/d' "$U/files.usb"
    { echo '# BEGIN uwsp'; grep -v '^#' "$D/files.uwsp" | grep .; echo '# END uwsp'; } >> "$U/files.usb"
}
