#!/bin/bash
# Build MacRemoteScreen.app — the menu bar server app — from SwiftPM output.
set -euo pipefail
cd "$(dirname "$0")"

./x264.sh
swift build -c release --product mrs-server-app
swift build -c release --product mrs-vdhost

APP=build/MacRemoteScreen.app
# Shown in the menu, in Settings > General and in the diagnostics (AppVersion.swift).
BUILT=$(date '+%Y-%m-%d %H:%M')
COMMIT=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
[ -z "$(git status --porcelain -- . 2>/dev/null)" ] || COMMIT="$COMMIT+"
BIN=$(swift build -c release --show-bin-path)/mrs-server-app

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"

cp "$BIN" "$APP/Contents/MacOS/MacRemoteScreen"
# One virtual display per process: each screen gets its own helper (HostedVirtualDisplay).
cp "$(swift build -c release --show-bin-path)/mrs-vdhost" "$APP/Contents/MacOS/mrs-vdhost"

# Settings installs it into /Library when asked (MicDriverInstaller).
mkdir -p "$APP/Contents/Resources"
cp Icon/AppIcon.icns "$APP/Contents/Resources/"      # Icon/make-icon.swift
MicDriver/build.sh "$PWD/$APP/Contents/Resources"
# Settings > Other Macs: the packed stick (image/netbsd/storm/release.sh) and the firmware's recipe.
cp ../driver/firmware/recipe.json "$APP/Contents/Resources/firmware-recipe.json"
STICK=${MRS_STICK:-../image/netbsd/storm/out/release/MacRemoteScreen-stick.img}
if [ -f "$STICK.xz" ]; then
    cp "$STICK.xz" "$STICK.size" "$APP/Contents/Resources/"
else
    echo "note: no stick image at $STICK.xz; the app will not be able to write sticks"
fi

# And what Macs that start over the network get.
NET=$(dirname "$STICK")
if [ -f "$NET/netroot32.xz" ]; then
    mkdir -p "$APP/Contents/Resources/netboot"
    for f in netboot.efi netbsd.xz netbsd32.xz netroot.xz netroot32.xz; do cp "$NET/$f" "$APP/Contents/Resources/netboot/"; done
    # An iMac G3 loads these from its Open Firmware prompt.
    if [ -f "$NET/netbsd-g3.gz" ]; then
        cp "$NET/ofwboot.xcf" "$NET/netbsd-g3.gz" ../image/netbsd/storm/macppc/mrsnet.fth "$APP/Contents/Resources/netboot/"
    else
        echo "note: no netbsd-g3.gz in $NET; an iMac G3 will not be able to start from the app"
    fi
else
    echo "note: nothing to start over the network in $NET"
fi

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>MacRemoteScreen</string>
    <key>CFBundleIdentifier</key><string>hu.hidden.macremotescreen</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>CFBundleName</key><string>MacRemoteScreen</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${MRS_VERSION:-0.4.3}</string>
    <key>CFBundleVersion</key><string>4</string>
    <key>MRSBuildDate</key><string>$BUILT</string>
    <key>MRSCommit</key><string>$COMMIT</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>LSUIElement</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>MacRemoteScreen streams virtual display content to remote monitors on your network.</string>
</dict>
</plist>
EOF

echo "built: $APP"
echo "run:   open $APP   (then grant Screen Recording when prompted)"

# TCC keys the Screen Recording and Accessibility grants on the signature. Ad-hoc, that is the
# hash of this very build, so every update loses them; signed with a certificate it is the
# identifier plus the certificate, and the grants survive updates. Pick one once per checkout:
#   security find-identity -v -p codesigning
#   git config mrs.signIdentity <its SHA-1>
IDENTITY=${MRS_SIGN_IDENTITY:-$(git config mrs.signIdentity || echo -)}
[ "$IDENTITY" != - ] || echo "note: ad-hoc signature; macOS will ask for Screen Recording again after an update"
codesign --force --sign "$IDENTITY" --identifier hu.hidden.macremotescreen.vdhost "$APP/Contents/MacOS/mrs-vdhost"
codesign --force --sign "$IDENTITY" --identifier hu.hidden.macremotescreen "$APP"
echo "signed: $(codesign -dv --verbose=2 "$APP" 2>&1 | sed -n 's/^Identifier=//p')"

