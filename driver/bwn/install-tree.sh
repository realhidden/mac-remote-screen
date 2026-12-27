#!/bin/bash
# Install the driver into a NetBSD source tree. Source this file, then call
# install_bwn_tree with SRC set to the tree (BWN_SRC: the driver directory,
# by default the one this file is in).
#
#   $SRC/sys/dev/pci/if_bwn_pci.c, bwn_*.c,   the NetBSD driver
#     bwnvar.h, bwn_priv.h, bwn_rate11g.h
#   $SRC/sys/dev/pci/bwn/                     the b43 port + compat shim
#   $SRC/sys/dev/pci/files.pci                files.bwn, between markers
#
# The files.pci edit is idempotent: the marked block and any older unmarked
# bwn_pci lines are removed before exactly one copy is appended.
install_bwn_tree() {
    local B=${BWN_SRC:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)} P=$SRC/sys/dev/pci
    [ -f "$B/files.bwn" ] || { echo "error: no driver at $B" >&2; return 1; }
    cp "$B/if_bwn_pci.c" "$B"/bwn_*.c "$B/bwnvar.h" "$B/bwn_priv.h" "$B/bwn_rate11g.h" "$P/"
    rm -rf "$P/bwn"
    mkdir -p "$P/bwn"
    cp -r "$B/b43" "$B/compat" "$P/bwn/"
    sed -i '/^# BEGIN bwn$/,/^# END bwn$/d; /bwn_pci/d; /if_bwn_pci\.c/d' "$P/files.pci"
    { echo '# BEGIN bwn'; grep -v '^#' "$B/files.bwn" | grep .; echo '# END bwn'; } >> "$P/files.pci"
}
