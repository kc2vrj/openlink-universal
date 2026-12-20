#!/usr/bin/env bash
# Collect a release's downloads in one directory: the packages under their download names, the
# installer, and SHA256SUMS over all of them.
#   packaging/release-assets.sh OUT_DIR PACKAGE.deb...
# With RELEASE_TAG set, the tag must match the workspace version.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
out="${1:?pass the output directory}"
shift
[[ $# -gt 0 ]] || { echo "pass at least one package" >&2; exit 1; }
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
if [[ -n "${RELEASE_TAG:-}" && "$RELEASE_TAG" != "v$version" ]]; then
  echo "tag $RELEASE_TAG does not match version $version" >&2
  exit 1
fi
mkdir -p "$out"
out="$(realpath "$out")"
[[ -z "$(ls -A "$out")" ]] || { echo "$out is not empty" >&2; exit 1; }
for package in "$@"; do
  arch="$(dpkg-deb -f "$package" Architecture)"
  [[ "$(dpkg-deb -f "$package" Version)" == "${version/-/\~}" ]] || { echo "$package is not version $version" >&2; exit 1; }
  # The release host does not keep the tilde of a Debian prerelease version in file names.
  install -m644 "$package" "$out/olu_${version}_${arch}.deb"
done
install -m755 "$ROOT/packaging/install-olu.sh" "$out/install-olu.sh"
(cd "$out" && sha256sum -- * > "$out.sums" && mv "$out.sums" SHA256SUMS && sha256sum --check --strict SHA256SUMS)
