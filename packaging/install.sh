#!/usr/bin/env sh
# Install Genesis into the user's local prefix (~/.local by default).
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

install -Dm755 "$HERE/genesis" "$PREFIX/bin/genesis"
install -Dm644 "$HERE/share/applications/io.github.khaile.genesis.desktop" \
    "$PREFIX/share/applications/io.github.khaile.genesis.desktop"
install -Dm644 "$HERE/share/metainfo/io.github.khaile.genesis.appdata.xml" \
    "$PREFIX/share/metainfo/io.github.khaile.genesis.appdata.xml"
install -Dm644 "$HERE/share/icons/hicolor/256x256/apps/genesis.png" \
    "$PREFIX/share/icons/hicolor/256x256/apps/genesis.png"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$PREFIX/share/applications" || true
fi

printf 'Installed Genesis to %s/bin/genesis\n' "$PREFIX"
printf 'Make sure %s/bin is on your PATH.\n' "$PREFIX"
