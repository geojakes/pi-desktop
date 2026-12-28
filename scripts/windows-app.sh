#!/bin/sh
# Builds the installer of the Windows app in target/windows/, for x64. Run it
# in Git Bash, with Inno Setup 6 installed.
#
# Nothing is signed, so Windows warns about it: see TESTING.md.
set -eu
cd "$(dirname "$0")/.."
ISCC=${ISCC:-"/c/Program Files (x86)/Inno Setup 6/ISCC.exe"}
[ -f "$ISCC" ] || { echo "there is no $ISCC: install Inno Setup 6, or set ISCC"; exit 1; }
PI_DESKTOP_BUILD=$(git rev-parse --short HEAD)
export PI_DESKTOP_BUILD
TARGET=x86_64-pc-windows-msvc
# With Microsoft's C library inside, which not every PC has.
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-feature=+crt-static"
cargo build --release --target "$TARGET" -p pi-desktop -p pi-host
OUT=target/windows
rm -rf "$OUT"
mkdir -p "$OUT/app"
cp "target/$TARGET/release/pi-desktop.exe" "target/$TARGET/release/pi-host.exe" "$OUT/app/"
node scripts/licences.mjs "$OUT/app/Licences.txt" "$TARGET"
VERSION=$(cargo pkgid -p pi-desktop | sed 's/.*[#@]//')
# Git Bash would take the options for paths.
MSYS_NO_PATHCONV=1 "$ISCC" /Qp "/DVersion=$VERSION" "/DApp=$(cygpath -w "$PWD/$OUT/app")" scripts/windows-installer.iss
echo "Built $OUT/Pi-Desktop-$VERSION-setup.exe"
