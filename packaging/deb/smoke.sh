#!/usr/bin/env bash
# Run as root inside a disposable Debian 12 environment with package repositories configured.
set -euo pipefail
package="$(realpath "${1:?pass the path to the olu .deb}")"
if dpkg-query -W olu >/dev/null 2>&1 || [[ -e /etc/olu/olu.toml || -e /var/lib/olu ]]; then
  echo "The smoke test needs a clean environment without OpenLink installed." >&2
  exit 1
fi

scratch="$(mktemp -d)"
daemon=
cleanup() {
  if [[ -n "$daemon" ]]; then
    kill -TERM "$daemon" 2>/dev/null || true
    wait "$daemon" || true
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends "$package"
olud --version
olu-tui --version
systemd-analyze verify /lib/systemd/system/olud.service

for config in /usr/share/olu/examples/*.toml; do
  OLU_LOCAL_PASSPHRASE=local-test-value olud check -c "$config"
done

export OLU_INIT_MASTER=yes OLU_INIT_MASTER_LISTEN=127.0.0.1:62031
export OLU_INIT_M17=yes OLU_INIT_M17_LISTEN=127.0.0.1:17000
export OLU_INIT_ADMIN_PASS=local-test-admin-password
olud init --non-interactive </dev/null
olud check
olud ports -c /var/lib/olu/olu.toml > "$scratch/ports"
grep -Fx '  127.0.0.1:62031/udp (MASTER)' "$scratch/ports"
grep -Fx '  127.0.0.1:8080/tcp (Management API)' "$scratch/ports"
if grep -q 'sudo ufw' "$scratch/ports"; then
  echo 'Loopback listeners must not produce firewall commands' >&2
  exit 1
fi
test "$(stat -c %a /var/lib/olu/users.toml)" = 600
test "$(stat -c %a /var/lib/olu/secrets/master.pass)" = 600
sha256sum /var/lib/olu/olu.toml /var/lib/olu/users.toml /var/lib/olu/secrets/master.pass > "$scratch/before"

if olud init --non-interactive </dev/null; then
  echo 'init replaced an existing configuration' >&2
  exit 1
fi
sha256sum --check "$scratch/before"

# Exercise upgrade handling with the same payload at a higher version.
mkdir -m755 "$scratch/upgrade"
dpkg-deb --raw-extract "$package" "$scratch/upgrade"
sed -i '/^Version: /s/$/+smoke1/' "$scratch/upgrade/DEBIAN/control"
dpkg-deb --root-owner-group --build "$scratch/upgrade" "$scratch/olu-upgrade.deb"
dpkg -i "$scratch/olu-upgrade.deb"
sha256sum --check "$scratch/before"

# StateDirectory grants the service access to this tree. Containers without systemd
# as PID 1 exercise the equivalent file ownership and run the daemon unprivileged.
chown -R nobody:nogroup /var/lib/olu
setpriv --reuid=nobody --regid=nogroup --clear-groups olud run > "$scratch/daemon.log" 2>&1 &
daemon=$!
for _ in $(seq 1 30); do
  if olud health >/dev/null 2>&1; then
    break
  fi
  if ! kill -0 "$daemon" 2>/dev/null; then
    cat "$scratch/daemon.log" >&2
    exit 1
  fi
  sleep 1
done
olud health
kill -TERM "$daemon"
wait "$daemon"
daemon=

apt-get remove -y olu
test ! -e /usr/bin/olud
test ! -e /lib/systemd/system/olud.service
sha256sum --check "$scratch/before"
echo 'Debian install, initialization, unprivileged startup, upgrade and removal passed.'
