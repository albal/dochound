#!/bin/sh
# Installs DocHound for the current user from the unpacked tarball. No root
# needed. Re-running it upgrades in place.
#
#   ./install.sh                 install into ~/.local/lib/dochound
#   DOCHOUND_PREFIX=DIR ./install.sh
#
# It registers the native host for Thunderbird (deb, rpm, tarball, Snap and
# Flatpak), installs an optional systemd user service (not switched on), and
# leaves ~/.local/share/dochound (the Index) to be created on first use.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
PREFIX=${DOCHOUND_PREFIX:-$HOME/.local/lib/dochound}
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user

case $PREFIX in
  /*) ;;
  *) echo "DOCHOUND_PREFIX must be an absolute path" >&2; exit 1 ;;
esac

mkdir -p "$PREFIX"
for exe in dochound-shim dochound-daemon dochound-setup uninstall.sh; do
  cp "$HERE/$exe" "$PREFIX/$exe.new"
  chmod 755 "$PREFIX/$exe.new"
  mv "$PREFIX/$exe.new" "$PREFIX/$exe"   # replaces a running binary safely
done
echo "Installed DocHound in $PREFIX"

"$PREFIX/dochound-setup" install-user-manifest "$PREFIX/dochound-shim"

mkdir -p "$UNIT_DIR"
# Quoted, because a home folder may contain spaces.
sed "s|^ExecStart=.*|ExecStart=\"$PREFIX/dochound-daemon\" --no-idle-exit|" "$HERE/dochound.service" > "$UNIT_DIR/dochound.service"
if command -v systemctl >/dev/null 2>&1; then
  systemctl --user daemon-reload || true
fi

"$PREFIX/dochound-setup" flatpak-enable

for tool in pdftotext ocrmypdf tesseract gs; do
  command -v "$tool" >/dev/null 2>&1 || echo "Note: $tool is not installed; DocHound needs it to read some attachments."
done

echo
"$PREFIX/dochound-setup" detect
echo
echo "To keep the daemon always running (optional):"
echo "  systemctl --user enable --now dochound.service"
echo "To uninstall: $PREFIX/uninstall.sh"
