#!/bin/sh
# Installs DocHound for the current user from the disk image. No admin
# password needed. Re-running it upgrades in place.
#
#   open "Install DocHound.command"     from Finder: Control-click, Open
#   DOCHOUND_PREFIX=DIR ./install.command
#
# It copies the programs to ~/.local/lib/dochound and registers the native
# host with Thunderbird. Your Index is created on first use in
# ~/Library/Application Support/dochound.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
PAYLOAD=$HERE/.dochound
PREFIX=${DOCHOUND_PREFIX:-$HOME/.local/lib/dochound}
HOST_NAME=dochound
ADDON_ID=dochound@albal.github.io

case $PREFIX in
  /*) ;;
  *) echo "DOCHOUND_PREFIX must be an absolute path" >&2; exit 1 ;;
esac
case $PREFIX in
  *[\"\\]*) echo "DOCHOUND_PREFIX cannot contain a quote or backslash" >&2; exit 1 ;;
esac

mkdir -p "$PREFIX"
for exe in dochound-host dochound-shim dochound-daemon uninstall.sh; do
  cp "$PAYLOAD/$exe" "$PREFIX/$exe.new"
  chmod 755 "$PREFIX/$exe.new"
  mv "$PREFIX/$exe.new" "$PREFIX/$exe"   # replaces a running binary safely
done
# The programs are not signed: a quarantine flag copied from the download
# would stop Thunderbird from starting them.
if command -v xattr >/dev/null 2>&1; then
  for exe in dochound-host dochound-shim dochound-daemon uninstall.sh; do
    xattr -d com.apple.quarantine "$PREFIX/$exe" 2>/dev/null || true
  done
fi
echo "Installed DocHound in $PREFIX"

# Gecko reads per-user manifests from ~/Library/Application Support/Mozilla;
# some Thunderbird builds and older notes use ~/Library/Mozilla. Both are
# written, so either finds it.
for dir in "$HOME/Library/Application Support/Mozilla/NativeMessagingHosts" \
           "$HOME/Library/Mozilla/NativeMessagingHosts"; do
  mkdir -p "$dir"
  cat > "$dir/$HOST_NAME.json.tmp" <<JSON
{
  "name": "$HOST_NAME",
  "description": "DocHound native host",
  "path": "$PREFIX/dochound-host",
  "type": "stdio",
  "allowed_extensions": ["$ADDON_ID"]
}
JSON
  mv "$dir/$HOST_NAME.json.tmp" "$dir/$HOST_NAME.json"
  echo "Registered the native host in $dir"
done

PATH=${PATH:-/usr/bin:/bin}:/opt/homebrew/bin:/usr/local/bin:/opt/local/bin
for tool in pdftotext ocrmypdf tesseract gs; do
  command -v "$tool" >/dev/null 2>&1 || missing=1
done
if [ -n "${missing:-}" ]; then
  echo
  echo "DocHound reads attachments with poppler, ocrmypdf, tesseract and Ghostscript."
  echo "Install them with Homebrew (https://brew.sh):"
  echo "  brew install poppler ocrmypdf tesseract ghostscript"
fi
echo
echo "Now install the DocHound add-on in Thunderbird and restart Thunderbird."
echo "To uninstall: $PREFIX/uninstall.sh"
