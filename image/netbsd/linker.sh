#!/bin/bash
# Linker wrapper for x86_64-unknown-netbsd cross-build
exec /usr/bin/clang --target=x86_64-unknown-netbsd --sysroot=/sysroot -fuse-ld=lld \
    -stdlib=libstdc++ -L/sysroot/usr/lib -L/sysroot/lib "$@"
