#!/bin/bash
# Experimental: cross-build tailscaled for NetBSD (amd64, i386) on the build machine.
#
# Stock Tailscale does not build for NetBSD because its wireguard-go fork has no NetBSD files.
# pkgsrc's net/wireguard-go shows what is missing: two build tags in ipc/, a tun_netbsd.go that is a
# copy of tun_openbsd.go (pkgsrc `ln`s it in pre-patch) and one patch for NetBSD's multi-AF tun
# mode (pkgsrc-patch-tun_netbsd.go.diff). With those, tailscaled compiles for netbsd/amd64 and
# netbsd/386. NOT yet run on NetBSD: the router/DNS/route code paths are the open question.
#
#   scp pkgsrc-patch-tun_netbsd.go.diff builder:/tmp/p.diff-src   (as /tmp/patch-tun_tun__netbsd.go)
#   docker run --rm -v /tmp/patch-tun_tun__netbsd.go:/p.diff:ro -v $PWD/build.sh:/b.sh:ro -v mrs-netbsd-storm:/work -e OUT=/work/tailscale golang:latest bash /b.sh   # -> /work/tailscale/tailscaled-{amd64,386}
cd /tmp && git clone -q --depth 1 https://github.com/tailscale/tailscale /ts && cd /ts
go mod download github.com/tailscale/wireguard-go >/dev/null 2>&1
WG=$(go list -m -f {{.Dir}} github.com/tailscale/wireguard-go)
cp -r $WG /wg && chmod -R u+w /wg
sed -i 's#^//go:build linux || darwin || freebsd || openbsd$#//go:build linux || darwin || freebsd || openbsd || netbsd#' /wg/ipc/uapi_unix.go
sed -i 's#^//go:build darwin || freebsd || openbsd$#//go:build darwin || freebsd || openbsd || netbsd#' /wg/ipc/uapi_bsd.go
sed -i 's#^//go:build freebsd || openbsd || darwin$#//go:build freebsd || openbsd || darwin || netbsd#' /wg/tun/tun_bsd.go
cd /wg/tun && cp tun_openbsd.go tun_netbsd.go && cd /wg && git init -q . && git apply -p0 --unsafe-paths /p.diff
cd /ts && go mod edit -replace github.com/tailscale/wireguard-go=/wg
mkdir -p "${OUT:-/out}"
# ts_include_cli: one binary, `tailscale` is a symlink to it. -s -w: no symbols/DWARF.
for g in amd64 386; do echo == $g; GOOS=netbsd GOARCH=$g CGO_ENABLED=0 go build -tags ts_include_cli -ldflags "-s -w" -o "${OUT:-/out}/tailscaled-$g" ./cmd/tailscaled 2>&1 | grep -v downloading | head -40; done
ls -la "${OUT:-/out}"
