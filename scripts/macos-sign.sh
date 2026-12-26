#!/bin/sh
# Signs "Pi Desktop.app" in target/macos/, in place of any signature it has.
#
# SIGN_IDENTITY names the certificate. Without it, the app is signed ad hoc.
set -eu
cd "$(dirname "$0")/.."
APP="target/macos/Pi Desktop.app"
if ! command -v codesign >/dev/null; then
  echo "codesign not available; the app is unsigned"
  exit 0
fi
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
