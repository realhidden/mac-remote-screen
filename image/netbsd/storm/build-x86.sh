#!/bin/bash
# One stick for every Intel Mac: the amd64 system, plus the i386 one for Core Duo/Solo Macs
# (no long mode), behind one fat boot.efi (ia32 + x64 EFI). Takes build.sh's knobs
# (MRS_SSHD, MRS_TAILSCALE, MRS_DEBUG_BOOT, wifi.conf, ...).
#
#   ./build-x86.sh            -> out/mrs-netbsd-x86-apm.img
#
# Kernels: kout/ (amd64) and kout-i386/ on storm, from kernel/build.sh with MACHINE=amd64 / i386.
set -euo pipefail
cd "$(dirname "$0")"
ARCH=i386 STEPS=mrsd,image ./build.sh
ARCH=amd64 STEPS=mrsd,image,apm,fetch APM_I386=1 ./build.sh
