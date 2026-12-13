#!/usr/bin/env bash
# Builds "Kajiki 設定.app" (the settings application) from settings-app/ and
# signs it ad hoc. scripts/bundle.sh puts it inside Kajiki.app.
#
#   scripts/build-settings-app.sh         # -> target/dist/Kajiki 設定.app (or $CARGO_TARGET_DIR/dist)
#   scripts/build-settings-app.sh --dev   # -> target/dist/Kajiki Dev 設定.app, for Kajiki Dev
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${CARGO_TARGET_DIR:-target}
if [ "${1:-}" = "--dev" ]; then
  NAME="Kajiki Dev"
  IME_ID=io.github.salmonshake.inputmethod.KajikiDev
else
  NAME="Kajiki"
  IME_ID=io.github.salmonshake.inputmethod.Kajiki
fi
APP="$TARGET/dist/$NAME 設定.app"
BUNDLE_ID=$IME_ID.Settings
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

# The macOS 27 SDK makes SwiftUI's @State a macro whose plugin ships only with
# Xcode; with the Command Line Tools, build against the macOS 26 SDK instead.
SDK26=/Library/Developer/CommandLineTools/SDKs/MacOSX26.sdk
if [ -z "${SDKROOT:-}" ] && [ -d "$SDK26" ] && ! xcode-select -p | grep -q Xcode.app; then
  export SDKROOT=$SDK26
fi

swift build -c release --package-path settings-app --product KajikiSettings
BIN=$(swift build -c release --package-path settings-app --show-bin-path)/KajikiSettings

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/KajikiSettings"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleName</key><string>$NAME 設定</string>
  <key>CFBundleDisplayName</key><string>$NAME 設定</string>
  <key>KajikiInputMethodID</key><string>$IME_ID</string>
  <key>KajikiDataName</key><string>$NAME</string>
  <key>CFBundleExecutable</key><string>KajikiSettings</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleDevelopmentRegion</key><string>ja</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
mkdir -p "$APP/Contents/Resources/ja.lproj" "$APP/Contents/Resources/en.lproj"
printf '"CFBundleName" = "%s 設定";\n"CFBundleDisplayName" = "%s 設定";\n' "$NAME" "$NAME" > "$APP/Contents/Resources/ja.lproj/InfoPlist.strings"
printf '"CFBundleName" = "%s Settings";\n"CFBundleDisplayName" = "%s Settings";\n' "$NAME" "$NAME" > "$APP/Contents/Resources/en.lproj/InfoPlist.strings"

plutil -lint "$APP/Contents/Info.plist" >/dev/null
# Hardened runtime: no injected libraries (DYLD_* variables), no debugger
# attach, library validation (only system frameworks are linked).
codesign --force --options runtime --sign - "$APP"
echo "built $APP"
