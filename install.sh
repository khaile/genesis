#!/usr/bin/env sh
# Install Genesis from the latest GitHub release for this platform.
#
#   curl -fsSL https://raw.githubusercontent.com/khaile/genesis/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/khaile/genesis/main/install.sh | sh -s -- v0.1.0
#   ./install.sh [VERSION]
#
# macOS: installs Genesis.app to /Applications (or ~/Applications if
#        /Applications is not writable). The release is a universal binary,
#        so it runs on both Apple Silicon and Intel.
# Linux: installs the x86_64 or arm64 tarball into ~/.local by default
#        (binary, desktop entry, and icon), via the tarball's own install.sh.
#
# Environment variables:
#   GENESIS_VERSION   release to install (e.g. v0.1.0); default: latest
#   GENESIS_REPO      GitHub repo to download from; default: khaile/genesis
#   INSTALL_DIR       directory to install into (overrides the defaults above)
#   PREFIX            Linux only: install prefix; default: ~/.local
set -eu

REPO="${GENESIS_REPO:-khaile/genesis}"
VERSION_ARG=""
TMP_WORK=""

info() { printf '%s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

usage() {
    printf '%s\n' \
        "Usage: install.sh [VERSION]" \
        "" \
        "Install Genesis from a GitHub release. VERSION is a tag such as" \
        "v0.1.0 (the leading v is optional); without it, the latest release" \
        "is installed." \
        "" \
        "Environment:" \
        "  GENESIS_VERSION   release to install (default: latest)" \
        "  GENESIS_REPO      GitHub repo (default: khaile/genesis)" \
        "  INSTALL_DIR       install directory (macOS: parent of Genesis.app;" \
        "                    Linux: same as PREFIX)" \
        "  PREFIX            Linux install prefix (default: ~/.local)" \
        "" \
        "Examples:" \
        "  curl -fsSL https://raw.githubusercontent.com/khaile/genesis/main/install.sh | sh" \
        "  sh install.sh v0.1.0" \
        "  PREFIX=/opt/genesis sh install.sh"
}

cleanup() {
    if [ -n "$TMP_WORK" ] && [ -d "$TMP_WORK" ]; then
        rm -rf "$TMP_WORK"
    fi
}
trap cleanup EXIT INT TERM HUP

download() {
    # $1 = URL, $2 = destination file
    curl -fsSL -o "$2" "$1" || die "failed to download $1"
}

sha256_of() {
    # Prints the SHA-256 hex digest of $1; fails if no tool is available.
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$1" | awk '{print $NF}'
    else
        return 1
    fi
}

command -v curl >/dev/null 2>&1 || die "curl is required but was not found in PATH."
command -v tar >/dev/null 2>&1 || die "tar is required but was not found in PATH."

# Arguments
while [ "$#" -gt 0 ]; do
    case "$1" in
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        -*) die "unknown option: $1 (try --help)" ;;
        *)
            [ -z "$VERSION_ARG" ] || die "unexpected argument: $1"
            VERSION_ARG="$1"
            ;;
    esac
    shift
done
while [ "$#" -gt 0 ]; do
    [ -z "$VERSION_ARG" ] || die "unexpected argument: $1"
    VERSION_ARG="$1"
    shift
done

# Resolve the release tag
REQUESTED="${GENESIS_VERSION:-$VERSION_ARG}"
if [ -n "$REQUESTED" ]; then
    case "$REQUESTED" in
        v*) TAG="$REQUESTED" ;;
        *) TAG="v$REQUESTED" ;;
    esac
else
    # Following the /releases/latest redirect avoids the API rate limit and
    # does not need jq: the effective URL ends in /releases/tag/<tag>.
    EFFECTIVE=$(curl -fsSL -o /dev/null -w '%{url_effective}' \
        "https://github.com/$REPO/releases/latest") ||
        die "could not contact https://github.com/$REPO/releases/latest"
    case "$EFFECTIVE" in
        */releases/tag/*) TAG="${EFFECTIVE##*/tag/}" ;;
        *) die "could not resolve the latest release (got: $EFFECTIVE)" ;;
    esac
fi
VERSION="${TAG#v}"
[ -n "$VERSION" ] || die "empty version"
BASE_URL="https://github.com/$REPO/releases/download/$TAG"

# Pick the asset for this platform
OS=$(uname -s)
ARCH=$(uname -m)
TARGET=""
case "$OS" in
    Darwin)
        # Universal binary: covers both arm64 and x86_64. Current releases
        # name the asset with the bare version; older ones used the tag
        # (with its leading v), so fall back to that.
        ASSET="genesis-${VERSION}-macos-universal.zip"
        if ! curl -fsIL -o /dev/null "$BASE_URL/$ASSET" 2>/dev/null; then
            ASSET="genesis-${TAG}-macos-universal.zip"
        fi
        ;;
    Linux)
        case "$ARCH" in
            x86_64|amd64) TARGET="x86_64-unknown-linux-gnu" ;;
            aarch64|arm64) TARGET="aarch64-unknown-linux-gnu" ;;
            *) die "unsupported Linux architecture: $ARCH (x86_64 and arm64 are supported)" ;;
        esac
        ASSET="genesis-${VERSION}-${TARGET}.tar.gz"
        ;;
    *)
        die "unsupported operating system: $OS (macOS and Linux are supported)"
        ;;
esac

# Download and verify
TMP_WORK=$(mktemp -d "${TMPDIR:-/tmp}/genesis-install.XXXXXX") ||
    die "failed to create a temporary directory"
ARCHIVE="$TMP_WORK/$ASSET"

info "Installing Genesis $TAG ($ASSET) ..."
download "$BASE_URL/$ASSET" "$ARCHIVE"

if curl -fsSL -o "$TMP_WORK/SHA256SUMS" "$BASE_URL/SHA256SUMS" 2>/dev/null; then
    EXPECTED=$(awk -v asset="$ASSET" '
        { f = $2; sub(/^\*/, "", f); if (f == asset) { print $1; exit } }
    ' "$TMP_WORK/SHA256SUMS")
    [ -n "$EXPECTED" ] || die "no SHA-256 checksum for $ASSET in SHA256SUMS"
    ACTUAL=$(sha256_of "$ARCHIVE") ||
        die "need sha256sum, shasum, or openssl to verify the download"
    [ "$ACTUAL" = "$EXPECTED" ] ||
        die "checksum mismatch for $ASSET (expected $EXPECTED, got $ACTUAL); refusing to install"
    info "SHA-256 checksum verified."
else
    info "warning: SHA256SUMS is not available for $TAG; skipping checksum verification."
fi

# Install
EXTRACTED="$TMP_WORK/extracted"
mkdir -p "$EXTRACTED"

if [ "$OS" = "Darwin" ]; then
    if command -v ditto >/dev/null 2>&1; then
        ditto -x -k "$ARCHIVE" "$EXTRACTED" || die "failed to extract $ASSET"
    elif command -v unzip >/dev/null 2>&1; then
        unzip -q "$ARCHIVE" -d "$EXTRACTED" || die "failed to extract $ASSET"
    else
        die "need ditto or unzip to extract $ASSET"
    fi

    APP_SRC="$EXTRACTED/Genesis.app"
    if [ ! -d "$APP_SRC" ]; then
        APP_SRC=$(find "$EXTRACTED" -name 'Genesis.app' -type d | head -n 1)
        [ -n "$APP_SRC" ] && [ -d "$APP_SRC" ] ||
            die "Genesis.app not found in $ASSET"
    fi
    [ -f "$APP_SRC/Contents/MacOS/genesis" ] ||
        die "unexpected app bundle layout in $ASSET"

    if [ -n "${INSTALL_DIR:-}" ]; then
        APP_PARENT="$INSTALL_DIR"
    elif [ -w "/Applications" ]; then
        APP_PARENT="/Applications"
    else
        APP_PARENT="$HOME/Applications"
    fi
    mkdir -p "$APP_PARENT" || die "cannot create $APP_PARENT"
    APP_DEST="$APP_PARENT/Genesis.app"

    # Safety guard before the recursive delete of any existing install.
    case "$APP_DEST" in
        */Genesis.app) ;;
        *) die "internal error: unexpected install path: $APP_DEST" ;;
    esac
    [ "$APP_PARENT" != "/" ] || die "refusing to install into /"

    rm -rf "$APP_DEST"
    if command -v ditto >/dev/null 2>&1; then
        ditto "$APP_SRC" "$APP_DEST" || die "failed to install $APP_DEST"
    else
        cp -R "$APP_SRC" "$APP_DEST" || die "failed to install $APP_DEST"
    fi
    chmod +x "$APP_DEST/Contents/MacOS/genesis" 2>/dev/null || true
    # The release is ad-hoc signed, not notarized; a curl download carries no
    # quarantine flag, but strip one if a previous copy left it behind.
    if command -v xattr >/dev/null 2>&1; then
        xattr -dr com.apple.quarantine "$APP_DEST" 2>/dev/null || true
    fi

    info "Installed Genesis $TAG to $APP_DEST"
    info "Launch it with:  open -a Genesis    # or double-click it in Finder"
else
    tar -xzf "$ARCHIVE" -C "$EXTRACTED" || die "failed to extract $ASSET"

    INNER_DIR="$EXTRACTED/genesis-${VERSION}-${TARGET}"
    if [ ! -d "$INNER_DIR" ]; then
        INNER_DIR=$(find "$EXTRACTED" -mindepth 1 -maxdepth 1 -type d | head -n 1)
    fi
    [ -n "$INNER_DIR" ] && [ -d "$INNER_DIR" ] ||
        die "unexpected archive layout in $ASSET"

    if [ -n "${INSTALL_DIR:-}" ]; then
        LINUX_PREFIX="$INSTALL_DIR"
    else
        LINUX_PREFIX="${PREFIX:-$HOME/.local}"
    fi

    if [ -f "$INNER_DIR/install.sh" ]; then
        PREFIX="$LINUX_PREFIX" sh "$INNER_DIR/install.sh" ||
            die "installation failed"
    else
        mkdir -p "$LINUX_PREFIX/bin" \
            "$LINUX_PREFIX/share/applications" \
            "$LINUX_PREFIX/share/metainfo" \
            "$LINUX_PREFIX/share/icons/hicolor/256x256/apps" ||
            die "cannot create directories under $LINUX_PREFIX"
        cp "$INNER_DIR/genesis" "$LINUX_PREFIX/bin/genesis" ||
            die "failed to install the genesis binary"
        chmod 755 "$LINUX_PREFIX/bin/genesis"
        cp "$INNER_DIR/share/applications/io.github.khaile.genesis.desktop" \
            "$LINUX_PREFIX/share/applications/io.github.khaile.genesis.desktop" 2>/dev/null || true
        cp "$INNER_DIR/share/metainfo/io.github.khaile.genesis.appdata.xml" \
            "$LINUX_PREFIX/share/metainfo/io.github.khaile.genesis.appdata.xml" 2>/dev/null || true
        cp "$INNER_DIR/share/icons/hicolor/256x256/apps/genesis.png" \
            "$LINUX_PREFIX/share/icons/hicolor/256x256/apps/genesis.png" 2>/dev/null || true
    fi

    info "Installed Genesis $TAG to $LINUX_PREFIX/bin/genesis"
    case ":$PATH:" in
        *":$LINUX_PREFIX/bin:"*) ;;
        *) info "note: $LINUX_PREFIX/bin is not on your PATH; add it, or run the binary by its full path." ;;
    esac
    info "Launch it with:  genesis    # or: genesis /path/to/book.pdf"
fi
