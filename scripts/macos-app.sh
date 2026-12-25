#!/bin/sh
# Builds "Pi Desktop.app" in target/macos/, for Apple silicon.
#
# SIGN_IDENTITY names the certificate to sign with. Without it the app is
# signed ad hoc, and not notarized: see TESTING.md for how to open it.
set -eu
cd "$(dirname "$0")/.."
# The oldest macOS that CI tests the app on.
export MACOSX_DEPLOYMENT_TARGET=15.0
PI_DESKTOP_BUILD=$(git rev-parse --short HEAD)
export PI_DESKTOP_BUILD
# Named, because GitHub's Intel Macs build it too.
TARGET=aarch64-apple-darwin
cargo build --release --target "$TARGET" -p pi-desktop -p pi-host
APP="target/macos/Pi Desktop.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$TARGET/release/pi-desktop" "target/$TARGET/release/pi-host" "$APP/Contents/MacOS/"
cp assets/icon.icns "$APP/Contents/Resources/"
node scripts/licences.mjs "$APP/Contents/Resources/Licences.txt"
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
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHumanReadableCopyright</key><string>Open source under the MIT licence</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
if command -v codesign >/dev/null; then
  sign() {
    if [ -n "${SIGN_IDENTITY:-}" ]; then
      # What notarization asks for.
      codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$@"
    else
      codesign --force --sign - "$@"
    fi
  }
  # From the inside out: the app's signature covers pi-host.
  sign --identifier dev.pi-desktop.host "$APP/Contents/MacOS/pi-host"
  sign "$APP"
else
  echo "codesign not available; the app is unsigned"
fi
echo "Built $APP"
