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
  <key>tsInputMethodCharacterRepertoireKey</key>
  <array><string>Hira</string><string>Kana</string><string>Hani</string><string>Latn</string></array>
  <key>ComponentInputModeDict</key>
  <dict>
    <key>tsVisibleInputModeOrderedArrayKey</key>
    <array>
      <string>com.apple.inputmethod.Japanese</string>
      <string>com.apple.inputmethod.Japanese.Katakana</string>
      <string>com.apple.inputmethod.Japanese.HalfWidthKana</string>
      <string>com.apple.inputmethod.Japanese.FullWidthRoman</string>
      <string>com.apple.inputmethod.Roman</string>
    </array>
    <key>tsInputModeListKey</key>
    <dict>
      <key>com.apple.inputmethod.Japanese</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Japanese</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeKeyEquivalentKey</key><string>J</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>1</integer>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.Katakana</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Katakana</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeKeyEquivalentKey</key><string>K</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>2</integer>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.HalfWidthKana</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.HalfWidthKana</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeKeyEquivalentKey</key><string>:</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>2</integer>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.FullWidthRoman</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.FullWidthRoman</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeKeyEquivalentKey</key><string>L</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>0</integer>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
      <key>com.apple.inputmethod.Roman</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Roman</string>
        <key>TISIntendedLanguage</key><string>en</string>
        <key>tsInputModeScriptKey</key><string>smRoman</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeKeyEquivalentKey</key><string>;</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>3</integer>
        <key>tsInputModeMenuIconFileKey</key><string>icon.tiff</string>
      </dict>
    </dict>
  </dict>
</dict>
</plist>
PLIST


# Input modes follow Mozc / Google Japanese Input: the tsInputModeListKey keys
# are Apple's standard input mode names (IMK passes them to
# setValue:forTag:client:), each mode is its own input source (fn switches
# between them), and Ctrl+Shift+J/K/:/L/; are the system's mode shortcuts.
# Display names for the input source list and the input menu, keyed by
# input source ID and by mode name.
mode_ids=("$BUNDLE_ID.Japanese" "$BUNDLE_ID.Katakana" "$BUNDLE_ID.HalfWidthKana" "$BUNDLE_ID.FullWidthRoman" "$BUNDLE_ID.Roman")
mode_keys=("com.apple.inputmethod.Japanese" "com.apple.inputmethod.Japanese.Katakana" "com.apple.inputmethod.Japanese.HalfWidthKana" "com.apple.inputmethod.Japanese.FullWidthRoman" "com.apple.inputmethod.Roman")
names_ja=("ひらがな (ReMozc)" "カタカナ (ReMozc)" "半角カナ (ReMozc)" "全角英字 (ReMozc)" "英字 (ReMozc)")
names_en=("Hiragana (ReMozc)" "Katakana (ReMozc)" "Half-width Katakana (ReMozc)" "Full-width Roman (ReMozc)" "Alphanumeric (ReMozc)")
for lang in ja en; do
  mkdir -p "$APP/Contents/Resources/$lang.lproj"
  out="$APP/Contents/Resources/$lang.lproj/InfoPlist.strings"
  printf '"CFBundleName" = "ReMozc";\n"CFBundleDisplayName" = "ReMozc";\n"%s" = "ReMozc";\n' "$BUNDLE_ID" > "$out"
  for i in 0 1 2 3 4; do
    if [ "$lang" = ja ]; then name=${names_ja[$i]}; else name=${names_en[$i]}; fi
    printf '"%s" = "%s";\n"%s" = "%s";\n' "${mode_ids[$i]}" "$name" "${mode_keys[$i]}" "$name" >> "$out"
  done
done

plutil -lint "$APP/Contents/Info.plist" "$APP"/Contents/Resources/*.lproj/InfoPlist.strings >/dev/null
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"
echo "built $APP"
