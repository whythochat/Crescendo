#!/usr/bin/env bash
# Package the release binary into a double-clickable Crescendo.app bundle.
# Run `cargo build --release` first (or this script will do it for you).
set -euo pipefail

cd "$(dirname "$0")"
export PATH="/opt/homebrew/bin:$PATH"

APP="Crescendo.app"
BIN="target/release/crescendo"

if [[ ! -x "$BIN" ]]; then
  echo "Building release binary…"
  cargo build --release
fi

echo "Assembling ${APP}…"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/crescendo"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>            <string>Crescendo</string>
    <key>CFBundleDisplayName</key>     <string>Crescendo</string>
    <key>CFBundleIdentifier</key>      <string>com.crescendo.player</string>
    <key>CFBundleVersion</key>         <string>0.1.0</string>
    <key>CFBundleShortVersionString</key> <string>0.1.0</string>
    <key>CFBundleExecutable</key>      <string>crescendo</string>
    <key>CFBundlePackageType</key>     <string>APPL</string>
    <key>CFBundleIconFile</key>        <string>Crescendo</string>
    <key>NSHighResolutionCapable</key> <true/>
    <key>LSMinimumSystemVersion</key>  <string>11.0</string>
    <key>LSApplicationCategoryType</key> <string>public.app-category.music</string>
    <key>NSMicrophoneUsageDescription</key> <string>Dog Mode's optional "bark control" listens for a bark to play or pause.</string>
</dict>
</plist>
PLIST

# Optional icon: drop an .icns at assets/Crescendo.icns to embed it.
if [[ -f "assets/Crescendo.icns" ]]; then
  cp "assets/Crescendo.icns" "$APP/Contents/Resources/Crescendo.icns"
fi

# Ad-hoc codesign so Gatekeeper lets it run locally (no Developer ID needed).
codesign --force --deep --sign - "$APP" 2>/dev/null || \
  echo "note: codesign unavailable; you may need to right-click > Open the first time."

# macOS caches app icons by path, so a rebuilt bundle at the same path can keep
# showing the old icon. Touch it and re-register with Launch Services so Finder
# and the Dock pick up the current icon.
touch "$APP"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister"
[[ -x "$LSREGISTER" ]] && "$LSREGISTER" -f "$APP" 2>/dev/null || true

echo "Done → $PWD/$APP"
echo "Launch with: open $APP"
echo "(If the Dock still shows an old icon, run: killall Dock)"
