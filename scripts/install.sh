#!/usr/bin/env bash
# Installs the ReMozc.app built by scripts/bundle.sh into ~/Library/Input Methods
# and registers it, so it appears under System Settings > Keyboard > Input
# Sources (add it there yourself). Run again to update; the old process is
# stopped and macOS starts the new one on the next key.
#
#   scripts/install.sh            # install
#   scripts/install.sh --remove   # stop and remove
set -euo pipefail
cd "$(dirname "$0")/.."

APP=${CARGO_TARGET_DIR:-target}/dist/ReMozc.app
DEST="$HOME/Library/Input Methods/ReMozc.app"

pkill -f 'ReMozc.app/Contents/MacOS/ime-bridge' 2>/dev/null || true
pkill -f 'ReMozcCandidates.app/Contents/MacOS/remozc-candidates' 2>/dev/null || true

if [ "${1:-}" = "--remove" ]; then
  rm -rf "$DEST"
  echo "removed $DEST (remove ReMozc from Input Sources in System Settings)"
  exit 0
fi

[ -d "$APP" ] || { echo "build it first: scripts/bundle.sh" >&2; exit 1; }
mkdir -p "$HOME/Library/Input Methods"
rm -rf "$DEST"
cp -R "$APP" "$DEST"

swift - "$DEST" <<'SWIFT'
import Carbon
import Foundation
let url = URL(fileURLWithPath: CommandLine.arguments[1]) as CFURL
let status = TISRegisterInputSource(url)
print(status == noErr ? "registered" : "TISRegisterInputSource failed: \(status)")
SWIFT
echo "installed $DEST"
