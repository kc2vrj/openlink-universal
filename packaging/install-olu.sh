#!/bin/sh
# Install or upgrade OpenLink Universal from a published release.
#
#   sh install-olu.sh                             latest stable release
#   sh install-olu.sh --version v1.1.0-beta.1     a given release, betas included
#   sh install-olu.sh --no-init                   install without starting the setup questions
#
# The package is checked against the release's SHA256SUMS before anything is installed.
# An existing configuration is kept.
set -eu

# Everything is in a function, so a download cut short runs nothing.
main() {
  releases="${OLU_RELEASES_URL:-https://github.com/kc2vrj/openlink-universal/releases}"
  tag=
  init=yes
  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] || fail "--version needs a release tag, for example v1.1.0-beta.1"
        tag="$2"
        shift 2 ;;
      --no-init) init=no; shift ;;
      -h | --help)
        echo "usage: install-olu.sh [--version TAG] [--no-init]"
        exit 0 ;;
      *) fail "unknown option: $1" ;;
    esac
  done
  case "$tag" in
    *[!A-Za-z0-9._+-]*) fail "not a release tag: $tag" ;;
    '' | v*) ;;
    *) tag="v$tag" ;;
  esac

  for tool in dpkg apt-get sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool not found: this installer needs Debian or a derivative"
  done
  arch="$(dpkg --print-architecture)"
  if [ "$(id -u)" = 0 ]; then
    sudo=
  else
    command -v sudo >/dev/null 2>&1 || fail "run this as root, or install sudo"
    sudo=sudo
  fi

  if [ -n "$tag" ]; then
    base="$releases/download/$tag"
  else
    base="$releases/latest/download"
  fi
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  # apt reads the package as its own user.
  chmod 755 "$tmp"

  if ! fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"; then
    [ -n "$tag" ] || fail "no stable release found. To install a beta, name it: --version v1.1.0-beta.1"
    fail "release $tag not found, or it has no SHA256SUMS"
  fi
  deb="$(awk -v arch="$arch" 'NF == 2 { sub(/^\*/, "", $2); if ($2 ~ ("^olu_[A-Za-z0-9.+-]+_" arch "\\.deb$")) print $2 }' "$tmp/SHA256SUMS")"
  [ -n "$deb" ] || fail "this release has no package for $arch"
  [ "$(printf '%s\n' "$deb" | wc -l)" -eq 1 ] || fail "this release lists more than one package for $arch"
  awk -v deb="$deb" '{ name = $2; sub(/^\*/, "", name); if (name == deb) print $1 "  " deb }' "$tmp/SHA256SUMS" > "$tmp/expected"

  echo "downloading $deb"
  fetch "$base/$deb" "$tmp/$deb" || fail "could not download $base/$deb"
  (cd "$tmp" && sha256sum --check --strict expected) || fail "checksum mismatch: nothing was installed"
  chmod 644 "$tmp/$deb"

  $sudo apt-get update -qq
  $sudo apt-get install -y --no-install-recommends "$tmp/$deb"
  echo "installed $(dpkg-query -W -f '${Package} ${Version}' olu)"

  if $sudo test -e /etc/olu/olu.toml || $sudo test -e /var/lib/olu/olu.toml; then
    echo "existing configuration kept"
    return
  fi
  # Piped into a shell, stdin is the script itself: ask on the terminal.
  if [ "$init" = yes ] && (: < /dev/tty) 2>/dev/null; then
    $sudo olud init < /dev/tty
    echo "next: sudo systemctl enable --now olud"
  else
    echo "next: sudo olud init"
    echo "then: sudo systemctl enable --now olud"
  fi
}

fail() {
  echo "install-olu: $*" >&2
  exit 1
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    fail "curl or wget is needed"
  fi
}

main "$@"
