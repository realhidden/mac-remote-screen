#!/bin/bash
# Install fthd into a NetBSD source tree (sourced by kernel/build.sh with SRC and IN set).
# Idempotent: the files.pci block is replaced between markers.
install_fthd_tree() {
    local D=$IN/driver/netbsd-fthd P=$SRC/sys/dev/pci
    [ -f "$D/fthd.c" ] || { echo "error: no fthd sources at $D" >&2; return 1; }
    cp "$D/fthd.c" "$P/"
    sed -i '/^# BEGIN fthd$/,/^# END fthd$/d' "$P/files.pci"
    { echo '# BEGIN fthd'; \
      echo 'device	fthd: videobus, firmload'; \
      echo 'attach	fthd at pci'; \
      echo 'file	dev/pci/fthd.c			fthd'; \
      echo '# END fthd'; } >> "$P/files.pci"
}
