#!/bin/sh
# Tests this version with the pi-host of the release before it: an update
# leaves that one running for as long as a session works.
#
# Needs the tags of the repository, and `npm ci` in protocol/recorder.
set -eu
cd "$(dirname "$0")/.."
# Before the first release there is only what the app was then.
PREVIOUS=$(git tag --list 'v*' --merged HEAD --no-contains HEAD --sort=-version:refname | head -n 1)
PREVIOUS=${PREVIOUS:-cf399bce160b9a1f93440d8d93199f2fffae99c5}
echo "the release before: $PREVIOUS"
DIR="$PWD/target/previous"
rm -rf "$DIR/source"
mkdir -p "$DIR/source"
git archive "$PREVIOUS" | tar -x -C "$DIR/source"
CARGO_TARGET_DIR="$DIR/target" cargo build --manifest-path "$DIR/source/Cargo.toml" -p pi-host
PREVIOUS_PI_HOST="$DIR/target/debug/pi-host" cargo test -p pi-host --test previous -- --ignored
