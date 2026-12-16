#!/usr/bin/env sh
# Install the self-updating Hitch AppImage for the current user (no root needed).
# Usage: curl -fsSL https://hitch-os.github.io/hitch/install.sh | sh
set -eu

REPO="hitch-os/hitch"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"

need() {
    command -v "$1" >/dev/null 2>&1 || {
        echo "error: '$1' is required" >&2
        exit 1
    }
}

# Installed from a package (hitch-os from apt, dnf, zypper or pacman, or hitch-bin from the AUR):
# a second copy here would shadow its menu entry with this one.
if [ -x /usr/bin/hitch-os ] && [ -z "${HITCH_FORCE:-}" ]; then
    echo "Hitch is already installed from a package (/usr/bin/hitch-os): start it from the app"
    echo "menu or with 'hitch-os'; it updates with your other packages."
    echo "To install the AppImage as well anyway: HITCH_FORCE=1 sh install.sh"
    exit 0
fi

need curl
need sha256sum

ARCH="$(uname -m)"
if [ "$ARCH" != "x86_64" ]; then
    echo "error: unsupported architecture '$ARCH' (x86_64 only so far)" >&2
    exit 1
fi

if [ -n "${HITCH_VERSION:-}" ]; then
    TAG="$HITCH_VERSION"
else
    # Pick the newest stable release from Hitch's CDN feed first (no GitHub API rate limit),
    # falling back to api.github.com's latest release. Pre-releases (v0.2.0-rc.1) are skipped:
    # they are for the app's Beta channel.
    FEED="$(curl -fsSL "https://hitch-os.github.io/hitch/updates.json" 2>/dev/null \
        || curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest")"
    TAG="$(printf '%s\n' "$FEED" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | grep -v -- '-' | head -n1 || true)"
fi
if [ -z "$TAG" ]; then
    echo "error: could not determine latest Hitch release tag" >&2
    exit 1
fi

VER="${TAG#v}"
ASSET="Hitch-${VER}-x86_64.AppImage"
BASE="https://github.com/${REPO}/releases/download/${TAG}"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading ${ASSET} (${TAG})..."
curl -fL --progress-bar "${BASE}/${ASSET}" -o "${TMP}/${ASSET}"
curl -fsSL "${BASE}/SHA256SUMS" -o "${TMP}/SHA256SUMS"

echo "Verifying SHA-256..."
(cd "$TMP" && grep "  ${ASSET}\$" SHA256SUMS | sha256sum -c -)

mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
mv "${TMP}/${ASSET}" "${BIN_DIR}/hitch"
chmod 755 "${BIN_DIR}/hitch"

curl -fsSL "https://raw.githubusercontent.com/${REPO}/${TAG}/assets/brand/icon/hitch-icon.svg" \
    -o "${ICON_DIR}/hitch-os.svg" 2>/dev/null || true

cat > "${APP_DIR}/hitch-os.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Hitch
Comment=Install full, persistent Linux systems and Windows To Go onto USB drives
Exec=${BIN_DIR}/hitch
Icon=hitch-os
Terminal=false
Categories=System;Utility;
EOF

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APP_DIR" 2>/dev/null || true

echo ""
echo "Installed Hitch ${TAG} to ${BIN_DIR}/hitch (auto-updates in-app)."
case ":${PATH}:" in
    *":${BIN_DIR}:"*) echo "Run 'hitch' or launch Hitch from your application menu." ;;
    *) echo "Add ${BIN_DIR} to your PATH, or launch Hitch from your application menu." ;;
esac
