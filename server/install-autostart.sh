#!/bin/bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
label=com.macremotescreen.server
agent="$HOME/Library/LaunchAgents/$label.plist"
log_dir="$HOME/Library/Logs/macRemoteScreen"
app="$HOME/Applications/MacRemoteScreen Server.app"
app_binary="$app/Contents/MacOS/MacRemoteScreenServerHost"
payload_dir="$HOME/Library/Application Support/MacRemoteScreen"
payload_library="$payload_dir/libMRSServerPayload.dylib"
launcher_marker="$app/Contents/Resources/permanent-host-v2"

swift build --package-path "$here" -c release
library=$(swift build --package-path "$here" -c release --show-bin-path)/libMRSServerPayload.dylib
mkdir -p "$(dirname "$agent")" "$log_dir" "$payload_dir"
install -m 755 "$library" "$payload_library"

if [ ! -f "$launcher_marker" ]; then
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    clang "$here/Launcher/main.c" -o "$app_binary"
    cat > "$app/Contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>MacRemoteScreenServerHost</string>
  <key>CFBundleIdentifier</key><string>com.macremotescreen.server</string>
  <key>CFBundleName</key><string>MacRemoteScreen Server</string>
  <key>CFBundleDisplayName</key><string>MacRemoteScreen Server</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSBackgroundOnly</key><true/>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Streams this Mac's display to the MacRemoteScreen appliance.</string>
</dict>
</plist>
EOF
    touch "$launcher_marker"
    codesign --force --sign - --identifier "$label" "$app"
fi

cat > "$agent" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>$app_binary</string>
    <string>$payload_library</string>
    <string>--mode</string><string>capture</string>
    <string>--codec</string><string>h264</string>
    <string>--port</string><string>4918</string>
    <string>--width</string><string>1024</string>
    <string>--height</string><string>768</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>NSUnbufferedIO</key><string>YES</string>
  </dict>
  <key>StandardOutPath</key><string>$log_dir/server.log</string>
  <key>StandardErrorPath</key><string>$log_dir/server.log</string>
</dict>
</plist>
EOF

launchctl bootout "gui/$UID/$label" >/dev/null 2>&1 || true
for attempt in 1 2 3 4 5; do
    if launchctl bootstrap "gui/$UID" "$agent"; then
        break
    fi
    if [ "$attempt" -eq 5 ]; then
        echo "error: launchctl could not reload $label" >&2
        exit 1
    fi
    sleep 1
done
launchctl kickstart -k "gui/$UID/$label"

echo "Installed and started $label"
echo "App: $app"
echo "Log: $log_dir/server.log"
echo "If capture is blank, grant Screen Recording access to MacRemoteScreen Server in System Settings."
