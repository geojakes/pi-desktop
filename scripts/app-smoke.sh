#!/bin/sh
# Starts the app the way a user does, and checks that it works with its host:
#   - it starts pi-host and makes a session in the folder it is given;
#   - Pi answers a prompt in it;
#   - pi-host and the session outlive the app;
#   - started again, the app opens that session and does not make another;
#   - a crash is in the app's own log, and the next start knows of it;
#   - on Windows, its window is all on the screen, a second start shows it, and
#     the app also starts without a Pi.
#
# Usage: scripts/app-smoke.sh APP_PROGRAM FAKE_PI [SCREENSHOT.png]
# FAKE_PI has `examples/say` of crates/session beside it, as cargo puts it.
# Needs a screen (on Linux: run it under xvfb-run) and curl. On Windows, run it
# in Git Bash.
set -eu
APP=$1
FAKE_PI=$2
SHOT=${3:-}
SAY="$(dirname "$FAKE_PI")/examples/say"
HERE=$(cd "$(dirname "$0")" && pwd)
SYSTEM=$(uname)
case $SYSTEM in MINGW* | MSYS*) SYSTEM=Windows ;; esac
for program in "$FAKE_PI" "$SAY"; do
  [ -x "$program" ] || { echo "there is no $program"; exit 1; }
done
DIR=$(mktemp -d /tmp/pi-smoke-XXXXXX)
DIR=$(cd "$DIR" && pwd -P)
if [ $SYSTEM = Windows ]; then
  # Names that Windows and Git Bash both read.
  DIR=$(cygpath -ml "$DIR")
  FAKE_PI="$(cygpath -ml "${FAKE_PI%.exe}.exe")"
fi
# Again and again, because the app also asks things that the recording has last.
export FAKE_PI_LOOP=1
export PI_DESKTOP_HOME="$DIR/home" PI_BIN="$FAKE_PI"
mkdir "$DIR/project"
PID=

# The pi-host that runs. On Windows, nobody else can read the lock.
host_pid() {
  if [ $SYSTEM = Windows ]; then cat "$PI_DESKTOP_HOME/host.pid"; else cat "$PI_DESKTOP_HOME/host.lock"; fi
}
end_host() {
  if [ $SYSTEM = Windows ]; then taskkill //F //T //PID "$(host_pid)" >/dev/null; else kill "$(host_pid)"; fi
}
powershell_script() {
  powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/windows-desktop.ps1")" "$@"
}
picture() {
  case $SYSTEM in
    Darwin) screencapture -x "$SHOT" ;;
    Windows) powershell_script picture "$(cygpath -w "$SHOT")" ;;
    *) import -window root "$SHOT" ;;
  esac
}

finish() {
  status=$?
  # Where a Mac app hangs that says nothing.
  if [ $status -ne 0 ] && [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null && [ $SYSTEM != Linux ]; then
    [ -z "$SHOT" ] || picture || true
  fi
  if [ $status -ne 0 ] && [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null && [ $SYSTEM = Darwin ]; then
    sample "$PID" 3 -file "$DIR/sample.txt" >/dev/null 2>&1 || true
    echo "--- what the app is doing"; head -n 400 "$DIR/sample.txt" || true
  fi
  [ -z "$PID" ] || kill "$PID" 2>/dev/null || true
  [ ! -f "$PI_DESKTOP_HOME/host.lock" ] || end_host || true
  if [ $status -ne 0 ]; then
    echo "--- app"; cat "$DIR/app.log" || true
    echo "--- app, without anybody to tell"; cat "$PI_DESKTOP_HOME/app.log" || true
    echo "--- host"; cat "$PI_DESKTOP_HOME/pi-host.log" || true
  fi
  rm -rf "$DIR"
}
trap finish EXIT

sessions() {
  curl -sS --unix-socket "$PI_DESKTOP_HOME/host.sock" http://pi-host/sessions 2>/dev/null
}

# Waits up to a minute for a command to succeed.
wait_for() {
  what=$1; shift
  i=0
  until "$@"; do
    i=$((i + 1))
    [ $i -lt 120 ] || { echo "timed out waiting: $what"; exit 1; }
    kill -0 "$PID" 2>/dev/null || { echo "the app has quit, waiting: $what"; exit 1; }
    sleep 0.5
  done
}

one_session() { [ "$(sessions | grep -o '"createdAt"' | wc -l)" -eq 1 ]; }
connected() { [ "$(grep -c "client \"app-.* connected" "$PI_DESKTOP_HOME/pi-host.log")" -ge "$1" ]; }

start() { "$APP" "$@" >>"$DIR/app.log" 2>&1 & PID=$!; }
stop() { kill "$PID"; wait "$PID" 2>/dev/null || true; }

start "$DIR/project"
wait_for "a session" one_session
finds_pi() { curl -sS --unix-socket "$PI_DESKTOP_HOME/host.sock" http://pi-host/host/pi | grep -q '"ok":true'; }
finds_pi || { echo "pi-host does not find Pi"; exit 1; }
wait_for "the app to open it" connected 1
"$SAY" "$PI_DESKTOP_HOME/host.sock" "Say hello" "running against a mock model"
stop
one_session || { echo "the session is gone with the app"; exit 1; }
HOST=$(host_pid)

start
wait_for "the app to open the session again" connected 2
one_session || { echo "the app made another session"; exit 1; }
[ "$HOST" = "$(host_pid)" ] || { echo "the app replaced its own host"; exit 1; }
if [ $SYSTEM = Windows ]; then
  WINDOW=$(cat "/proc/$PID/winpid")
  powershell_script inside "$WINDOW"
  # As from the Start menu, where a click starts the program again.
  powershell_script minimize "$WINDOW"
  timeout 30 "$APP" || { echo "the second app does not end by itself"; exit 1; }
  powershell_script shown "$WINDOW"
fi
if [ -n "$SHOT" ]; then
  sleep 2
  picture || echo "no screenshot"
fi
stop
[ ! -e "$PI_DESKTOP_HOME/app.crashed" ] || { echo "quitting counts as a crash"; exit 1; }

# As the system starts it, with nowhere to write to.
"$APP" >/dev/null 2>&1 & PID=$!
wait_for "the app to open the session" connected 3
if [ $SYSTEM = Windows ]; then
  powershell_script crash "$(cat "/proc/$PID/winpid")"
  CRASH=0xc0000005
else
  kill -SEGV "$PID"
  CRASH=SIGSEGV
fi
wait "$PID" 2>/dev/null || true
grep -q "^20[-0-9]*T[:0-9]*Z pi-desktop: crashed: $CRASH\$" "$PI_DESKTOP_HOME/app.log" || { echo "the crash is not in the log"; exit 1; }
[ -e "$PI_DESKTOP_HOME/app.crashed" ] || { echo "the crash left no mark"; exit 1; }
start
wait_for "the app to open the session" connected 4
[ ! -e "$PI_DESKTOP_HOME/app.crashed" ] || { echo "the mark of the crash stays"; exit 1; }
stop

# What a new user sees who has no Pi yet.
no_pi() { curl -sS --unix-socket "$PI_DESKTOP_HOME/host.sock" http://pi-host/host/pi 2>/dev/null | grep -q '"ok":false'; }
if [ $SYSTEM = Windows ]; then
  end_host
  unset PI_BIN
  export PI_DESKTOP_HOME="$DIR/new"
  start
  wait_for "pi-host to say that there is no Pi" no_pi
  if [ -n "$SHOT" ]; then
    # To the front.
    timeout 30 "$APP" || true
    sleep 3
    SHOT="${SHOT%.png}-without-pi.png"
    picture || echo "no screenshot"
  fi
  stop
fi
echo "The app works with its host."
