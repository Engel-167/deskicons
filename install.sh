#!/bin/bash
# Installs Desk Icons for the current user and turns it on.
#   ./install.sh           download the latest release
#   ./install.sh --build   build it from this folder instead (needs Rust)
#   ./install.sh --remove  uninstall
set -euo pipefail

uuid=deskicons@local
file=deskicons-$(uname -m).tar.gz
url=https://github.com/Engel-167/deskicons/releases/latest/download/$file
dest="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/$uuid"

fail() { echo "Error: $*" >&2; exit 1; }

# Unpacks next to the installed copy first, so a bad download can't break it.
unpack() {
    mkdir -p "${dest%/*}"
    tmp=$(mktemp -d "${dest%/*}/.deskicons.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT # not local: this runs after the functions have returned
    if [ "$1" != "$url" ]; then
        cp "$1" "$tmp/$file"
    else
        echo "Downloading the latest release..."
        curl -fL --progress-bar -o "$tmp/$file" "$url" || fail "could not download $url"
    fi
    tar -C "$tmp" -xzf "$tmp/$file"

    # Programs missing a library would only fail quietly after the next login.
    local missing
    missing=$(ldd "$tmp/$uuid"/deskicons{,-paint,-ui} 2>&1 | grep 'not found' | sort -u || true)
    [ -z "$missing" ] || fail "these libraries are missing or too old:
$missing"

    rm -rf "$dest"
    mv "$tmp/$uuid" "$dest"
}

# Adds the extension to GNOME's list of enabled ones. `gnome-extensions enable`
# can't do it for an extension installed after login.
turn_on() {
    local list
    list=$(gsettings get org.gnome.shell enabled-extensions)
    case "$list" in
        *"'$uuid'"*) return ;;
        "@as []" | "[]") list="['$uuid']" ;;
        *) list="${list%]}, '$uuid']" ;;
    esac
    gsettings set org.gnome.shell enabled-extensions "$list"
}

main() {
    command -v gnome-extensions >/dev/null || fail "this needs GNOME Shell"

    case "${1:-}" in
        --remove)
            gnome-extensions disable "$uuid" 2>/dev/null || true
            rm -rf "$dest"
            echo "Removed. Your files and icon positions are untouched."
            return ;;
        --build)
            cd "$(dirname "${BASH_SOURCE[0]}")"
            ./pack.sh
            unpack "target/$file" ;;
        "")
            [ "$(uname -m)" = x86_64 ] || fail "releases are for x86_64 only; use --build"
            unpack "$url" ;;
        *) fail "unknown option $1 (use --build or --remove)" ;;
    esac

    turn_on
    if gsettings get org.gnome.shell enabled-extensions | grep -qE "'(gtk4-)?ding[^']*@"; then
        echo "Note: another desktop icons extension is on. Turn it off in the Extensions app."
    fi
    echo "Installed. Log out and back in to see your desktop icons."
}

main "$@"
