#!/bin/sh
# Removes DocHound for the current user: the programs and the native host
# registration. The Index in ~/Library/Application Support/dochound is left
# alone; delete it yourself if you want it gone.
set -eu

PREFIX=$(cd "$(dirname "$0")" && pwd)
HOST_NAME=dochound

for dir in "$HOME/Library/Application Support/Mozilla/NativeMessagingHosts" \
           "$HOME/Library/Mozilla/NativeMessagingHosts"; do
  manifest=$dir/$HOST_NAME.json
  # Only a registration of this install, not a development one.
  if [ -f "$manifest" ] && grep -qF "\"$PREFIX/dochound-host\"" "$manifest"; then
    rm -f "$manifest"
    echo "Removed $manifest"
  fi
done

for exe in dochound-host dochound-shim dochound-daemon uninstall.sh; do
  rm -f "$PREFIX/$exe"
done
rmdir "$PREFIX" 2>/dev/null || echo "Left $PREFIX in place: it holds other files."
echo "DocHound is uninstalled. Your Index is still in ${XDG_DATA_HOME:-$HOME/Library/Application Support}/dochound."
