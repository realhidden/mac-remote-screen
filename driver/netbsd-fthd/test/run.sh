#!/bin/bash
# fthd.c against a simulated camera, on this computer, with the address and undefined-behaviour
# checkers. `run.sh -v` also prints the driver's messages.
set -euo pipefail
cd "$(dirname "$0")"
B=$(mktemp -d); trap 'rm -rf "$B"' EXIT
grep -v '^#include' ../fthd.c > "$B/fthd_host.c"
cc -std=gnu11 -g -O1 -fsanitize=address,undefined -Wall -Wno-unused -Wno-four-char-constants -Wno-format-security \
    -include shim.h -I"$B" -o "$B/sim" sim.c
"$B/sim" "$@"
