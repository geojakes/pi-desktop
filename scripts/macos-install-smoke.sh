#!/bin/sh
# Installs the app from its disk image as a user does, starts it, and has a
# chat in it.
#
# Usage: scripts/macos-install-smoke.sh DMG FAKE_PI SCREENSHOT.png
set -eu
cd "$(dirname "$0")/.."
DMG=$1
FAKE_PI=$(realpath "$2")
APP="/Applications/Pi Desktop.app"
[ ! -e "$APP" ] || { echo "$APP is there already"; exit 1; }
chmod +x "$FAKE_PI" "$(dirname "$FAKE_PI")/examples/say"

MOUNT=$(mktemp -d)
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$MOUNT" "$DMG"
[ "$(readlink "$MOUNT/Applications")" = /Applications ]
ditto "$MOUNT/Pi Desktop.app" "$APP"
hdiutil detach -quiet "$MOUNT"

codesign --verify --deep --strict "$APP"
value() { plutil -extract "$1" raw "$APP/Contents/Info.plist"; }
echo "version $(value CFBundleShortVersionString), needs macOS $(value LSMinimumSystemVersion), runs on $(sw_vers -productVersion)"
[ "$(value LSMinimumSystemVersion | cut -d. -f1)" = "$(sw_vers -productVersion | cut -d. -f1)" ] || {
  echo "this is not the oldest macOS that the app says it runs on"
  exit 1
}
[ -s "$APP/Contents/Resources/$(value CFBundleIconFile).icns" ]
grep -q "The syntax definitions" "$APP/Contents/Resources/Licences.txt"
for program in pi-desktop pi-host; do
  [ "$(lipo -archs "$APP/Contents/MacOS/$program")" = arm64 ]
done
./scripts/app-smoke.sh "$APP/Contents/MacOS/pi-desktop" "$FAKE_PI" "$3"
