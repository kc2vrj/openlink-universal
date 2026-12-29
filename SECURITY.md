# Security

OpenLink Universal is built to run on a host that faces the internet. This page covers what it
protects against, what the protocols themselves cannot protect against, and how to deploy it.

## Network protocols

- The legacy ham protocols have weak authentication, or none at all:
  - HBP (DMR): SHA-256 of a salt and a passphrase.
  - OpenBridge: HMAC-SHA1 with a shared key.
  - D-STAR, YSF, NXDN, P25 and M17 reflectors: none.

  Expose only the ones you need. Put links between sites on a VPN (WireGuard, Tailscale).
- Parsers are bounds-checked and never panic: malformed packets are counted and dropped.
  - The test suite sends random and mutated datagrams to every listener of a running daemon
    (`crates/olud/tests/hostile.rs`, 360 000 per run). It checks that nothing panics, every
    system keeps answering, and memory stays flat.
- Every UDP listener goes through a guard before any protocol code runs:
  - Allow and deny lists per system: `allow = ["192.0.2.0/24"]`, `deny = [...]`.
    Denied packets are dropped silently.
  - A per-source packet rate: `global.max_pps_per_source`, default 1000/s with a burst of
    twice that. Override it per system with `max_pps_per_source`; 0 turns it off.
  - The guard tracks at most 16 384 sources. Sources beyond that share one bucket, so a flood
    from spoofed addresses cannot grow memory.
  - Drops are counted per system (`olu_system_dropped_denied_total`,
    `olu_system_dropped_rate_limited_total`). They are logged once a minute, never per packet.
- Logging is bounded. Protocol events (logins, links, rejections) are capped at 20 lines per
  system per 10 s. The rest are counted and reported in one line, so a flood cannot fill the
  disk through the log.
- DMR master (HBP):
  - Once a peer has logged in, packets claiming its ID from any other address are rejected.
  - Half-finished logins do not hold `max_peers` slots. They are capped, and expire after 10 s.
  - Five wrong passphrases from one address within a minute lock that address out for
    5 minutes. During the lockout its logins get no answer.
- Reflectors (M17, D-STAR, YSF, NXDN, P25):
  - `max_clients` caps clients in total.
  - One IP address may hold at most 16 clients, enough for hotspots behind one NAT. A spoofed
    flood from one address cannot fill the reflector.
- IAX2:
  - Inbound calls are answered only when they match an accept rule (user and number). On the
    AllStar profile the caller's node must also be on the rule's `from` list; an empty list
    admits nobody.
  - Call tokens are required by default, against spoofed-source call floods.
  - MD5 challenge/response is the only authentication offered or answered; there is no
    plaintext.
  - Registration always needs the peer's secret, so nobody else can take over a peer's name and
    its calls.
  - Five failed authentications from one address within a minute lock it out for 5 minutes.
  - Open transactions are capped: 1024 in all, 16 per address.
  - MD5 is weak: keep IAX2 on trusted networks or behind a VPN.
- External transmission is off by default. Routes to RF or to external networks must be enabled
  explicitly.
- Encrypted traffic (P25 ALGID ≠ 0x80, DMR privacy) is rejected and never decrypted.
- Web requests olud makes use HTTPS, but for the XLX directory (`xlx_callhome.server_url`), whose
  server offers none.
- Secrets come from environment variables or `*_file` references. They are never logged and
  never committed.

### Spoofed sources

UDP source addresses can be forged. A forged link request makes a reflector send its traffic to
the forged address. OLU limits how much one forged address can draw:
- the per-source packet rate bounds what it can trigger;
- the 16-clients-per-address cap bounds how many links it can hold;
- clients that stop polling are dropped.

None of the reflector protocols can prove where a packet came from. If a reflector only serves
known users, an `allow` list or a VPN removes this risk entirely.

## Management API and web UI

- Where it listens:
  - The API listens on loopback by default.
  - On any other address, `olud check` and startup refuse the configuration unless both hold:
    - users are configured (`api.users_file`);
    - TLS is set (`api.tls_cert` and `api.tls_key`), or a TLS-terminating proxy is named in
      `api.trusted_proxies`.

    `api.insecure = true` overrides this, for a network you control.
  - Without users, the API is read-only and needs no login.
- Users:
  - Passwords are stored as Argon2id hashes in `api.users_file`, which is written with mode 0600.
  - Passwords must be at least 10 characters.
  - Failed logins are limited per client address: 5 in 5 minutes.
  - Failed logins are also limited per user, from any address: 20 in 15 minutes. Past that,
    that user's password logins pause for the rest of the window; API tokens still work.
  - At most 4 password checks run at once. Each Argon2 check takes about 19 MiB and tens of
    milliseconds, so a flood of logins cannot exhaust memory or CPU.
- Sessions are random 256-bit tokens. Only their SHA-256 hashes are kept, in memory and in
  `users.sessions.json` next to the users file (mode 0600), so restarting olud does not log anyone
  out.
  - A session ends `api.session_hours` (default 12) after it was last used: one in use is renewed
    once less than half its time is left. Logging out ends it at once.
  - Changing a user's password ends that user's sessions, and deleting a user ends them too.
  - Demoting a user takes effect at once.
- API tokens (for Prometheus, Home Assistant and scripts) are shown once and stored as SHA-256
  hashes. They are taken from the `Authorization` header only. The one
  exception is `/mcp/TOKEN`, for AI apps that cannot send a header: it takes MCP tokens only, which
  reach nothing but the MCP tools. Prefer the header, and replace such a token if its address leaks.
- The admin Keys page uses the optional `api.keys_file` setting. Choose a dedicated file in
  the daemon's writable state directory. Writes use mode 0600. The page sets file entries.
  Configure each integration separately and keep the key store out of shell and service
  environment-file configuration. An existing installation can copy its previous key
  entries into the configured file without changing its existing secrets file.
- Roles:
  - readonly: looks at status, calls, logs and codecs.
  - operator: also enables and disables systems and reloads the configuration.
  - admin: also edits the configuration, users and tokens, and reads the audit log.
  - The last admin cannot be deleted or demoted.
- The session cookie is HttpOnly and SameSite=Strict, and Secure whenever the client used
  HTTPS. A change made with the cookie also needs the `X-OLU-CSRF: 1` header. A WebSocket from
  another origin is refused.
- Every response carries:
  - a strict Content-Security-Policy;
  - `nosniff`, `frame-ancestors 'none'`, `X-Frame-Options: DENY` and `no-referrer`;
  - cross-origin opener and resource policies;
  - HSTS, over HTTPS.

  The UI loads no third-party code.
- Limits for a server that faces the internet:

  | Limit | Value |
  |---|---|
  | Connections | 1024 in all, 64 per client address (a trusted proxy is exempt from the per-address cap) |
  | Request headers | must arrive within 10 s (64 KiB at most) |
  | Idle connection | closed after 120 s with nothing received (the event stream pings every 30 s) |
  | Request | answered within 30 s, body at most 1 MiB |
  | Request rate | `api.max_requests_per_second` per client, default 50/s with bursts of 100; over it, `429` with `Retry-After` |
  | Event streams (WebSocket) | 256 in all, 16 per client, messages from the client at most 64 KiB |
  | TLS handshake | 10 s |
  | HTTP/2 streams | 64 per connection |

- Behind a reverse proxy, list the proxy in `api.trusted_proxies` (addresses or CIDR blocks).
  - OLU then takes the client's address from the right-most `X-Forwarded-For` entry that is not
    itself a trusted proxy. A client cannot choose its own address by sending that header.
  - It takes the scheme from `X-Forwarded-Proto`, so the cookie is Secure and HSTS is sent.
  - Login limits, rate limits and the audit log then see real clients rather than the proxy.
  - From any other address, those headers are ignored.
- The audit log is `api.audit_file`: JSON lines, plus the last 1000 entries in memory.
  - It records logins (including failures and lockouts), configuration changes, reloads
    (including SIGHUP), rollbacks, enabling or disabling systems, and changes to users and
    tokens.
  - It never contains passwords, tokens or configuration text.
  - It rotates at 16 MiB, keeping 5 old files (`.1` is the newest).
- Configuration changes made through the API:
  - The file is validated, backed up (`backups/` next to it, keeping the newest `api.backups`),
    then replaced atomically.
  - If the new configuration fails to start, the previous file is put back and the previous
    configuration is started again.

## Running the daemon

`packaging/systemd/olud.service` was checked on Debian 12 (systemd 252), where
`systemd-analyze security` rates it 1.4 ("OK").
- It runs as a throwaway unprivileged user (`DynamicUser`), with no capabilities and
  `NoNewPrivileges`.
- It gets a read-only view of the system, private `/tmp` and devices, and no kernel tunables,
  modules, logs or clock.
- A seccomp allow-list (`@system-service`, minus privileged, mount, debug and similar groups)
  limits its system calls.
- Only IPv4, IPv6 and Unix sockets are allowed.
- Ceilings: 8192 files, 512 tasks and 1 GiB of memory, so a flood cannot take the host down
  with it.
- Watchdog: `Type=notify` with `WatchdogSec=30`.
  - olud pings systemd only while its runtime and status lock are healthy.
  - In the test, a frozen daemon was killed and restarted within the watchdog period.
  - `systemctl reload olud` re-reads the configuration (SIGHUP). Stopping says goodbye to
    peers.
- The unit's comments cover a DVSI USB stick (it needs the device) and saving the configuration
  from the UI (it needs a writable configuration file).

## Deploying on the internet

1. **Open only the ports you use.** Each system listens where its `listen` says. The example
   configuration uses these UDP ports:

   | Port | Protocol |
   |---|---|
   | 62031 | HBP master |
   | 62035 | OpenBridge |
   | 17000 | M17 |
   | 42000 | YSF |
   | 30001 | DExtra |
   | 41400 | NXDN |
   | 41000 | P25 |
   | 4569 | IAX2 |

   The usual D-STAR ports are 30001 (DExtra), 30051 (DCS) and 20001 (DPlus). USRP should stay
   on loopback or a LAN. An nftables sketch:

   ```
   table inet olu {
     set olu_udp { type inet_service; elements = { 62031, 42000, 17000 } }
     chain input {
       type filter hook input priority 0; policy drop;
       ct state established,related accept
       iif lo accept
       udp dport @olu_udp accept
       # OpenBridge and IAX2 only from known partners (or only over the VPN):
       ip saddr 198.51.100.10 udp dport { 62035, 4569 } accept
       tcp dport 22 accept      # however you administer the host
     }
   }
   ```

2. **Keep partner links private.** For OpenBridge and IAX2 links to known partners, prefer a
   WireGuard or Tailscale tunnel. Otherwise set `allow = [...]` on those systems to the
   partners' addresses.
3. **Publish the web UI through HTTPS only.** Either:
   - set `api.tls_cert` and `api.tls_key` and listen on a public address; or, better,
   - keep `api.listen` on loopback or a private address, put a reverse proxy or tunnel in
     front (nginx, Caddy, Traefik, or a tunnel from a VPS), and list the proxy's address in
     `api.trusted_proxies`.

   Leave `metrics_public` and `public_dashboard` off unless you mean to publish them.
   `public_dashboard` lets anyone read the Dashboard and Routing pages' data (`/systems`,
   `/lastheard`, `/bridges`, `/topology` and the call and system events): every IP and socket
   address in it is blanked, and logs, host statistics, warnings, codecs, route tests and the
   configuration still need a login. Callsigns, talkgroups and system names are shown. Scrape
   `/metrics` with a readonly token.
4. **Lower the limits to fit your traffic.** Size `max_clients`, `max_peers`,
   `max_pps_per_source` and `api.max_requests_per_second` for your users.
   - One voice stream is about 17 packets/s (DMR) to 50 packets/s (D-STAR, M17).
   - Watch `olu_system_dropped_rate_limited_total` after a change.
5. **Watch it.** The Grafana dashboard (`packaging/grafana/`) graphs dropped packets by reason.
   `GET /api/v1/warnings` lists risky settings.
6. **Keep it current.** Run `cargo audit` against `Cargo.lock` before each release; the latest
   result is in `TEST_RESULTS.md`.

Report vulnerabilities privately through GitHub's private vulnerability reporting
(https://github.com/kc2vrj/openlink-universal/security/advisories/new), not in a public issue.
