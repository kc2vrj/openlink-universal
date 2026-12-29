# Deploying OpenLink Universal

This covers installing olud on a server, moving over from HBLink3, and keeping it running.
`SECURITY.md` covers the API's users, tokens and TLS and what to check before exposing a server
to the internet.

## 1. Install

Pick one.

**Released package** (Debian 12 and compatible; amd64). Download `install-olu.sh`, then name the
release; without `--version` it takes the latest stable one:

```sh
curl -fsSLO https://raw.githubusercontent.com/kc2vrj/openlink-universal/main/packaging/install-olu.sh
sh install-olu.sh --version v1.1.0-beta.1
```

It checks the package against the release's `SHA256SUMS` before installing, starts `olud init` on a
new install, and keeps the configuration on an upgrade.

**Debian package built from source**:

```sh
packaging/deb/build.sh                      # builds target/debian/olu_<version>_<arch>.deb
sudo apt install ./target/debian/olu_*.deb
```

The package installs `olud` and `olu-tui` in `/usr/bin`, the `olud` systemd unit (not enabled), the
soak-test timer (not enabled), the example configuration as `/usr/share/olu/olu.toml.example`, and
the documentation in `/usr/share/doc/olu`. It creates `/etc/olu` and `/etc/olu/secrets` (mode 0700).
Codec2 (for M17) comes from the distribution and is recommended by the package. Build the package
on the oldest Debian release you intend to support. The build derives the library dependencies
from both binaries.

For a fresh package install:

```sh
sudo olud init
sudo olud check
sudo systemctl enable --now olud
```

The packaged service uses an existing `/etc/olu/olu.toml` first and otherwise reads
`/var/lib/olu/olu.toml`. The state directory lets the service manage its users, secrets and config.
For unattended setup, enable the wanted systems with `OLU_INIT_MASTER=yes`,
`OLU_INIT_M17=yes` or the other mode flags. Use `OLU_INIT_WEB_ADMIN=yes` to finish in the browser,
or provide `OLU_INIT_ADMIN_PASS` securely to the process. For example:

```sh
sudo env OLU_INIT_MASTER=yes OLU_INIT_WEB_ADMIN=yes olud init --non-interactive \
  --config /var/lib/olu/olu.toml
```

Use `olud ports -c /var/lib/olu/olu.toml` to list enabled listeners and get firewall commands.
Open only the ports needed by your installation.

**Container image** (see `packaging/docker/README.md`):

```sh
docker build -f packaging/docker/Dockerfile -t olu .
docker compose -f packaging/docker/compose.yaml up -d
```

**From source** (Rust 1.88 or later):

```sh
cargo build --release -p olud -p olu-tui
sudo install -m755 target/release/olud target/release/olu-tui /usr/local/bin/
sudo install -m644 packaging/systemd/olud.service /etc/systemd/system/
```

## 2. Codecs

Cross-mode bridges need vocoders. Codec2 (M17) is loaded from the system library. The D-STAR,
DMR, YSF, NXDN and P25 vocoders come from the `tcd` provider, which OLU does not ship: build it
from your own tcd checkout and name it in the configuration.

```sh
TCD=/path/to/tcd OUT=/opt/olu providers/tcd/build.sh
```

```toml
[codecs]
tcd_library = "/opt/olu/libolu_tcd.so"
```

Keep the library outside `/run` and `/tmp` (the service cannot run code from there). `olud check`
lists the codecs each provider gives. `CODEC_SUPPORT.md` covers what is tested and the licence
questions.

## 3. Configuration

The package ships several example configurations in `/usr/share/olu/examples`. When working
from source, find the same files in `configs/`.

- `dmr-master.toml` runs a local DMR master.
- `dmr-tgif.toml` adds a disabled TGIF peer. Fill in the operator-supplied details before enabling it.
- `reflectors.toml` runs independent M17, YSF, D-STAR, NXDN and P25 reflectors.
- `example.toml` shows a multi-mode hub and optional uplinks, bridges and built-in services.

To migrate an existing HBLink3 setup into a fresh OpenLink state directory:

```sh
sudo install -d -m 0750 /var/lib/olu
sudo sh -ec 'set -C; olud import-hblink /opt/hblink3/hblink.cfg /opt/hblink3/rules.py \
     --secrets-dir /var/lib/olu/secrets > /var/lib/olu/olu.toml'
sudo olud check
```

The import writes each passphrase to its own file in `--secrets-dir` (mode 0600) and refers to it
with `passphrase_file`. It also turns HBLink3's usual parrot setup into the built-in echo
(`docs/builtins.md`). Read the result before starting: the import keeps every system, and you may
want only some of them.

Settings worth setting on a server:

```toml
[global]
data_dir = "/var/lib/olu"     # recent calls survive restarts; needed for callsign_lookup
callsign_lookup = true        # callsigns and names for DMR/P25 and NXDN IDs, from RadioID.net (refreshed daily)

[api]
listen = "127.0.0.1:8080"
users_file = "/var/lib/olu/users.toml"
audit_file = "/var/lib/olu/audit.log"
```

### Secrets with systemd

The secrets created by `olud init` are next to the configuration under `secrets/`. The default
master passphrase is in `/var/lib/olu/secrets/master.pass`. Existing configurations can keep
root-owned secrets in `/etc/olu/secrets` and hand them to the service as credentials in a drop-in
(`systemctl edit olud`):

```ini
[Service]
LoadCredential=uplink:/etc/olu/secrets/uplink.pass
```

and refer to it in the configuration as `passphrase_file = "/run/credentials/olud.service/uplink"`.
`olud check`, run as root, reads them while the service is running; before the first start,
it reports the credential paths as missing.

Secrets typed in the web UI (AllStar node passwords, OpenBridge passphrases) need none of this:
olud writes them to 0600 files in `global.data_dir`, which the service can read (`docs/web-ui.md`).

## 4. Start

```sh
sudo systemctl enable --now olud
journalctl -u olud -f
```

If the configuration has a users file and you skipped creating the administrator during setup,
open the web UI and enter the one-time setup code from `journalctl -u olud`. To create a user
offline with `olud user add`, pass the config path in use and start or restart the service afterward.

The web UI and API are at the `[api] listen` address. To reach them from elsewhere, put a
TLS-terminating reverse proxy in front and list it in `api.trusted_proxies`, or set `tls_cert`
and `tls_key` (see `SECURITY.md`).

## 5. Moving over from HBLink3

A DMR network accepts one connection per radio ID, so the old and new servers cannot both be
linked. Plan a short changeover:

1. Import and check the configuration (step 3) while HBLink3 still runs.
2. Point a spare hotspot or a test copy of the configuration (other ports, other radio IDs) at
   olud, and try the echo and a bridged talkgroup.
3. Stop HBLink3 and disable its units (`systemctl disable --now ...`), so it does not come back
   at the next boot and take the radio ID back.
4. Start olud. Within a minute the uplinks show as connected in the log and the web UI; repeaters
   and hotspots reconnect by themselves (they retry every few seconds).
5. Make a test call on each bridged talkgroup and the echo.

To go back, stop olud and start HBLink3's units again; nothing in HBLink3's files is changed.

## 6. Upgrades and rollback

```sh
sudo apt install ./olu_<new>.deb          # restarts olud if it was running
# or, from source: keep the old binary
sudo cp /usr/local/bin/olud /usr/local/bin/olud.prev
sudo install -m755 target/release/olud /usr/local/bin/olud
sudo olud check && sudo systemctl restart olud
```

Rolling back is putting the old binary back and restarting. Configuration changes that a newer
version adds are optional settings, so an older version reads a newer file as long as the new
settings are not used.

## 7. Backup and restore

A configuration backup (the Config page) holds `olu.toml` alone. To be able to rebuild a server, copy
these, as root, to another machine:

| What | Holds |
|---|---|
| `/etc/olu` | the configuration, its backups, and the passwords in `/etc/olu/secrets` |
| `/var/lib/olu` (`global.data_dir`) | users, tokens, passwords typed on the pages, the key store, the XLX ownership hash, the audit log |
| `/etc/systemd/system/olud.service` and `olud.service.d` | the unit, with its `LoadCredential=` lines |
| the `tcd` vocoder library, if you built one | see `[codecs] tcd_library` |

```sh
sudo tar -C / --exclude='var/lib/*/radioid-*.csv' -czpf olu-backup.tgz etc/olu "$(readlink -f /var/lib/olu | cut -c2-)" etc/systemd/system/olud.service
```

The archive holds every password: keep it encrypted or where only you can read it.

To restore, install the same version of olud (and `libcodec2` if `[codecs]` or a cross bridge uses it:
`libcodec2-1.0` on Debian 12, `libcodec2-1.2` on Ubuntu 24.04), unpack the archive over `/`, and run
`sudo olud check --config /etc/olu/olu.toml`. On a server with another address, change every `listen`
that names the old one (`grep listen /etc/olu/olu.toml`): olud does not start while one cannot be bound. **Stop the old server first:** two servers
with one login push each other off TGIF, BrandMeister, AllStar and EchoLink. To rehearse, start the copy
in a container or VM without a network, and ask `/api/v1/health` and `/api/v1/ready`: only the links
that go out should be down.

## 8. Keeping an eye on it

- `GET /api/v1/health` answers when olud does. `GET /api/v1/ready` answers 200 while every enabled
  system is up, and 503 when one is not (with a login, or on a public dashboard, also which). Point
  an uptime monitor at `ready`, and a supervisor that restarts olud at `health`: a partner's outage is
  no reason to restart.
- `systemctl status olud` and `journalctl -u olud`: the service has a watchdog and restarts olud if
  it stops answering.
- The web UI dashboard; `olu-tui` over SSH.
- Prometheus and Grafana: `docs/integrations.md`.
- The soak-test timer records memory, CPU, open files, systems down and dropped packets every five
  minutes, and `olu-soak.py report` summarises them (`packaging/soak/README.md`). Running it for
  the first weeks of a new server shows a leak or a flapping link before it matters.
