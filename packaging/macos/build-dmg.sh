#!/bin/sh
# Builds universal (Apple Silicon and Intel) release binaries and the disk
# image into dist/. Run on macOS with Xcode's command line tools.
#
#   packaging/macos/build-dmg.sh
set -eu

REPO=$(cd "$(dirname "$0")/../.." && pwd)
cd "$REPO"

[ "$(uname -s)" = Darwin ] || { echo "build the macOS disk image on macOS" >&2; exit 1; }

TARGETS="aarch64-apple-darwin x86_64-apple-darwin"
rustup target add $TARGETS
for target in $TARGETS; do
  cargo build --release --workspace --locked --target "$target"
done

UNIVERSAL=target/universal-apple-darwin/release
mkdir -p "$UNIVERSAL"
for exe in dochound-shim dochound-daemon; do
  lipo -create -output "$UNIVERSAL/$exe" \
    "target/aarch64-apple-darwin/release/$exe" "target/x86_64-apple-darwin/release/$exe"
  lipo -info "$UNIVERSAL/$exe"
done

packaging/macos/make-dmg.sh --bin-dir "$UNIVERSAL" --out dist
