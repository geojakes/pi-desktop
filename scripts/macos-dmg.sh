#!/bin/sh
# Puts "Pi Desktop.app" from target/macos/ in a disk image beside it, and
# prints the path of the image.
#
# SIGN_IDENTITY names the certificate to sign with, if any.
set -eu
cd "$(dirname "$0")/../target/macos"
VERSION=$(plutil -extract CFBundleShortVersionString raw "Pi Desktop.app/Contents/Info.plist")
DMG="Pi-Desktop-$VERSION-arm64.dmg"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
ditto "Pi Desktop.app" "$STAGE/Pi Desktop.app"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -ov -volname "Pi Desktop" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG"
[ -z "${SIGN_IDENTITY:-}" ] || codesign --force --timestamp --sign "$SIGN_IDENTITY" "$DMG"
echo "$PWD/$DMG"
