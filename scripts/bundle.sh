#!/usr/bin/env bash
# Builds Kajiki.app (the input method) with the dictionary and signs it ad
# hoc. Does not install; see scripts/install.sh.
#
#   scripts/bundle.sh            # -> target/dist/Kajiki.app (or $CARGO_TARGET_DIR/dist)
#   scripts/bundle.sh --dev      # -> target/dist/Kajiki Dev.app: the development build,
#                                #    a separate input source with its own learning
#                                #    history, settings, logs and keychain key
#   scripts/bundle.sh --dev --profiling
#                                # -> Kajiki Dev.app that Instruments, heap, vmmap and leaks
#                                #    can attach to (get-task-allow). Any program running as
#                                #    you can then read its memory, typed text included: build
#                                #    it only to measure, and reinstall a plain --dev build after.
#
# Needs data/mozc/kajiki.dic (see README).
set -euo pipefail
cd "$(dirname "$0")/.."

TARGET=${CARGO_TARGET_DIR:-target}
DIC=${KAJIKI_DIC:-data/mozc/kajiki.dic}
DEV=0
PROFILING=0
for arg in "$@"; do
  case "$arg" in
    --dev) DEV=1 ;;
    --profiling) PROFILING=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done
if [ "$PROFILING" = 1 ] && [ "$DEV" = 0 ]; then
  echo "--profiling is for the development build only: add --dev" >&2
  exit 2
fi
if [ "$DEV" = 1 ]; then
  NAME="Kajiki Dev"
  BUNDLE_ID=io.github.salmonshake.inputmethod.KajikiDev
  SETTINGS_FLAG=--dev
else
  NAME="Kajiki"
  BUNDLE_ID=io.github.salmonshake.inputmethod.Kajiki
  SETTINGS_FLAG=
fi
APP="$TARGET/dist/$NAME.app"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

[ -f "$DIC" ] || { echo "missing dictionary: $DIC" >&2; exit 1; }

cargo build --release -p ime-bridge

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$TARGET/release/ime-bridge" "$APP/Contents/MacOS/"
cp "$DIC" "$APP/Contents/Resources/kajiki.dic"
# The dictionary carries statistics from Tatoeba (CC-BY 2.0 FR) and Wikipedia
# (CC BY-SA 4.0): ship the attribution.
cp data/tuning/ATTRIBUTION.md "$APP/Contents/Resources/ATTRIBUTION.md"
# Notices of the data compiled into the dictionary (Mozc, SudachiDict, UniDic, NEologd).
mkdir -p "$APP/Contents/Resources/Licenses"
cp licenses/README.md licenses/Mozc-LICENSE.txt licenses/Apache-2.0.txt licenses/SudachiDict-LEGAL.txt "$APP/Contents/Resources/Licenses/"
swift scripts/make-icon.swift "$APP/Contents/Resources/icon.tiff"
# One icon per input mode, as Mozc has (menu, palette and alternate menu icons).
swift scripts/make-icon.swift "$APP/Contents/Resources/hiragana.tiff" "あ"
swift scripts/make-icon.swift "$APP/Contents/Resources/full_katakana.tiff" "ア"
swift scripts/make-icon.swift "$APP/Contents/Resources/half_katakana.tiff" "ｱ"
swift scripts/make-icon.swift "$APP/Contents/Resources/full_ascii.tiff" "Ａ"
swift scripts/make-icon.swift "$APP/Contents/Resources/direct.tiff" "A"
# The settings application, opened from the input menu ("Kajiki の設定…").
scripts/build-settings-app.sh $SETTINGS_FLAG
# Same file name in both builds (the input method opens it by this name).
cp -R "$TARGET/dist/$NAME 設定.app" "$APP/Contents/Resources/Kajiki 設定.app"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>Japanese</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>KajikiDataName</key><string>$NAME</string>
  <key>CFBundleExecutable</key><string>ime-bridge</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>LSBackgroundOnly</key><true/>
  <key>LSUIElement</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>InputMethodConnectionName</key><string>${BUNDLE_ID}_Connection</string>
  <key>InputMethodServerControllerClass</key><string>KajikiInputController</string>
  <key>TISIntendedLanguage</key><string>ja</string>
  <key>tsInputMethodIconFileKey</key><string>icon.tiff</string>
  <key>tsInputMethodCharacterRepertoireKey</key>
  <array><string>Hira</string><string>Kana</string><string>Hani</string><string>Latn</string></array>
  <key>ComponentInputModeDict</key>
  <dict>
    <key>tsInputModeListKey</key>
    <dict>
      <key>com.apple.inputmethod.Japanese</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.base</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>hiragana.tiff</string>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>1</integer>
        <key>tsInputModeKeyEquivalentKey</key><string>J</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeMenuIconFileKey</key><string>hiragana.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>hiragana.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.Katakana</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Katakana</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>full_katakana.tiff</string>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>2</integer>
        <key>tsInputModeKeyEquivalentKey</key><string>K</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeMenuIconFileKey</key><string>full_katakana.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>full_katakana.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.HalfWidthKana</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.HalfWidthKana</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>half_katakana.tiff</string>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>2</integer>
        <key>tsInputModeKeyEquivalentKey</key><string>:</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeMenuIconFileKey</key><string>half_katakana.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>half_katakana.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
      </dict>
      <key>com.apple.inputmethod.Japanese.FullWidthRoman</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.FullWidthRoman</string>
        <key>TISIntendedLanguage</key><string>ja</string>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>full_ascii.tiff</string>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>0</integer>
        <key>tsInputModeKeyEquivalentKey</key><string>L</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeMenuIconFileKey</key><string>full_ascii.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>full_ascii.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><false/>
        <key>tsInputModeScriptKey</key><string>smJapanese</string>
      </dict>
      <key>com.apple.inputmethod.Roman</key>
      <dict>
        <key>TISInputSourceID</key><string>$BUNDLE_ID.Roman</string>
        <key>TISIntendedLanguage</key><string>en</string>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>direct.tiff</string>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeJISKeyboardShortcutKey</key><integer>3</integer>
        <key>tsInputModeKeyEquivalentKey</key><string>;</string>
        <key>tsInputModeKeyEquivalentModifiersKey</key><integer>4608</integer>
        <key>tsInputModeMenuIconFileKey</key><string>direct.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>direct.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeScriptKey</key><string>smRoman</string>
      </dict>
    </dict>
    <key>tsVisibleInputModeOrderedArrayKey</key>
    <array>
      <string>com.apple.inputmethod.Japanese</string>
      <string>com.apple.inputmethod.Japanese.Katakana</string>
      <string>com.apple.inputmethod.Japanese.HalfWidthKana</string>
      <string>com.apple.inputmethod.Japanese.FullWidthRoman</string>
      <string>com.apple.inputmethod.Roman</string>
    </array>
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
mode_ids=("$BUNDLE_ID.base" "$BUNDLE_ID.Katakana" "$BUNDLE_ID.HalfWidthKana" "$BUNDLE_ID.FullWidthRoman" "$BUNDLE_ID.Roman")
mode_keys=("com.apple.inputmethod.Japanese" "com.apple.inputmethod.Japanese.Katakana" "com.apple.inputmethod.Japanese.HalfWidthKana" "com.apple.inputmethod.Japanese.FullWidthRoman" "com.apple.inputmethod.Roman")
names_ja=("ひらがな ($NAME)" "カタカナ ($NAME)" "半角カナ ($NAME)" "全角英字 ($NAME)" "英字 ($NAME)")
names_en=("Hiragana ($NAME)" "Katakana ($NAME)" "Half-width Katakana ($NAME)" "Full-width Roman ($NAME)" "Alphanumeric ($NAME)")
for lang in ja en; do
  mkdir -p "$APP/Contents/Resources/$lang.lproj"
  out="$APP/Contents/Resources/$lang.lproj/InfoPlist.strings"
  printf '"CFBundleName" = "%s";\n"CFBundleDisplayName" = "%s";\n"%s" = "%s";\n' "$NAME" "$NAME" "$BUNDLE_ID" "$NAME" > "$out"
  for i in 0 1 2 3 4; do
    if [ "$lang" = ja ]; then name=${names_ja[$i]}; else name=${names_en[$i]}; fi
    printf '"%s" = "%s";\n"%s" = "%s";\n' "${mode_ids[$i]}" "$name" "${mode_keys[$i]}" "$name" >> "$out"
  done
done

plutil -lint "$APP/Contents/Info.plist" "$APP"/Contents/Resources/*.lproj/InfoPlist.strings >/dev/null
# Hardened runtime: no injected libraries (DYLD_* variables), no debugger
# attach, library validation (only system frameworks are linked).
if [ "$PROFILING" = 1 ]; then
  # Only --profiling lifts "no debugger attach", so the tools can read the process.
  ENTITLEMENTS=$(mktemp -t kajiki-profiling)
  trap 'rm -f "$ENTITLEMENTS"' EXIT
  cat > "$ENTITLEMENTS" <<'ENT'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.get-task-allow</key><true/>
</dict>
</plist>
ENT
  codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign - "$APP"
else
  codesign --force --options runtime --sign - "$APP"
fi
codesign --verify --deep --strict "$APP"
echo "built $APP$([ "$PROFILING" = 0 ] || echo ' (profiling: debugger attach allowed)')"
