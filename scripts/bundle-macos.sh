#!/bin/sh
# Wrap the notepadpro binary in a macOS .app bundle.
#   scripts/bundle-macos.sh            # release build
#   scripts/bundle-macos.sh debug      # debug build
set -eu
cd "$(dirname "$0")/.."
PROFILE="${1:-release}"
if [ "$PROFILE" = "release" ]; then cargo build --release -p notepadpro; else cargo build -p notepadpro; fi
APP="target/$PROFILE/Sightframe.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$PROFILE/notepadpro" "$APP/Contents/MacOS/notepadpro"
# The icon, from app/assets/icon-1024.png (sips and iconutil come with macOS).
SET="$(mktemp -d)/Sightframe.iconset"
mkdir -p "$SET"
for s in 16 32 128 256 512; do
  sips -z $s $s app/assets/icon-1024.png --out "$SET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z $d $d app/assets/icon-1024.png --out "$SET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o "$APP/Contents/Resources/Sightframe.icns"
VERSION=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Sightframe</string>
  <key>CFBundleDisplayName</key><string>Sightframe</string>
  <key>CFBundleIdentifier</key><string>dev.notepadpro.app</string>
  <key>CFBundleExecutable</key><string>notepadpro</string>
  <key>CFBundleIconFile</key><string>Sightframe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Text and config files</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array><string>public.text</string><string>public.json</string><string>public.xml</string><string>public.data</string></array>
    </dict>
  </array>
</dict>
</plist>
PLIST
# Sign the whole bundle (ad hoc: no Apple certificate). The linker signs only
# the program inside, which leaves the bundle's signature invalid, and macOS
# then calls a downloaded copy "damaged" with no way to open it. Ad hoc, it
# says the developer cannot be verified and offers Open Anyway in System
# Settings ▸ Privacy & Security.
xattr -cr "$APP"
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
echo "Built $APP"
