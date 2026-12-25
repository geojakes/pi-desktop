#!/bin/sh
# Updates the real app from a web server on this computer: it finds the new
# version, downloads and checks it, takes its place and starts again.
#
# Usage: scripts/update-smoke.sh FAKE_PI
# Needs a screen, python3, node and curl. On a Mac only for CI: macOS starts the new
# app without the variables that keep it away from the user's own sessions,
# so they are set for the whole login.
set -eu
FAKE_PI=$1
cd "$(dirname "$0")/.."
MAC=
[ "$(uname)" != Darwin ] || MAC=1
[ -z "$MAC" ] || [ -n "${CI:-}" ] || { echo "only for CI on a Mac"; exit 1; }
DIR=$(mktemp -d /tmp/pi-update-XXXXXX)
DIR=$(cd "$DIR" && pwd -P)
export PI_DESKTOP_HOME="$DIR/home" PI_BIN="$FAKE_PI"
APP="$DIR/apps/Pi Desktop.app"
SERVER=

running() { pgrep -f "^$APP/Contents/MacOS/pi-desktop"; }
finish() {
  status=$?
  for pid in $(running) $SERVER $(cat "$PI_DESKTOP_HOME/host.lock"); do kill "$pid" || true; done
  if [ -n "$MAC" ]; then
    launchctl unsetenv PI_DESKTOP_HOME
    launchctl unsetenv PI_BIN
  fi
  if [ $status -ne 0 ]; then
    for log in app.log web.log home/app.log home/pi-host.log; do echo "--- $log"; cat "$DIR/$log" || true; done
  fi
  rm -rf "$DIR"
}
trap finish EXIT
wait_for() {
  what=$1; shift
  i=0
  until "$@"; do
    i=$((i + 1))
    [ $i -lt 240 ] || { echo "timed out waiting: $what"; exit 1; }
    sleep 0.5
  done
}

node scripts/update-note.mjs key > "$DIR/keys"
UPDATE_PRIVATE_KEY=$(sed -n 's/^private.*: //p' "$DIR/keys")
UPDATE_PUBLIC_KEY=$(sed -n 's/^public.*: //p' "$DIR/keys")
export UPDATE_PRIVATE_KEY UPDATE_PUBLIC_KEY

mkdir "$DIR/web" "$DIR/project"
python3 -u -c '
import functools, http.server, sys
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
print(server.server_port, flush=True)
server.serve_forever()' "$DIR/web" > "$DIR/port" 2> "$DIR/web.log" &
SERVER=$!
wait_for "the web server" [ -s "$DIR/port" ]
FEED="http://127.0.0.1:$(cat "$DIR/port")"

# The two differ in what they say of themselves, and in a file.
PI_DESKTOP_UPDATE_KEY=$UPDATE_PUBLIC_KEY PI_DESKTOP_UPDATE_FEED="$FEED/update.json" \
  cargo build -q -p pi-desktop -p pi-host
bundle() {
  mkdir -p "$1/Contents/MacOS" "$1/Contents/Resources"
  cp target/debug/pi-desktop target/debug/pi-host "$1/Contents/MacOS/"
  echo "$2" > "$1/Contents/Resources/version"
  cat > "$1/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Pi Desktop</string>
  <key>CFBundleIdentifier</key><string>dev.pi-desktop.update-test</string>
  <key>CFBundleExecutable</key><string>pi-desktop</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$2</string>
</dict>
</plist>
PLIST
  if [ -n "$MAC" ]; then
    codesign --force --sign - "$1/Contents/MacOS/pi-host"
    codesign --force --sign - "$1"
  fi
}
bundle "$APP" 0.1.0
bundle "$DIR/new/Pi Desktop.app" 99.0.0
COPYFILE_DISABLE=1 tar -czf "$DIR/web/app.tar.gz" -C "$DIR/new" "Pi Desktop.app"
ARCH=$(rustc -vV | sed -n 's/^host: \([^-]*\).*/\1/p')
echo "A test." | node scripts/update-note.mjs \
  sign 99.0.0 1.0 "$ARCH" "$DIR/web/app.tar.gz" "$FEED/app.tar.gz" > "$DIR/web/update.json"

if [ -n "$MAC" ]; then
  launchctl setenv PI_DESKTOP_HOME "$PI_DESKTOP_HOME"
  launchctl setenv PI_BIN "$PI_BIN"
fi
PI_DESKTOP_AGREE_TO_UPDATES=1 "$APP/Contents/MacOS/pi-desktop" "$DIR/project" > "$DIR/app.log" 2>&1 &
OLD=$!
new_version() { [ "$(cat "$APP/Contents/Resources/version")" = 99.0.0 ]; }
wait_for "the new version in the place of the old one" new_version
restarted() { running | grep -qvx "$OLD"; }
wait_for "the new version to start" restarted
connections() { [ "$(grep -c "client \"app-.* connected" "$PI_DESKTOP_HOME/pi-host.log")" -ge 2 ]; }
wait_for "the new version to open the session" connections
[ "$(curl -sS --unix-socket "$PI_DESKTOP_HOME/host.sock" http://pi-host/sessions | grep -o '"createdAt"' | wc -l)" -eq 1 ] ||
  { echo "the new version made another session"; exit 1; }
[ -z "$MAC" ] || codesign --verify --deep --strict "$APP"
echo "The app updates itself."
