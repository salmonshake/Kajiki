#!/usr/bin/env bash
# Builds ReMozc.app (the input method) with the dictionary and signs it ad
# hoc. Does not install; see scripts/install.sh.
#
#   scripts/bundle.sh            # -> target/dist/ReMozc.app (or $CARGO_TARGET_DIR/dist)
#
# Needs data/mozc/remozc.dic (see README).
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${CARGO_TARGET_DIR:-target}
DIC=${REMOZC_DIC:-data/mozc/remozc.dic}
APP=$TARGET/dist/ReMozc.app
BUNDLE_ID=dev.remozc.inputmethod.ReMozc
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

[ -f "$DIC" ] || { echo "missing dictionary: $DIC" >&2; exit 1; }

cargo build --release -p ime-bridge

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$TARGET/release/ime-bridge" "$APP/Contents/MacOS/"
cp "$DIC" "$APP/Contents/Resources/remozc.dic"
# The dictionary carries statistics from Tatoeba (CC-BY 2.0 FR) and Wikipedia
# (CC BY-SA 4.0): ship the attribution.
cp data/tuning/ATTRIBUTION.md "$APP/Contents/Resources/ATTRIBUTION.md"
swift scripts/make-icon.swift "$APP/Contents/Resources/icon.tiff"
# The settings application, opened from the input menu ("ReMozc の設定…").
scripts/build-settings-app.sh
cp -R "$TARGET/dist/ReMozc 設定.app" "$APP/Contents/Resources/"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleName</key><string>ReMozc</string>
  <key>CFBundleDisplayName</key><string>ReMozc</string>
  <key>CFBundleExecutable</key><string>ime-bridge</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>LSBackgroundOnly</key><true/>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>InputMethodConnectionName</key><string>${BUNDLE_ID}_Connection</string>
  <key>InputMethodServerControllerClass</key><string>ReMozcInputController</string>
  <key>TISInputSourceID</key><string>$BUNDLE_ID</string>
  <key>TISIntendedLanguage</key><string>ja</string>
  <key>tsInputMethodIconFileKey</key><string>icon.tiff</string>
  <key>ComponentInputModeDict</key>
  <dict>
    <key>tsVisibleInputModeOrderedArrayKey</key>
    <array><string>$BUNDLE_ID.Japanese</string></array>
    <key>tsInputModeListKey</key>
    <dict>
      <key>$BUNDLE_ID.Japanese</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Japanese</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
    </dict>
  </dict>
</dict>
</plist>
PLIST


# Display names for the input source list and the input menu (without them
# macOS shows the raw input-mode ID). One input mode only: macOS greys out a
# third-party input method whose extra modes are listed as separate input
# sources, so katakana / full-width / alphanumeric are switched inside ReMozc
# (Ctrl+Shift+J/K/L/;/', Eisu/Kana) and fn toggles between ABC and ReMozc.
for lang in ja en; do
  mkdir -p "$APP/Contents/Resources/$lang.lproj"
  printf '"CFBundleName" = "ReMozc";\n"CFBundleDisplayName" = "ReMozc";\n"%s.Japanese" = "ReMozc";\n"%s" = "ReMozc";\n' \
    "$BUNDLE_ID" "$BUNDLE_ID" > "$APP/Contents/Resources/$lang.lproj/InfoPlist.strings"
done

plutil -lint "$APP/Contents/Info.plist" "$APP"/Contents/Resources/*.lproj/InfoPlist.strings >/dev/null
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"
echo "built $APP"
