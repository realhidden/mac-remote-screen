#!/bin/bash
# Install the driver into a NetBSD source tree. Source this file, then call
# install_bwfm_tree with SRC set to the tree (BWFM_SRC: the driver directory,
# by default the one this file is in).
#
# It replaces sys/dev/pci/if_bwfm_pci.c and .h. files.pci and amd64 GENERIC
# already declare and select `bwfm* at pci?`, so nothing else changes.
install_bwfm_tree() {
    local B=${BWFM_SRC:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)} P=$SRC/sys/dev/pci
    [ -f "$B/if_bwfm_pci.c" ] || { echo "error: no driver at $B" >&2; return 1; }
    cp "$B/if_bwfm_pci.c" "$B/if_bwfm_pci.h" "$P/"
}
