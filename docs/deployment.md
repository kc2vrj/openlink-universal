# Deploying OpenLink Universal

This covers installing olud on a server, moving over from HBLink3, and keeping it running.
`SECURITY.md` covers the API's users, tokens and TLS and what to check before exposing a server
to the internet.

## 1. Install

Pick one.

**Debian package** (Debian 12, Ubuntu 22.04 and later; x86_64):

```sh
packaging/deb/build.sh                      # builds target/debian/olu_<version>_<arch>.deb
sudo apt install ./target/debian/olu_*.deb
```

The package installs `olud` and `olu-tui` in `/usr/bin`, the `olud` systemd unit (not enabled), the
soak-test timer (not enabled), the example configuration as `/usr/share/olu/olu.toml.example`, and
the documentation in `/usr/share/doc/olu`. It creates `/etc/olu` and `/etc/olu/secrets` (mode 0700).
Codec2 (for M17) comes from the distribution and is recommended by the package.

**Container image** (see `packaging/docker/README.md`):

```sh
docker build -f packaging/docker/Dockerfile -t olu .
docker compose -f packaging/docker/compose.yaml up -d
```

**From source** (Rust 1.85 or later):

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

Start from the example, or import an HBLink3 setup:

```sh
sudo olud import-hblink /opt/hblink3/hblink.cfg /opt/hblink3/rules.py \
     --secrets-dir /etc/olu/secrets > /etc/olu/olu.toml
sudo olud check --config /etc/olu/olu.toml
```

The import writes each passphrase to its own file in `--secrets-dir` (mode 0600) and refers to it
with `passphrase_file`. It also turns HBLink3's usual parrot setup into the built-in echo
(`docs/builtins.md`). Read the result before starting: the import keeps every system, and you may
want only some of them.

Settings worth setting on a server:

```toml
[global]
data_dir = "/var/lib/olu"     # recent calls survive restarts; needed for callsign_lookup
callsign_lookup = true        # callsigns and names for DMR IDs, from RadioID.net (refreshed daily)

[api]
listen = "127.0.0.1:8080"
users_file = "/var/lib/olu/users.toml"
audit_file = "/var/lib/olu/audit.log"
```

### Secrets with systemd

The service runs as a throwaway user (`DynamicUser`) that cannot read `/etc/olu/secrets`. Hand each
secret over as a credential in a drop-in (`systemctl edit olud`):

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

Add the first web UI user. `olud user` writes the users file, and olud reads it when it starts:

```sh
sudo olud user add admin --role admin --config /etc/olu/olu.toml   # asks for the password
sudo systemctl restart olud
```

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
sudo olud check --config /etc/olu/olu.toml && sudo systemctl restart olud
```

Rolling back is putting the old binary back and restarting. Configuration changes that a newer
version adds are optional settings, so an older version reads a newer file as long as the new
settings are not used.

## 7. Keeping an eye on it

- `systemctl status olud` and `journalctl -u olud`: the service has a watchdog and restarts olud if
  it stops answering.
- The web UI dashboard; `olu-tui` over SSH.
- Prometheus and Grafana: `docs/integrations.md`.
- The soak-test timer records memory, CPU, open files, systems down and dropped packets every five
  minutes, and `olu-soak.py report` summarises them (`packaging/soak/README.md`). Running it for
  the first weeks of a new server shows a leak or a flapping link before it matters.
