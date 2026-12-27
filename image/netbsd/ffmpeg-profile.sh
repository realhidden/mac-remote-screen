#!/bin/bash
# Renew ffmpeg-h264.profdata, which tells the compiler what is hot in the decoder for PowerPC (5% on film):
#   ffmpeg-profile.sh DIR      # DIR/*.mrsr are recordings; writes DIR/ffmpeg-h264.profdata
# The profile is recorded on the build host: clang ties it to the C source, not to the processor. Needed
# after changing ffmpeg-h264.patch, else the changed functions go without. Inside
# mrs-netbsd-cross:nightly, whose clang must be the one that uses it, with the repository at /src.
set -euo pipefail
D=$(cd "$1" && pwd); HERE=$(cd "$(dirname "$0")" && pwd); N=$HERE/../../client/native; V=ffmpeg-7.1.1
{ apt-get -qq update; apt-get -qq install -y make patch curl xz-utils llvm-18 libclang-rt-18-dev; } >/dev/null 2>&1
W=$(mktemp -d); cd "$W"
[ -f "/ffmpeg/$V.tar.xz" ] && cp "/ffmpeg/$V.tar.xz" . || curl -fsSLO "https://ffmpeg.org/releases/$V.tar.xz"
tar xf "$V.tar.xz"; cd "$V"; patch -s -p1 < "$HERE/ffmpeg-h264.patch"
G=-fprofile-instr-generate
./configure --cc=clang --disable-x86asm --disable-inline-asm --extra-cflags=$G --extra-ldflags=$G \
    --disable-everything --disable-autodetect --disable-network --disable-doc --disable-debug --disable-programs \
    --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale --disable-swresample --disable-postproc \
    --enable-decoder=h264 >/dev/null
make -j"$(nproc)" >/dev/null 2>&1
echo 'void ff_aom_uninit_film_grain_params(void *p) { }' > stub.c
clang -O1 -w $G -I. "$N/av.c" "$N/test/keep.c" stub.c libavcodec/libavcodec.a libavutil/libavutil.a -lm -lpthread -o keep
./keep "$D"/*.mrsr
LLVM_PROFILE_FILE=$W/p.raw ./keep -t "$D"/*.mrsr
llvm-profdata-18 merge -sparse -o "$D/ffmpeg-h264.profdata" "$W/p.raw"
