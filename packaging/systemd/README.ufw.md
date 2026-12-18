# Automatic UFW rules

On a Linux host with UFW, install the optional listener firewall service with Python 3.11 or later.
Run these commands from the repository root.

```sh
sudo install -D -m 0755 packaging/systemd/olu-ufw.py /usr/local/lib/olu/olu-ufw.py
sudo install -m 0644 packaging/systemd/olu-ufw.service packaging/systemd/olu-ufw.path packaging/systemd/olu-ufw.timer /etc/systemd/system/
sudo python3 /usr/local/lib/olu/olu-ufw.py --dry-run /etc/olu/olu.toml
sudo systemctl daemon-reload
sudo systemctl enable --now olu-ufw.path olu-ufw.timer
sudo systemctl start olu-ufw.service
```

The service watches the saved configuration at `/etc/olu/olu.toml`. Edit the installed
path and service units together if your daemon uses another file. The timer also retries
changes and refreshes OpenBridge DNS. The radio daemon keeps its existing privileges.

Configured DMR masters, reflectors, IAX2 listeners, EchoLink nodes (voice 5198/udp and control 5199/udp), and OpenBridge endpoints receive UDP
rules. OpenBridge rules allow only the configured peer IP addresses. Listener address
allowlists are respected, and loopback listeners are skipped. API and SSH ports stay
under administrator control. Installing the helper opts the host into opening public
listener ports from the OpenLink config, so grant permission to edit that config only
to trusted operators.

Firewall rules stay in place while a listener is disabled or stopped. When a listener is
removed or moved, the service removes its obsolete rules
marked `OpenLink managed listener`. Existing manual rules retain their ownership.
Use `journalctl -u olu-ufw.service` and `sudo ufw status numbered` to verify changes.
