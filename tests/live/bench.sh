#!/bin/bash
# Smoothness of a live stream, both ends: plays motion.html full screen on the streamed display, in
# a throwaway Chrome, and prints what each side measured. Takes that display over for 50 s.
#   tests/live/bench.sh MAC root@SCREEN [ssh options for the screen]
# The Mac must be streaming to the screen. Uses the last display, which is the streamed one on
# a Mac with one monitor or none.
set -eu
MAC=$1 SCREEN=$2; shift 2
cd "$(dirname "$0")"
screen() { ssh -o BatchMode=yes "$@" "$SCREEN" 'grep -E "MRS 98|MRS 23. present|MRS 99" /var/log/mrsd.log'; }
at=$(ssh "$MAC" 'osascript -l JavaScript -' <<'JS'
ObjC.import("AppKit")
const s = $.NSScreen.screens, main = s.objectAtIndex(0).frame.size.height, last = s.objectAtIndex(s.count - 1).frame
last.origin.x + "," + (main - last.origin.y - last.size.height)
JS
)
ssh "$MAC" pgrep -q mrs-vdhost || { echo "$MAC is not streaming: turn the screen on first" >&2; exit 1; }
before=$(screen "$@" | wc -l)
ssh "$MAC" 'cat > /tmp/mrs-motion.html' <motion.html
ssh "$MAC" "open -g -na 'Google Chrome' --args --user-data-dir=/tmp/mrs-bench-chrome --no-first-run --no-default-browser-check \
    --disable-sync --window-position=$at --kiosk file:///tmp/mrs-motion.html"
sleep 25
[ -z "${SHOT:-}" ] || ssh "$MAC" 'screencapture -x /tmp/mrs-bench.png && cat /tmp/mrs-bench.png' >"$SHOT" || true
sleep 27
echo "== Mac: 0-15 s text scroll, 15-30 s picture, 30-45 s typing"
ssh "$MAC" "/usr/bin/log show --last 54s --info --style compact --predicate 'subsystem == \"mrs.pipe\"'" | grep fps | sed 's/.*\] \[/[/'
echo "== screen"
screen "$@" | tail -n +$((before + 1)) | cut -c13-20,40-
ssh "$MAC" 'pkill -f "user-data-dir=/tmp/mrs-bench-chrome"; sleep 1; rm -rf /tmp/mrs-bench-chrome /tmp/mrs-motion.html /tmp/mrs-bench.png' || true
