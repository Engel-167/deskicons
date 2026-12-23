#!/bin/bash
# Builds everything and packs it as a tarball in target/.
set -euo pipefail
cd "$(dirname "$0")"
PATH="$HOME/.cargo/bin:$PATH" cargo build --release --locked
stage=target/deskicons@local
archive=target/deskicons-$(uname -m).tar.gz
rm -rf "$stage" "$archive"
mkdir -p "$stage"
cp -r extension/. "$stage/"
glib-compile-schemas --strict "$stage/schemas"
install -m 755 target/release/deskicons{,-paint,-ui} "$stage/"
tar -C target --owner=0 --group=0 -czf "$archive" deskicons@local
echo "Packed $archive"
