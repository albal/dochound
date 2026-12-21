#!/bin/sh
# Builds dist/dochound-<version>.xpi, the Thunderbird add-on, from addon/
# without its tests. Thunderbird does not require add-ons to be signed, so
# it installs with Tools → Add-ons and Themes → Install Add-on From File.
#
#   packaging/addon/make-xpi.sh [--out dist]
#
# Fails unless addon/manifest.json's version is the workspace version in
# Cargo.toml, so the add-on and the native host of a release match.
set -eu

REPO=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$REPO/dist

while [ $# -gt 0 ]; do
  case $1 in
    --out) OUT=$2; shift 2 ;;
    *) echo "usage: $0 [--out DIR]" >&2; exit 2 ;;
  esac
done

VERSION=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml")
[ -n "$VERSION" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
ADDON_VERSION=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' "$REPO/addon/manifest.json")
[ "$ADDON_VERSION" = "$VERSION" ] || {
  echo "addon/manifest.json version $ADDON_VERSION does not match Cargo.toml version $VERSION" >&2
  exit 1
}

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
XPI=$OUT/dochound-$VERSION.xpi
rm -f "$XPI"
# manifest.json at the root of the zip; sorted, with no extra attributes, so
# the same sources give the same file list.
(cd "$REPO/addon" && find . -type f ! -path './test/*' | sed 's|^\./||' | LC_ALL=C sort | zip -q -X "$XPI" -@)
echo "$XPI"
