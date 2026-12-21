#!/bin/sh
# Builds dist/dochound-<version>-linux-<arch>.tar.gz from release binaries.
#
#   packaging/linux/make-tarball.sh [--bin-dir target/release] [--arch x86_64] [--out dist]
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
BIN_DIR=$REPO/target/release
ARCH=$(uname -m)
OUT=$REPO/dist

while [ $# -gt 0 ]; do
  case $1 in
    --bin-dir) BIN_DIR=$2; shift 2 ;;
    --arch) ARCH=$2; shift 2 ;;
    --out) OUT=$2; shift 2 ;;
    *) echo "usage: $0 [--bin-dir DIR] [--arch ARCH] [--out DIR]" >&2; exit 2 ;;
  esac
done

VERSION=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml")
[ -n "$VERSION" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
NAME=dochound-$VERSION-linux-$ARCH

for exe in dochound-shim dochound-daemon; do
  [ -x "$BIN_DIR/$exe" ] || { echo "missing $BIN_DIR/$exe (run cargo build --release)" >&2; exit 1; }
done

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
mkdir "$STAGE/$NAME"
cp "$BIN_DIR/dochound-shim" "$BIN_DIR/dochound-daemon" \
   "$HERE/dochound-setup" "$HERE/install.sh" "$HERE/uninstall.sh" "$HERE/dochound.service" \
   "$STAGE/$NAME/"
cp "$HERE/README.tarball.md" "$STAGE/$NAME/README.md"
chmod 755 "$STAGE/$NAME/dochound-shim" "$STAGE/$NAME/dochound-daemon" \
  "$STAGE/$NAME/dochound-setup" "$STAGE/$NAME/install.sh" "$STAGE/$NAME/uninstall.sh"
chmod 644 "$STAGE/$NAME/dochound.service" "$STAGE/$NAME/README.md"
(cd "$STAGE" && COPYFILE_DISABLE=1 tar -czf "$OUT/$NAME.tar.gz" "$NAME")
echo "$OUT/$NAME.tar.gz"
