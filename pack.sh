#!/bin/bash
# Builds everything and packs it as an extension zip in target/.
set -euo pipefail
cd "$(dirname "$0")"
PATH="$HOME/.cargo/bin:$PATH" cargo build --release --locked
stage=target/deskicons@local
zip=target/deskicons@local.shell-extension.zip
rm -rf "$stage" "$zip"
mkdir -p "$stage"
cp -r extension/. "$stage/"
glib-compile-schemas --strict "$stage/schemas"
install -m 755 target/release/deskicons{,-paint,-ui} "$stage/"
(cd "$stage" && zip -qr "../${zip##*/}" .)
echo "Packed $zip"
