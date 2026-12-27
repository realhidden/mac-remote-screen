#!/bin/bash
# Fast loop for kernel config work: sync, generate, run nbconfig, report. No build.
set -euo pipefail
cd "$(dirname "$0")/../../../.."
. image/netbsd/storm/host.sh
rsync -az image/netbsd/storm/kernel/ $AT$J/src/image/netbsd/storm/kernel/ && rsync -az driver/netbsd-uwsp/ $AT$J/src/driver/netbsd-uwsp/ && rsync -az --delete --exclude .git driver/bwn/ $AT$J/src/driver/bwn/
on "docker run --rm -e CONFIG_ONLY=1 -e MACHINE=${MACHINE:-amd64} -v mrs-netbsd-storm:/work -v $J/src:/in:ro -v $J/kout:/out netbsd-kernel-build bash /in/image/netbsd/storm/kernel/build.sh"
