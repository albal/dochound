#!/bin/sh
# Builds dist/dochound-<version>-macos-universal.dmg from release binaries.
#
#   packaging/macos/make-dmg.sh [--bin-dir DIR] [--out DIR] [--folder-only]
#
# --bin-dir holds dochound-shim and dochound-daemon (by default the
# universal binaries in target/universal-apple-darwin/release, made by
# build-dmg.sh). --folder-only stops before hdiutil and leaves the disk
# image's folder in DIR/dochound-<version>-macos; it runs on any Unix and is
# what the packaging tests use.
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
BIN_DIR=$REPO/target/universal-apple-darwin/release
OUT=$REPO/dist
FOLDER_ONLY=

while [ $# -gt 0 ]; do
  case $1 in
    --bin-dir) BIN_DIR=$2; shift 2 ;;
    --out) OUT=$2; shift 2 ;;
    --folder-only) FOLDER_ONLY=1; shift ;;
    *) echo "usage: $0 [--bin-dir DIR] [--out DIR] [--folder-only]" >&2; exit 2 ;;
  esac
done

VERSION=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml")
[ -n "$VERSION" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }

for exe in dochound-shim dochound-daemon; do
  [ -x "$BIN_DIR/$exe" ] || { echo "missing $BIN_DIR/$exe" >&2; exit 1; }
done

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
VOL=$STAGE/dochound-$VERSION-macos
mkdir -p "$VOL/.dochound"
cp "$BIN_DIR/dochound-shim" "$BIN_DIR/dochound-daemon" \
   "$HERE/dochound-host" "$HERE/uninstall.sh" "$VOL/.dochound/"
cp "$HERE/install.command" "$VOL/Install DocHound.command"
cp "$HERE/README.dmg.md" "$VOL/README.md"
chmod 755 "$VOL/.dochound/"* "$VOL/Install DocHound.command"
chmod 644 "$VOL/README.md"

if [ -n "$FOLDER_ONLY" ]; then
  rm -rf "$OUT/dochound-$VERSION-macos"
  mv "$VOL" "$OUT/"
  echo "$OUT/dochound-$VERSION-macos"
  exit 0
fi

DMG=$OUT/dochound-$VERSION-macos-universal.dmg
hdiutil create -volname "DocHound $VERSION" -srcfolder "$VOL" -fs HFS+ \
  -format UDZO -ov "$DMG" >/dev/null
echo "$DMG"
