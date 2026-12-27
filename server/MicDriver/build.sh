#!/bin/bash
# MRSMicrophone.driver into $1. `build.sh --test` loads it as coreaudiod would and checks it, without
# installing anything.
set -euo pipefail
cd "$(dirname "$0")"
OUT=${1:?usage: build.sh DIR | --test}
[ "$OUT" = --test ] && OUT=$(mktemp -d) && TEST=1
B=$OUT/MRSMicrophone.driver
rm -rf "$B"; mkdir -p "$B/Contents/MacOS"
cp Info.plist "$B/Contents/"
clang -bundle -O2 -Wall -Wextra -Werror -fvisibility=hidden -arch arm64 -arch x86_64 -mmacosx-version-min=14.0 \
    MRSMicrophone.c -framework CoreFoundation -framework CoreAudio -o "$B/Contents/MacOS/MRSMicrophone"
codesign --force --sign "${MRS_SIGN_IDENTITY:-$(git config mrs.signIdentity || echo -)}" "$B" 2>/dev/null
[ -z "${TEST:-}" ] || { clang -O1 -g -Wall -Wextra -fsanitize=address,undefined test.c -framework CoreFoundation -framework CoreAudio -o "$OUT/test"; "$OUT/test" "$B"; rm -rf "$OUT"; }
