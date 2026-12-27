#!/bin/bash
# AC-PHY trace test: builds b43/b43_phy_ac*.c for the host against a register-level chip model
# (chip.c), runs bring-up and channel changes for several boards and faults (scen.c), and compares
# the register trace with the recorded one.
#
#   run.sh TABLES              TABLES: acphy2069.fw, see tools/cut-wl-ac-firmware.py
#   run.sh TABLES OUT          also keep the trace in OUT
#   run.sh TABLES OUT OLD      and compare it with the trace OLD: what changed, effect by effect
#
# The trace holds table data that is not ours to publish, so only its checksum is here. After an
# intended change, look at the differences against a trace of the previous version, then update
# trace.sha256.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); D=$(cd "$H/../.." && pwd); T=${1:?usage: run.sh TABLES [OUT [OLD]]}
B=$(mktemp -d); trap 'rm -rf "$B"' EXIT
${CC:-cc} -std=gnu99 -O1 -g -fwrapv -fsanitize=address,undefined -fno-sanitize-recover=undefined \
    -Wall -Wno-unused -Wno-unknown-pragmas -Wno-comment -Wno-pointer-sign -Wno-missing-braces -Wno-macro-redefined \
    -DCONFIG_B43_BCMA -DCONFIG_B43_PHY_N -DCONFIG_B43_PHY_HT -DCONFIG_B43_PHY_AC \
    -I"$H/host" -I"$H" -I"$D/compat" -I"$D/b43" -o "$B/scen" "$H/scen.c" "$H/chip.c" "$D"/b43/b43_phy_ac*.c
"$B/scen" "$T" > "$B/trace"
[ -z "${2:-}" ] || cp "$B/trace" "$2"
[ -z "${3:-}" ] || python3 "$H/compare.py" "$3" "$B/trace" || true
SUM=$(shasum -a 256 < "$B/trace" | cut -d' ' -f1)
if [ "$SUM" = "$(cat "$H/trace.sha256")" ]; then echo "acphy: $(grep -c '^#' "$B/trace") steps, trace matches"; else echo "acphy: trace differs ($SUM)"; exit 1; fi
