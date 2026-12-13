#!/bin/sh
# Pack the app bundle (scripts/bundle-macos.sh) into a disk image to download:
# the app and a shortcut to Applications to drag it onto.
#   scripts/dmg-macos.sh [out.dmg]       # default Sightframe-macos.dmg
# Compressed with LZMA (ULMO): about a third smaller than a zip or the usual
# LZFSE image (10.5 MB against 14.9 MB for 0.1.1). It opens on macOS 10.15 and
# later; the app needs 12.
set -eu
cd "$(dirname "$0")/.."
OUT="${1:-Sightframe-macos.dmg}"
APP=target/release/Sightframe.app
[ -d "$APP" ] || { echo "No $APP: run scripts/bundle-macos.sh release first." >&2; exit 1; }
codesign --verify --strict "$APP"
rm -rf target/dmg-stage
mkdir -p target/dmg-stage
ditto "$APP" target/dmg-stage/Sightframe.app
ln -s /Applications target/dmg-stage/Applications
hdiutil create -quiet -volname Sightframe -srcfolder target/dmg-stage -format ULMO -ov "$OUT"
rm -rf target/dmg-stage
hdiutil verify -quiet "$OUT"
echo "Built $OUT ($(du -h "$OUT" | cut -f1))"
