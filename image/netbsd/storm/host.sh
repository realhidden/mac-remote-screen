# Where NetBSD things are built: a Linux machine with docker, reached over ssh as a user who may
# use it. Sourced by the build scripts, from anywhere in the repo. Set it once per checkout:
#
#   git config mrs.buildHost root@builder     or STORM=...; "local": this machine
#   git config mrs.buildDir /srv/mrs-image    or STORM_DIR=... (this is the default)
HOST=${STORM:-$(git config mrs.buildHost || true)}
[ -n "$HOST" ] || { echo "no build machine: git config mrs.buildHost root@builder (or local)" >&2; exit 1; }
J=${STORM_DIR:-$(git config mrs.buildDir || echo /srv/mrs-image)}
VOL=/var/lib/docker/volumes/mrs-netbsd-storm/_data
if [ "$HOST" = local ]; then
    on() { bash -c "$1"; }
    AT=
else
    on() { ssh "$HOST" "$1"; }
    AT=$HOST:
fi
