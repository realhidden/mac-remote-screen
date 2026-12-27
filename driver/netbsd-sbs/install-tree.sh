#!/bin/bash
# Install the SBS battery driver into a NetBSD source tree. Sourced by the
# storm build scripts, with SRC set and the uploaded driver directory at
# $IN/driver/netbsd-sbs (the image build uploads the whole repo under $IN).
#
#   $SRC/sys/dev/acpi/sbs_acpi.c        the driver
#   $SRC/sys/dev/ic/smc_power.c         SMC power keys (applesmcbus child)
#   $SRC/sys/dev/acpi/files.acpi        the sbsbat/smcpwr lines, between markers
#
# The files.acpi edit is idempotent: the marked block is removed before
# exactly one copy is appended.
install_sbs_tree() {
    local B=${SBS_SRC:-$IN/driver/netbsd-sbs} P=$SRC/sys/dev/acpi
    [ -f "$B/sbs_acpi.c" ] || { echo "error: no driver upload at $B" >&2; return 1; }
    cp "$B/sbs_acpi.c" "$P/"
    cp "$B/smc_power.c" "$SRC/sys/dev/ic/"
    sed -i '/^# BEGIN sbs$/,/^# END sbs$/d; /sbs_acpi\.c/d; /smc_power\.c/d' "$P/files.acpi"
    { echo '# BEGIN sbs'; \
      echo 'device	sbsbat: sysmon_envsys'; \
      echo 'attach	sbsbat at acpinodebus'; \
      echo 'file	dev/acpi/sbs_acpi.c		sbsbat'; \
      echo 'device	smcpwr: sysmon_envsys'; \
      echo 'attach	smcpwr at applesmcbus'; \
      echo 'file	dev/ic/smc_power.c		smcpwr'; \
      echo '# END sbs'; } >> "$P/files.acpi"
}
