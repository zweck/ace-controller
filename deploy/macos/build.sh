#!/usr/bin/env bash
# Called by deploy/package.sh from the root of a native Mac checkout.
set -euo pipefail
binary=$1
contents="$2/ACE.app/Contents"
icons="$2/../ACE.iconset"
mkdir -p "$contents/MacOS" "$contents/Resources" "$icons"
version=$("$binary" --version | awk '{print $2}')
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
sed "s/@VERSION@/$version/g" deploy/macos/Info.plist > "$contents/Info.plist"
plutil -lint "$contents/Info.plist"

for size in 16 32 128 256 512; do
  sips -z "$size" "$size" web/icon.png --out "$icons/icon_${size}x${size}.png" >/dev/null
  sips -z "$((size*2))" "$((size*2))" web/icon.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$contents/Resources/ACE.icns" "$icons"

xcrun swiftc -parse-as-library -target "$(uname -m)-apple-macosx13.0" -O deploy/macos/Launcher.swift -o "$contents/MacOS/AceLauncher"
xcrun swiftc -parse-as-library -target "$(uname -m)-apple-macosx13.0" -O \
  deploy/macos/ScreenHandoffHelper.swift -o "$contents/MacOS/AceScreenHandoff" \
  -framework ScreenCaptureKit -framework CoreGraphics -framework ImageIO \
  -framework UniformTypeIdentifiers -framework ApplicationServices -framework AppKit \
  -framework CoreImage -framework CoreMedia -framework CoreVideo
install -m755 "$binary" "$contents/MacOS/ace"
install -m644 LICENSE-MIT LICENSE-APACHE web/vendor/{markdown-it,xterm}.LICENSE "$contents/Resources/"
codesign --force --sign - "$contents/MacOS/AceScreenHandoff"
codesign --force --sign - "$contents/MacOS/ace"
codesign --force --sign - "$2/ACE.app"
codesign --verify --deep --strict "$2/ACE.app"
# Keep the command line and Terminal launcher usable after extraction.
ln -s ACE.app/Contents/MacOS/ace "$2/ace"
