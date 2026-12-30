#!/bin/bash
# Cross-build mrsd for a tier-3 Rust/NetBSD target (no prebuilt std): i386 and PowerPC.
# Inside the `mrs-netbsd-cross:nightly` container; repo at /src (read-only), the
# target's NetBSD destdir as /sysroot, results in /out.
#
#   TARGET=i686-unknown-netbsd     -> out/mrsd-i386
#   TARGET=powerpc-unknown-netbsd  -> out/mrsd-macppc
#
# No edge264 here (it is x86-64 and arm64 only): the H.264 decoder is openh264, which has plain C++
# paths for every architecture. PowerPC gets libavcodec (ffmpeg-ppc.sh) and client/native as well.
set -euo pipefail
TARGET=${TARGET:?set TARGET}
SRC=/src; WORK=/work; OUT=/out; SYSROOT=/sysroot
case "$TARGET" in
    i686-unknown-netbsd)    NAME=mrsd-i386 ;;
    powerpc-unknown-netbsd) NAME=mrsd-macppc ;;
    *) echo "unsupported target $TARGET" >&2; exit 1 ;;
esac
note() { echo "==> $*"; }

note "copying the source into the container filesystem"
rm -rf "$WORK"; mkdir -p "$WORK" "$OUT"
tar -C "$SRC" -cf - --exclude=./target --exclude=./.git --exclude='./linux-*' --exclude=./server/.build \
    --exclude=./image/netbsd/storm/out . | tar -C "$WORK" -xf -
cd "$WORK"

# A linker wrapper per target; the sysroot supplies libc/libstdc++.
#
# i386 links with lld. PowerPC cannot: NetBSD/powerpc is built around GNU ld (the
# small-data base `_SDA_BASE_` that crt0.o relocates against is a linker-defined
# symbol lld does not provide, and clang's `-m elf32ppc_nbsd` is GNU-only). So the
# PowerPC link uses the GNU ld from the NetBSD cross toolchain, mounted at
# /nbtools (the toolchain volume's tools-macppc/bin).
UP=$(echo "$TARGET" | tr 'a-z-' 'A-Z_')
WRAP=/tmp/linker-$TARGET.sh
if [ "$TARGET" = powerpc-unknown-netbsd ]; then
    LD=$(ls /nbtools/powerpc--netbsd-ld 2>/dev/null || true)
    [ -x "$LD" ] || { echo "PowerPC needs the NetBSD cross linker mounted at /nbtools (tools-macppc/bin)" >&2; exit 1; }
    LDOPT="--ld-path=$LD"
else
    LDOPT="-fuse-ld=lld"
fi
cat >"$WRAP" <<WRAP_EOF
#!/bin/bash
exec /usr/bin/clang --target=$TARGET --sysroot=$SYSROOT $LDOPT -stdlib=libstdc++ \
    -L$SYSROOT/usr/lib -L$SYSROOT/lib "\$@"
WRAP_EOF
chmod +x "$WRAP"
export "CARGO_TARGET_${UP}_LINKER=$WRAP"

# C/C++ (openh264): the cc crate derives --target from the Rust target.
LOW=$(echo "$TARGET" | tr '-' '_')
export "CC_$LOW=clang" "CXX_$LOW=clang++"
export "CFLAGS_$LOW=--sysroot=$SYSROOT" "CXXFLAGS_$LOW=--sysroot=$SYSROOT"
# openh264-sys2 turns on a stack check in every function and position-independent code: the CPUs that decode
# with it (G3, Core Duo) have no time for either. A wrapper, because the last flag counts.
printf '#!/bin/bash\nexec clang++ --target=%s "$@" -fno-stack-protector -fno-pic %s\n' $TARGET \
    "$([ "$TARGET" = powerpc-unknown-netbsd ] && echo -mcpu=750)" > /tmp/cxx-fast; chmod +x /tmp/cxx-fast
export "CXX_$LOW=/tmp/cxx-fast"

# openh264's 32-bit x86 assembly uses absolute relocations, which cannot live in a
# position-independent executable: link i386 statically-positioned.
# PowerPC: libavcodec is built without PIC, and code at a fixed address is faster there.
export RUSTFLAGS="-C relocation-model=static -C link-arg=-no-pie"

if [ "$TARGET" = powerpc-unknown-netbsd ]; then
    note "libavcodec and client/native"
    bash image/netbsd/ffmpeg-ppc.sh > /tmp/ffmpeg.log 2>&1 || { tail -30 /tmp/ffmpeg.log; exit 1; }
    FF=/ffmpeg/ffmpeg-7.1.1; N=/tmp/native; mkdir -p $N
    for f in av nv rage vmx g3 g3dsp; do
        clang --target=$TARGET --sysroot=$SYSROOT -O2 -Wall -Wno-unused-parameter $([ $f = av ] && echo "-mcpu=7450 -I$FF -Wno-everything") \
            $([ $f = vmx ] && echo "-maltivec -mcpu=7450") $([[ $f = g3* ]] && echo "-mcpu=750") -c client/native/$f.c -o $N/$f.o
    done
    # The G3's own libavcodec, in one object that shows nothing but its four functions.
    AV="open close decode unref"
    clang --target=$TARGET --sysroot=$SYSROOT -O2 -mcpu=750 -I$FF-g3 -Wno-everything -DMRS_G3 -Dmrs_has_altivec=g3_claim \
        $(for a in $AV; do echo "-Dmrs_av_$a=g3_av_$a"; done) -c client/native/av.c -o $N/av-g3.o
    $LD -r -o $N/g3av.o $N/av-g3.o --start-group $FF-g3/libavcodec/libavcodec.a $FF-g3/libavutil/libavutil.a --end-group
    /nbtools/powerpc--netbsd-objcopy $(for a in $AV; do echo "--keep-global-symbol=g3_av_$a"; done) $N/g3av.o
    if /nbtools/powerpc--netbsd-objdump -d $N/g3av.o $N/g3.o $N/g3dsp.o | grep -E '\b(lvx|stvx|vperm|vxor|vspltis[bhw]|lvsl|vaddu[bhw]m)\b' | head -3 | grep .; then
        echo "AltiVec in the G3's decoder" >&2; exit 1
    fi
    /nbtools/powerpc--netbsd-ar rcs $N/libmrsppc.a $N/av.o $N/nv.o $N/rage.o $N/vmx.o $N/g3.o $N/g3dsp.o $N/g3av.o
    export MRS_PPC_LIBS="$N/libmrsppc.a $FF/libavcodec/libavcodec.a $FF/libavutil/libavutil.a"
fi

note "cargo +nightly build -Zbuild-std --target $TARGET"
cargo +nightly build --release -Zbuild-std=std,panic_abort --target "$TARGET" -p mrs-client --bin mrsd 2>&1 | tail -${TAIL:-40}
BIN=${CARGO_TARGET_DIR:-$WORK/target}/$TARGET/release/mrsd
[ -x "$BIN" ] || { echo "no mrsd produced" >&2; exit 1; }
if llvm-readelf -d "$BIN" 2>/dev/null | grep -q TEXTREL || readelf -d "$BIN" 2>/dev/null | grep -q TEXTREL; then
    echo "mrsd has text relocations: NetBSD will not run it" >&2; exit 1
fi
cp "$BIN" "$OUT/$NAME"
# mrsbright, the standalone backlight diagnostic, for the same target (out/mrsbright-<arch>); the
# image must not fall back to the amd64 one, which an i386 Mac cannot execute.
cargo +nightly build --release -Zbuild-std=std,panic_abort --target "$TARGET" -p mrs-client --bin mrsbright 2>&1 | tail -3 \
    && cp "${CARGO_TARGET_DIR:-$WORK/target}/$TARGET/release/mrsbright" "$OUT/mrsbright-${NAME#mrsd-}" || echo "(mrsbright not built for $TARGET)"
file "$OUT/$NAME" 2>/dev/null || true
ls -la "$OUT/$NAME"
echo "=== BUILD OK ==="
