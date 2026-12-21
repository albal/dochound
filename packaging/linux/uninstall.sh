#!/bin/sh
# Removes a tarball install of DocHound for the current user: the programs,
# the native host registration, the systemd user service and the Flatpak
# preference. The Index in ~/.local/share/dochound is left alone; delete it
# yourself if you want it gone.
set -eu

PREFIX=$(cd "$(dirname "$0")" && pwd)
UNIT=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/dochound.service

if [ -f "$UNIT" ]; then
  if command -v systemctl >/dev/null 2>&1; then
    systemctl --user disable --now dochound.service || true
  fi
  rm -f "$UNIT"
  if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload || true
  fi
fi

if [ -x "$PREFIX/dochound-setup" ]; then
  "$PREFIX/dochound-setup" remove-user-manifest "$PREFIX/dochound-shim"
  "$PREFIX/dochound-setup" flatpak-disable
fi

for exe in dochound-shim dochound-daemon dochound-setup uninstall.sh; do
  rm -f "$PREFIX/$exe"
done
rmdir "$PREFIX" 2>/dev/null || echo "Left $PREFIX in place: it holds other files."
echo "DocHound is uninstalled. Your Index is still in ${XDG_DATA_HOME:-$HOME/.local/share}/dochound."
