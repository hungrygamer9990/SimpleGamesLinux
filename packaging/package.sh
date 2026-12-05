#!/usr/bin/env bash
# Builds the precompiled release tarball: dist/SimpleGamesLinux-<tag>-x86_64-linux.tar.gz
# Usage: packaging/package.sh v1.0
# Needs: Rust, plus zig and cargo-zigbuild (pip install ziglang cargo-zigbuild).
set -euo pipefail
TAG="${1:?usage: packaging/package.sh <tag, e.g. v1.0>}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."
NAME="SimpleGamesLinux-$TAG-x86_64-linux"
TARGET=x86_64-unknown-linux-gnu

# Built against glibc 2.28 so one binary runs on every distro from 2019 onwards.
cargo zigbuild --release --locked --target "$TARGET.2.28"
BIN="target/$TARGET/release/simplegameslinux"

rm -rf dist && mkdir -p "dist/$NAME/assets"
install -m755 "$BIN" install.sh uninstall.sh "dist/$NAME/"
install -m644 README.md packaging/INSTALL.txt "dist/$NAME/"
install -m644 assets/simplegameslinux.svg assets/simplegameslinux.png "dist/$NAME/assets/"
(cd dist && tar --owner=0 --group=0 --numeric-owner -czf "$NAME.tar.gz" "$NAME" && sha256sum "$NAME.tar.gz" > SHA256SUMS)
echo "dist/$NAME.tar.gz"
