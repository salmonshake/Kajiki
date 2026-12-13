#!/usr/bin/env bash
# Installs the Kajiki.app built by scripts/bundle.sh into ~/Library/Input Methods
# and registers it, so it appears under System Settings > Keyboard > Input
# Sources (add it there yourself). Run again to update; the old process is
# stopped and macOS starts the new one on the next key.
#
#   scripts/install.sh                  # install Kajiki (the everyday build)
#   scripts/install.sh --remove         # stop and remove it
#   scripts/install.sh --dev [--remove] # the same for Kajiki Dev (scripts/bundle.sh --dev)
set -euo pipefail
cd "$(dirname "$0")/.."

NAME="Kajiki"
if [ "${1:-}" = "--dev" ]; then
  NAME="Kajiki Dev"
  shift
fi
APP="${CARGO_TARGET_DIR:-target}/dist/$NAME.app"
DEST="$HOME/Library/Input Methods/$NAME.app"
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

# Stop only this build's process (the other build keeps running).
pkill -f "Input Methods/$NAME.app/Contents/MacOS/ime-bridge" 2>/dev/null || true

if [ "${1:-}" = "--remove" ]; then
  "$LSREGISTER" -u "$DEST" 2>/dev/null || true
  rm -rf "$DEST"
  echo "removed $DEST (remove $NAME from Input Sources in System Settings)"
  exit 0
fi

[ -d "$APP" ] || { echo "build it first: scripts/bundle.sh$([ "$NAME" = "Kajiki" ] || echo ' --dev')" >&2; exit 1; }
mkdir -p "$HOME/Library/Input Methods"
rm -rf "$DEST"
cp -R "$APP" "$DEST"
# Only the copy under Input Methods may be known to LaunchServices: when the
# build copy (same bundle ID) is registered too, the input source does not
# show up in System Settings.
"$LSREGISTER" -u "$APP" 2>/dev/null || true
"$LSREGISTER" -f "$DEST"

swift - "$DEST" <<'SWIFT'
import Carbon
import Foundation
let url = URL(fileURLWithPath: CommandLine.arguments[1]) as CFURL
let status = TISRegisterInputSource(url)
print(status == noErr ? "registered" : "TISRegisterInputSource failed: \(status)")
SWIFT
# System Settings' keyboard pane keeps its own list of installed input
# sources and does not notice new ones; drop it so the pane rebuilds it.
# Quit and reopen System Settings afterwards.
rm -f "$(getconf DARWIN_USER_CACHE_DIR)com.apple.Keyboard-Settings.extension/com.apple.IntlDataCache.le.kbdx"
echo "installed $DEST (quit and reopen System Settings to see it in Input Sources)"
