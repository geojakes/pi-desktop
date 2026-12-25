#!/bin/sh
# Makes what the app in target/macos/ is updated with: an archive of it, and
# update.json, the signed note that running apps look for.
#
# Usage: scripts/macos-update.sh NOTES.txt
# UPDATE_PRIVATE_KEY signs the note, UPDATE_PUBLIC_KEY is the one in the app.
# `node scripts/update-note.mjs key` makes a pair.
set -eu
cd "$(dirname "$0")/.."
NOTES=$1
APP="target/macos/Pi Desktop.app"
VERSION=$(plutil -extract CFBundleShortVersionString raw "$APP/Contents/Info.plist")
# As this checkout says, not the app: see release.yml.
SYSTEM=$(sed -n 's/^export MACOSX_DEPLOYMENT_TARGET=//p' scripts/macos-app.sh)
NAME="Pi-Desktop-$VERSION-arm64.tar.gz"
# Without the files that Apple's tar adds for attributes.
COPYFILE_DISABLE=1 tar -czf "target/macos/$NAME" -C target/macos "Pi Desktop.app"
URL=https://github.com/geojakes/pi-desktop/releases/download/v$VERSION/$NAME
node scripts/update-note.mjs sign "$VERSION" "$SYSTEM" aarch64 \
  "target/macos/$NAME" "$URL" \
  < "$NOTES" > target/macos/update.json
echo "Made target/macos/$NAME and update.json"
