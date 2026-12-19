#!/usr/bin/env bash
# Build a Debian package of OpenLink Universal: olud, olu-tui, the systemd unit, the soak-test
# tool and the documentation. The codec libraries are not in it: Codec2 comes from the
# distribution (libcodec2-1.x, recommended), and the tcd provider is built by the operator
# (providers/tcd/build.sh) and named in [codecs] tcd_library.
#   packaging/deb/build.sh [OUT_DIR]        (default: target/debian)
# Needs cargo, binutils and dpkg-dev. CARGO_BUILD_JOBS limits the build's parallelism.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:-$ROOT/target/debian}"
cd "$ROOT"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
# Debian's tilde sorts prereleases before their stable version.
VERSION="${VERSION/-/\~}"
ARCH="$(dpkg --print-architecture)"
cargo build --release --locked -p olud -p olu-tui
TARGET="$(realpath -m "${CARGO_TARGET_DIR:-target}")"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
P="$STAGE/olu_${VERSION}_${ARCH}"
install -Dm755 "$TARGET"/release/olud "$P/usr/bin/olud"
install -Dm755 "$TARGET"/release/olu-tui "$P/usr/bin/olu-tui"
strip "$P/usr/bin/olud" "$P/usr/bin/olu-tui"
sed 's#/usr/local/bin/olud#/usr/bin/olud#' packaging/systemd/olud.service > "$STAGE/olud.service"
install -Dm644 "$STAGE/olud.service" "$P/lib/systemd/system/olud.service"
install -Dm755 packaging/soak/olu-soak.py "$P/usr/lib/olu/olu-soak.py"
sed 's#/usr/local/lib/olu/#/usr/lib/olu/#' packaging/soak/olu-soak.service > "$STAGE/olu-soak.service"
install -Dm644 "$STAGE/olu-soak.service" "$P/lib/systemd/system/olu-soak.service"
install -Dm644 packaging/soak/olu-soak.timer "$P/lib/systemd/system/olu-soak.timer"
D="$P/usr/share/doc/olu"
for f in README.md SECURITY.md CHANGELOG.md NOTICE LICENSE THIRD_PARTY_LICENSES.md CODEC_SUPPORT.md PROTOCOL_SUPPORT.md COMPATIBILITY.md; do
  install -Dm644 "$f" "$D/$f"
done
cp -r docs "$D/docs"
# Examples outside /usr/share/doc, which minimal installs leave out.
E="$P/usr/share/olu"
install -Dm644 configs/example.toml "$E/olu.toml.example"
install -d "$E/examples"
install -m644 configs/*.toml "$E/examples/"
install -Dm644 packaging/prometheus/olu.yml "$E/prometheus.yml"
install -Dm644 packaging/grafana/olu-dashboard.json "$E/grafana-dashboard.json"
install -Dm644 packaging/soak/README.md "$D/soak.md"
install -d -m755 "$P/etc/olu"
install -d -m700 "$P/etc/olu/secrets"
mkdir -p "$P/DEBIAN"
SIZE="$(du -sk "$P" | cut -f1)"
mkdir "$STAGE/debian"
cat > "$STAGE/debian/control" <<CTL
Source: olu
Section: hamradio
Priority: optional
Maintainer: OpenLink Universal <olu@localhost>

Package: olu
Architecture: any
Description: OpenLink Universal
CTL
DEPS="$(cd "$STAGE" && dpkg-shlibdeps -O -e"$P/usr/bin/olud" -e"$P/usr/bin/olu-tui")"
DEPS="${DEPS#shlibs:Depends=}"
cat > "$P/DEBIAN/control" <<CTL
Package: olu
Version: $VERSION
Architecture: $ARCH
Maintainer: OpenLink Universal <olu@localhost>
Installed-Size: $SIZE
Depends: $DEPS, systemd, init-system-helpers, procps
Recommends: libcodec2-1.2 | libcodec2-1.0 | libcodec2-0.9
Suggests: python3, prometheus
Section: hamradio
Priority: optional
Homepage: https://github.com/kc2vrj/openlink-universal
Description: OpenLink Universal: a multi-mode amateur radio digital voice server
 Links and bridges DMR (Homebrew master and peer, OpenBridge), D-STAR, YSF, NXDN,
 P25, M17, USRP and IAX2/AllStar, with cross-mode transcoding through pluggable
 codec providers, a REST/WebSocket API, a web dashboard and a terminal console.
 Imports HBLink3 configurations (olud import-hblink).
CTL
cat > "$P/DEBIAN/postinst" <<'SH'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
  fi
  if [ ! -e /etc/olu/olu.toml ] && [ ! -e /var/lib/olu/olu.toml ]; then
    echo "olu: run olud init"
    echo "     then systemctl enable --now olud"
  elif [ -d /run/systemd/system ] && systemctl is-active --quiet olud.service; then
    deb-systemd-invoke restart olud.service
  fi
fi
SH
cat > "$P/DEBIAN/prerm" <<'SH'
#!/bin/sh
set -e
if [ "$1" = remove ]; then
  if [ -d /run/systemd/system ]; then
    deb-systemd-invoke stop olu-soak.timer olud.service
  fi
  systemctl disable olu-soak.timer olud.service >/dev/null 2>&1 || true
fi
SH
cat > "$P/DEBIAN/postrm" <<'SH'
#!/bin/sh
set -e
if [ -d /run/systemd/system ]; then
  systemctl daemon-reload
fi
SH
chmod 755 "$P/DEBIAN/postinst" "$P/DEBIAN/prerm" "$P/DEBIAN/postrm"
mkdir -p "$OUT"
dpkg-deb --root-owner-group --build "$P" "$OUT" >/dev/null
echo "built $OUT/olu_${VERSION}_${ARCH}.deb"
