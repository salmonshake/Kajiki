#!/usr/bin/env bash
# Installs the Kajiki.app built by scripts/bundle.sh and registers it, so it
# appears under System Settings > Keyboard > Input Sources (add it there
# yourself). Run again to update; the old process is stopped and macOS starts
# the new one on the next key.
#
#   scripts/install.sh                    # into ~/Library/Input Methods
#   scripts/install.sh --system           # into /Library/Input Methods (asks for
#                                         # your password, through sudo)
#   scripts/install.sh --remove           # stop and remove it (both places)
#   scripts/install.sh --dev [...]        # the same for Kajiki Dev (scripts/bundle.sh --dev)
#
# --system: an input method sees every key. Under ~/Library any program running
# as you can replace it without asking; under /Library only an administrator
# can. The copy there belongs to root and is used by every account on this Mac.
set -euo pipefail
cd "$(dirname "$0")/.."

NAME="Kajiki"
SYSTEM=0
REMOVE=0
for arg in "$@"; do
  case "$arg" in
    --dev) NAME="Kajiki Dev" ;;
    --system) SYSTEM=1 ;;
    --remove) REMOVE=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

APP="${CARGO_TARGET_DIR:-target}/dist/$NAME.app"
USER_DEST="$HOME/Library/Input Methods/$NAME.app"
SYSTEM_DEST="/Library/Input Methods/$NAME.app"
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister

# Stop only this build's process, wherever it is installed (the other build
# keeps running).
stop_process() {
  pkill -f "Input Methods/$NAME.app/Contents/MacOS/ime-bridge" 2>/dev/null || true
}

remove_user_copy() {
  [ -e "$USER_DEST" ] || return 0
  "$LSREGISTER" -u "$USER_DEST" 2>/dev/null || true
  rm -rf "$USER_DEST"
  echo "removed $USER_DEST"
}

remove_system_copy() {
  [ -e "$SYSTEM_DEST" ] || return 0
  "$LSREGISTER" -u "$SYSTEM_DEST" 2>/dev/null || true
  echo "removing $SYSTEM_DEST (sudo)"
  sudo rm -rf "$SYSTEM_DEST"
  echo "removed $SYSTEM_DEST"
}

if [ "$REMOVE" = 1 ]; then
  stop_process
  remove_user_copy
  remove_system_copy
  echo "remove $NAME from Input Sources in System Settings"
  exit 0
fi

[ -d "$APP" ] || { echo "build it first: scripts/bundle.sh$([ "$NAME" = "Kajiki" ] || echo ' --dev')" >&2; exit 1; }

if [ "$SYSTEM" = 1 ]; then
  DEST=$SYSTEM_DEST
else
  DEST=$USER_DEST
  # Two installed copies with one bundle ID confuse the input source list, and
  # a per-user copy would undo what the system-wide one is for.
  if [ -e "$SYSTEM_DEST" ]; then
    echo "$SYSTEM_DEST exists: update it with --system, or take it out with --remove first" >&2
    exit 1
  fi
fi

stop_process
if [ "$SYSTEM" = 1 ]; then
  remove_user_copy
  echo "installing into /Library/Input Methods (sudo)"
  sudo mkdir -p "/Library/Input Methods"
  sudo rm -rf "$DEST"
  sudo cp -R "$APP" "$DEST"
  # Owned by root and writable by nobody else: replacing it takes an administrator.
  sudo chown -R root:wheel "$DEST"
  sudo chmod -R go-w "$DEST"
else
  mkdir -p "$HOME/Library/Input Methods"
  rm -rf "$DEST"
  cp -R "$APP" "$DEST"
fi
# Only the installed copy may be known to LaunchServices: when the build copy
# (same bundle ID) is registered too, the input source does not show up in
# System Settings.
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
