#!/bin/sh
# Install OpenLink Universal from the latest GitHub release.
#   curl -fsSL https://github.com/kc2vrj/openlink-universal/raw/main/packaging/install-olu.sh | sh
#   curl -fsSL https://github.com/kc2vrj/openlink-universal/releases/latest/download/install-olu.sh | sh
#
# Alternative without piping to a shell:
#   curl -fsSL -o install-olu.sh https://github.com/kc2vrj/openlink-universal/releases/latest/download/install-olu.sh
#   sh install-olu.sh
set -eu

REPO="${OLU_REPO:-kc2vrj/openlink-universal}"
ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) DEB_ARCH="amd64" ;;
  aarch64|arm64) DEB_ARCH="arm64" ;;
  armv7l) DEB_ARCH="armhf" ;;
  *) echo "unsupported architecture: $ARCH" >&2; exit 1 ;;
esac

case "$(uname -s)" in
  Linux) ;;
  *) echo "only Linux is supported" >&2; exit 1 ;;
esac

LATEST="https://api.github.com/repos/$REPO/releases/latest"
DEB_URL=""

if command -v curl >/dev/null 2>&1; then
  DEB_URL="$(curl -fsSL "$LATEST" | grep '"browser_download_url":' | grep "olu_.*_${DEB_ARCH}.deb" | cut -d'"' -f4 | head -1)"
elif command -v wget >/dev/null 2>&1; then
  DEB_URL="$(wget -qO- "$LATEST" | grep '"browser_download_url":' | grep "olu_.*_${DEB_ARCH}.deb" | cut -d'"' -f4 | head -1)"
else
  echo "need curl or wget" >&2; exit 1
fi

if [ -z "$DEB_URL" ]; then
  echo "no .deb found for $DEB_ARCH in the latest release" >&2; exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "downloading $DEB_URL"
if command -v curl >/dev/null 2>&1; then
  curl -fsSL -o "$TMP/olu.deb" "$DEB_URL"
else
  wget -qO "$TMP/olu.deb" "$DEB_URL"
fi

if command -v apt-get >/dev/null 2>&1; then
  sudo apt-get update -qq
  sudo apt-get install -y --no-install-recommends "$TMP/olu.deb"
elif command -v apt >/dev/null 2>&1; then
  sudo apt update -qq
  sudo apt install -y --no-install-recommends "$TMP/olu.deb"
elif command -v dpkg >/dev/null 2>&1; then
  sudo dpkg -i "$TMP/olu.deb"
  sudo apt-get install -f -y --no-install-recommends
else
  echo "no package manager found (apt/apt-get/dpkg)" >&2; exit 1
fi

echo "installed OpenLink Universal"
echo "next: sudo olud init --config /etc/olu/olu.toml   (creates config + admin user)"
echo "then: sudo systemctl enable --now olud"
