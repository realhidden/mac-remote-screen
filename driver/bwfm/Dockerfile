FROM ubuntu:24.04

# Build environment for a NetBSD kernel (build-kernel.sh). The kernel is built
# from a NetBSD source tree with that tree's own nbmake and cross-compiler.
ENV DEBIAN_FRONTEND=noninteractive

# No "locales" package: its locale-gen step hangs indefinitely in this
# container, which is what wedged the first build. glibc has C.UTF-8 built in,
# which is all build.sh needs.
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential bison flex m4 gawk make git ca-certificates curl \
    xz-utils zlib1g-dev libgmp-dev libmpfr-dev libmpc-dev \
    python3 rsync \
    && rm -rf /var/lib/apt/lists/*

ENV LANG=C.UTF-8
ENV LC_ALL=C.UTF-8

ENV NETBSD_BRANCH=netbsd-11
WORKDIR /work
CMD ["bash"]
