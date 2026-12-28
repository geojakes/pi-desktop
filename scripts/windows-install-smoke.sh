#!/bin/sh
# Installs the Windows app as a user does, checks that it works there, and
# removes it again. It replaces a Pi Desktop that is installed.
#
# Usage: scripts/windows-install-smoke.sh SETUP.exe FAKE_PI [SCREENSHOT.png]
set -eu
SETUP=$1
FAKE_PI=$2
SHOT=${3:-}
APP="$(cygpath -u "$LOCALAPPDATA")/Programs/Pi Desktop"
# Git Bash would take the options for paths.
quietly() { MSYS_NO_PATHCONV=1 "$@" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART; }

quietly "$SETUP"
for file in pi-desktop.exe pi-host.exe Licences.txt; do
  [ -s "$APP/$file" ] || { echo "$file is not installed"; exit 1; }
done
START="$(cygpath -u "$APPDATA")/Microsoft/Windows/Start Menu/Programs/Pi Desktop.lnk"
[ -f "$START" ] || { echo "it is not in the Start menu"; exit 1; }
"$(dirname "$0")/app-smoke.sh" "$APP/pi-desktop.exe" "$FAKE_PI" "$SHOT"
# A second time, as for a new version.
quietly "$SETUP"
[ -s "$APP/pi-desktop.exe" ] || { echo "installing it again removed it"; exit 1; }

# The uninstaller goes on in a copy of itself.
quietly "$APP/unins000.exe"
i=0
while [ -e "$APP" ] || [ -e "$START" ]; do
  i=$((i + 1))
  [ $i -lt 60 ] || { echo "something is left:"; ls -la "$APP"; exit 1; }
  sleep 0.5
done
echo "The app can be installed and removed."
