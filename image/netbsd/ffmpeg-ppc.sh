#!/bin/bash
# libavcodec with nothing but its H.264 decoder, for PowerPC, into /ffmpeg: with AltiVec, and for the G3 (-g3). Built again only
# when this or the patch changes: the directory is kept on the build host. FFmpeg is LGPL 2.1 or later in this configuration.
# Inside mrs-netbsd-cross:nightly, NetBSD's destdir at /sysroot and its tools at /nbtools.
set -euo pipefail
V=ffmpeg-7.1.1
SUM=733984395e0dbbe5c046abda2dc49a5544e7e0e1e2366bba849222ae9e3a03b1
P=$(cd "$(dirname "$0")" && pwd)/ffmpeg-h264
HAVE=$(cat "$P.patch" "$P.profdata" "$0" | sha256sum)
cd /ffmpeg
[ "$(cat "$V/.built" "$V-g3/.built" 2>/dev/null)" = "$HAVE"$'\n'"$HAVE" ] && exit 0
command -v make patch >/dev/null || { apt-get -qq update; apt-get -qq install -y make patch; } >/dev/null
curl -fsSLO "https://ffmpeg.org/releases/$V.tar.xz"
echo "$SUM  $V.tar.xz" | sha256sum -c -
B=/nbtools/powerpc--netbsd
CC="clang --target=powerpc-unknown-netbsd --sysroot=/sysroot"
build() { # directory, options for its CPU
    rm -rf "$1"; mkdir "$1"; tar xf "$V.tar.xz" --strip-components=1 -C "$1"; cd "$1"
    patch -p1 < "$P.patch"
    ./configure --enable-cross-compile --host-cc=clang --arch=ppc "${@:2}" --target-os=netbsd \
        --cc="$CC" --ld="$CC --ld-path=$B-ld -static" --ar=$B-ar --ranlib=$B-ranlib --nm=$B-nm --strip=$B-strip \
        --disable-everything --disable-autodetect --disable-network --disable-doc --disable-debug --disable-programs \
        --disable-avdevice --disable-avformat --disable-avfilter --disable-swscale --disable-swresample --disable-postproc \
        --enable-decoder=h264 --extra-cflags="-fprofile-instr-use=$P.profdata"
    # Pictures at the start of a cache line, or their lines cannot be claimed (dcbz) before they are written.
    sed -i 's/^#define HAVE_SIMD_ALIGN_32 0/#define HAVE_SIMD_ALIGN_32 1/' config.h
    grep -q '^#define HAVE_SIMD_ALIGN_32 1' config.h
    make -j"$(nproc)"
    echo "$HAVE" > .built
    cd ..
}
build "$V" --cpu=7450 --enable-altivec
build "$V-g3" --cpu=750 --disable-altivec
