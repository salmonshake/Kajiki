#!/usr/bin/env bash
# Builds ReMozc.app (the input method) with its candidate-window helper and the
# dictionary, and signs it ad hoc. Does not install; see scripts/install.sh.
#
#   scripts/bundle.sh            # -> target/dist/ReMozc.app (or $CARGO_TARGET_DIR/dist)
#
# Needs data/mozc/remozc.dic (see README).
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${CARGO_TARGET_DIR:-target}
DIC=${REMOZC_DIC:-data/mozc/remozc.dic}
APP=$TARGET/dist/ReMozc.app
HELPER=$APP/Contents/Helpers/ReMozcCandidates.app
BUNDLE_ID=dev.remozc.inputmethod.ReMozc
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

[ -f "$DIC" ] || { echo "missing dictionary: $DIC" >&2; exit 1; }

cargo build --release -p ime-bridge
cargo build --release -p ime-ui --bin remozc-candidates

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$HELPER/Contents/MacOS"
cp "$TARGET/release/ime-bridge" "$APP/Contents/MacOS/"
cp "$TARGET/release/remozc-candidates" "$HELPER/Contents/MacOS/"
cp "$DIC" "$APP/Contents/Resources/remozc.dic"
swift scripts/make-icon.swift "$APP/Contents/Resources/icon.tiff"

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

cat > "$HELPER/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.remozc.ReMozcCandidates</string>
  <key>CFBundleName</key><string>ReMozcCandidates</string>
  <key>CFBundleExecutable</key><string>remozc-candidates</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
</dict>
</plist>
PLIST

# Display names for the input source list and the input menu (without them
# macOS shows the raw input-mode ID).
for lang in ja en; do
  mkdir -p "$APP/Contents/Resources/$lang.lproj"
  printf '"CFBundleName" = "ReMozc";\n"CFBundleDisplayName" = "ReMozc";\n"%s.Japanese" = "ReMozc";\n"%s" = "ReMozc";\n' \
    "$BUNDLE_ID" "$BUNDLE_ID" > "$APP/Contents/Resources/$lang.lproj/InfoPlist.strings"
done

plutil -lint "$APP/Contents/Info.plist" "$HELPER/Contents/Info.plist" "$APP"/Contents/Resources/*.lproj/InfoPlist.strings >/dev/null
# Sign inside out: the helper first, then the app around it.
codesign --force --sign - "$HELPER"
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"
echo "built $APP"
