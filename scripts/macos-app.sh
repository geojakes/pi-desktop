#!/bin/sh
# Builds "Pi Desktop.app" (phase 0 test app) in target/macos/.
# The app is signed ad hoc, not notarized: see TESTING.md for how to open it.
set -eu
cd "$(dirname "$0")/.."
cargo build --release -p pi-desktop
APP="target/macos/Pi Desktop.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp target/release/pi-desktop "$APP/Contents/MacOS/pi-desktop"
VERSION=$(cargo pkgid -p pi-desktop | sed 's/.*[#@]//')
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Pi Desktop</string>
  <key>CFBundleDisplayName</key><string>Pi Desktop</string>
  <key>CFBundleIdentifier</key><string>dev.pi-desktop.test-app</string>
  <key>CFBundleExecutable</key><string>pi-desktop</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - "$APP" 2>/dev/null || echo "codesign not available; the app is unsigned"
echo "Built $APP"
