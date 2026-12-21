#!/bin/sh
# Builds the .deb, .rpm and tarball into dist/. Run on Linux, with nFPM on
# the PATH (https://nfpm.goreleaser.com/install/).
#
#   packaging/linux/build-packages.sh [--skip-build]
set -eu

REPO=$(cd "$(dirname "$0")/../.." && pwd)
cd "$REPO"

[ "$(uname -s)" = Linux ] || { echo "build the Linux packages on Linux" >&2; exit 1; }
[ "${1:-}" = --skip-build ] || cargo build --release --workspace

DOCHOUND_VERSION=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
case $(uname -m) in
  x86_64) DOCHOUND_ARCH=amd64 ;;
  aarch64) DOCHOUND_ARCH=arm64 ;;
  *) DOCHOUND_ARCH=$(uname -m) ;;
esac
export DOCHOUND_VERSION DOCHOUND_ARCH

mkdir -p target/packaging dist
packaging/linux/dochound-setup manifest /usr/lib/dochound/dochound-shim > target/packaging/dochound.json

nfpm package --config packaging/linux/nfpm.yaml --packager deb --target dist/
nfpm package --config packaging/linux/nfpm.yaml --packager rpm --target dist/
packaging/linux/make-tarball.sh --arch "$(uname -m)" --out dist
ls -l dist
