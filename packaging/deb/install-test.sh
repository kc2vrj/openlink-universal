#!/usr/bin/env bash
# Test install-olu.sh against a local copy of a release. Run as root inside a disposable
# Debian 12 environment.
#   packaging/deb/install-test.sh ASSETS_DIR        (made by packaging/release-assets.sh)
set -euo pipefail
assets="$(realpath "${1:?pass the release assets directory}")"
if dpkg-query -W olu >/dev/null 2>&1 || [[ -e /etc/olu/olu.toml || -e /var/lib/olu ]]; then
  echo "The installer test needs a clean environment without OpenLink installed." >&2
  exit 1
fi
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends python3 curl ca-certificates >/dev/null

scratch="$(mktemp -d)"
server=
cleanup() {
  [[ -z "$server" ]] || kill "$server" 2>/dev/null || true
  rm -rf "$scratch"
}
trap cleanup EXIT
site="$scratch/site/download"
mkdir -p "$site"
cp -r "$assets" "$site/v-good"
cp -r "$assets" "$site/v-tampered"
printf x >> "$(echo "$site"/v-tampered/olu_*.deb)"
cp -r "$assets" "$site/v-otherarch"
sed -i 's/_[a-z0-9]*\.deb$/_s390x.deb/' "$site/v-otherarch/SHA256SUMS"
cp -r "$assets" "$site/v-missing"
rm "$site"/v-missing/olu_*.deb
python3 -m http.server 18099 --bind 127.0.0.1 --directory "$scratch/site" >/dev/null 2>&1 &
server=$!
export OLU_RELEASES_URL=http://127.0.0.1:18099
for _ in $(seq 1 50); do
  curl -fs "$OLU_RELEASES_URL/" >/dev/null && break
  sleep 0.1
done

run() { sh "$assets/install-olu.sh" --no-init "$@"; }
refused() {
  local want="$1"
  shift
  if run "$@" > "$scratch/log" 2>&1; then
    echo "installed when it should have refused: $*" >&2
    exit 1
  fi
  grep -F "$want" "$scratch/log" || { cat "$scratch/log" >&2; exit 1; }
  if dpkg-query -W olu >/dev/null 2>&1; then
    echo "a refused install left the package installed: $*" >&2
    exit 1
  fi
}
refused 'no stable release found'
refused 'not found' --version v-none
refused 'no package for' --version v-otherarch
refused 'could not download' --version v-missing
refused 'checksum mismatch' --version v-tampered
refused 'not a release tag' --version '../../x'

run --version v-good
olud --version
OLU_INIT_MASTER=yes OLU_INIT_MASTER_LISTEN=127.0.0.1:62031 OLU_INIT_ADMIN_PASS=local-test-admin-password \
  olud init --non-interactive </dev/null
sha256sum /var/lib/olu/olu.toml /var/lib/olu/users.toml /var/lib/olu/secrets/master.pass > "$scratch/before"

# A later release found as the latest stable one, over the configured install.
mkdir -p "$scratch/site/latest" "$scratch/pkg"
cp -r "$assets" "$scratch/site/latest/download"
cd "$scratch/site/latest/download"
deb="$(echo olu_*.deb)"
dpkg-deb --raw-extract "$deb" "$scratch/pkg"
sed -i '/^Version: /s/$/+later1/' "$scratch/pkg/DEBIAN/control"
dpkg-deb --root-owner-group --build "$scratch/pkg" "$deb" >/dev/null
sha256sum olu_*.deb > SHA256SUMS
cd /
run | tee "$scratch/log"
grep -Fx 'existing configuration kept' "$scratch/log"
dpkg-query -W -f '${Version}\n' olu | grep -F '+later1'
sha256sum --check "$scratch/before"
echo 'Installer refusals, clean install and upgrade passed.'
