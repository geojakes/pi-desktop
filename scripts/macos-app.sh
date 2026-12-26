#!/bin/sh
# Builds "Pi Desktop.app" in target/macos/, for Apple silicon.
# The app is signed ad hoc, not notarized: see TESTING.md for how to open it.
set -eu
cd "$(dirname "$0")/.."
# Named, because GitHub's Intel Macs build it too.
TARGET=aarch64-apple-darwin
cargo build --release --target "$TARGET" -p pi-desktop -p pi-host
APP="target/macos/Pi Desktop.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp "target/$TARGET/release/pi-desktop" "target/$TARGET/release/pi-host" "$APP/Contents/MacOS/"
VERSION=$(cargo pkgid -p pi-desktop | sed 's/.*[#@]//')
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Pi Desktop</string>
  <key>CFBundleDisplayName</key><string>Pi Desktop</string>
  <key>CFBundleIdentifier</key><string>dev.pi-desktop.app</string>
  <key>CFBundleExecutable</key><string>pi-desktop</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
if command -v codesign >/dev/null; then
  # From the inside out: the app's signature covers pi-host.
  codesign --force --sign - "$APP/Contents/MacOS/pi-host"
  codesign --force --sign - "$APP"
else
  echo "codesign not available; the app is unsigned"
fi
echo "Built $APP"
