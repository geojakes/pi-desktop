#!/bin/sh
# Has Apple check a signed app or disk image, and attaches Apple's answer to
# it, so that a Mac without network opens it too.
#
# Usage: scripts/macos-notarize.sh "Pi Desktop.app" | FILE.dmg
# NOTARY_KEY is the file of an App Store Connect API key, NOTARY_KEY_ID and
# NOTARY_ISSUER belong to it.
set -eu
WHAT=$1
SENT=$WHAT
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
if [ -d "$WHAT" ]; then
  SENT="$DIR/app.zip"
  ditto -c -k --keepParent "$WHAT" "$SENT"
fi
notary() { xcrun notarytool "$@" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER"; }
notary submit "$SENT" --wait --timeout 2h --output-format json > "$DIR/answer.json"
cat "$DIR/answer.json"
if [ "$(plutil -extract status raw "$DIR/answer.json")" != Accepted ]; then
  notary log "$(plutil -extract id raw "$DIR/answer.json")"
  exit 1
fi
xcrun stapler staple "$WHAT"
