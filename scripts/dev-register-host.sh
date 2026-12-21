#!/bin/sh
# Registers this checkout's dochound-shim as the "dochound" native messaging
# host for the current user, for development. Not an installer (see #13).
#
#   scripts/dev-register-host.sh              build the workspace and register
#   scripts/dev-register-host.sh --unregister remove the registration
#
# A .deb/.rpm/tarball Thunderbird reads the manifest directly; Snap
# Thunderbird reads it through the WebExtensions desktop portal. For Flatpak
# Thunderbird also run: packaging/linux/dochound-setup flatpak-enable
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
HOST_NAME="dochound"
ADDON_ID=$(sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' "$ROOT/addon/manifest.json")
[ -n "$ADDON_ID" ] || { echo "cannot read the add-on id from addon/manifest.json" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) MANIFEST_DIR="$HOME/Library/Application Support/Mozilla/NativeMessagingHosts" ;;
  *)      MANIFEST_DIR="$HOME/.mozilla/native-messaging-hosts" ;;
esac
MANIFEST="$MANIFEST_DIR/$HOST_NAME.json"

if [ "${1:-}" = "--unregister" ]; then
  rm -f "$MANIFEST"
  echo "Removed $MANIFEST"
  exit 0
fi

(cd "$ROOT" && cargo build --workspace)
SHIM="$ROOT/target/debug/dochound-shim"
[ -x "$SHIM" ] || { echo "missing $SHIM" >&2; exit 1; }

mkdir -p "$MANIFEST_DIR"
cat > "$MANIFEST" <<JSON
{
  "name": "$HOST_NAME",
  "description": "DocHound native host (development build)",
  "path": "$SHIM",
  "type": "stdio",
  "allowed_extensions": ["$ADDON_ID"]
}
JSON
echo "Registered $SHIM"
echo "Manifest: $MANIFEST"
