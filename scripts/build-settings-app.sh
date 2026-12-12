#!/usr/bin/env bash
# Builds "ReMozc 設定.app" (the settings application) from settings-app/ and
# signs it ad hoc. scripts/bundle.sh puts it inside ReMozc.app.
#
#   scripts/build-settings-app.sh   # -> target/dist/ReMozc 設定.app (or $CARGO_TARGET_DIR/dist)
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${CARGO_TARGET_DIR:-target}
APP="$TARGET/dist/ReMozc 設定.app"
BUNDLE_ID=dev.remozc.inputmethod.ReMozc.Settings
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

swift build -c release --package-path settings-app --product ReMozcSettings
BIN=$(swift build -c release --package-path settings-app --show-bin-path)/ReMozcSettings

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/ReMozcSettings"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleName</key><string>ReMozc 設定</string>
  <key>CFBundleDisplayName</key><string>ReMozc 設定</string>
  <key>CFBundleExecutable</key><string>ReMozcSettings</string>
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
printf '"CFBundleName" = "ReMozc 設定";\n"CFBundleDisplayName" = "ReMozc 設定";\n' > "$APP/Contents/Resources/ja.lproj/InfoPlist.strings"
printf '"CFBundleName" = "ReMozc Settings";\n"CFBundleDisplayName" = "ReMozc Settings";\n' > "$APP/Contents/Resources/en.lproj/InfoPlist.strings"

plutil -lint "$APP/Contents/Info.plist" >/dev/null
codesign --force --sign - "$APP"
echo "built $APP"
