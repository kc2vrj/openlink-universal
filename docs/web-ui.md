# The web UI

olud serves its web UI at the `[api] listen` address. Without `api.users_file` it is read-only
and open (keep it on loopback). With users, everyone logs in, and what they can change depends
on their role:

- **readonly:** sees every page except Config, MCP, Audit and Keys.
- **operator:** can also enable and disable systems, connect and disconnect AllStar nodes, edit
  and play announcements, and reload the configuration from disk (through the API).
- **admin:** can change everything: add, edit, rename and remove systems, bridges, reflectors,
  links and users, and edit the configuration file.

The top bar has Dashboard, Routing and the MCP guide, and three menus: **Networks** (systems and each network's
page), **Services** (talkgroups, announcements, weather) and **Admin** (host, codecs, logs,
configuration, users, MCP, audit). Pages a role cannot open are left out.

Every change is checked before it is applied, saved to the configuration file with its comments
kept, and recorded in the audit log. A backup of the file is made first. Only the systems a
change touches restart; links on the others carry on. `SECURITY.md` covers users, tokens and TLS.

## Create the first administrator

If `api.users_file` is configured and contains no users, start `olud` and open the web UI over HTTPS
or through a direct loopback connection with no trusted proxies configured. Copy the one-time setup code from the daemon's startup output
(`journalctl -u olud` on systemd), then enter it with a username and password. The UI signs you in
after the account is saved. Restarting before setup finishes generates a new code. With users
already configured, the UI opens the normal login page.

## Pages

| Page | Shows | Changes (role) |
|---|---|---|
| **Dashboard** | who is talking now, recent calls, each network with its hotspots and repeaters, warnings | — |
| **Systems** | every system: mode, state, peers or linked stations, dropped packets | enable or disable (operator) |
| **Routing** | the bridges between systems, as a graph (a list on phones); a route test | add, edit, rename and remove DMR, same-mode and cross-mode bridges (admin) |
| **Talkgroups** | each talkgroup with every mode on it | create or rename a talkgroup and choose which masters, slots and other modes carry it (admin) |
| **D-STAR** | reflector links and their modules | search the public reflector lists; add, move, rename and remove links (admin) |
| **Reflectors** | built-in M17, YSF, NXDN, P25 and D-STAR reflectors, with connected stations and how to connect | add, change, start and stop, remove (admin) |
| **AllStar** | AllStar nodes and hubs: registration, linked nodes, nodes kept linked | connect and disconnect nodes, keep a node linked (operator); add, edit, rename and remove nodes, set the node password (admin). See `docs/allstar-hub.md` |
| **EchoLink** | the EchoLink node: directory login, connected stations, nodes kept linked | start and stop (operator); connect, disconnect, keep a link, add, edit, rename and remove the node, set the password (admin). See `docs/echolink.md` |
| **OpenBridge** | OpenBridge connections: target, network ID, local port, state, and the talkgroups accepted from the other side | add, edit and remove; the passphrase is stored as a secret file (admin) |
| **IPSC** | IPSC links to c-Bridges and Motorola repeaters, and IPSC networks run here: role, master, peer ID, slots, members and their state | add, edit and remove; the key is stored as a secret file (admin). See `docs/ipsc.md` |
| **Weather** | alerts in effect per area | find NWS zones by "City, ST" or ZIP code, add, rename and remove areas (admin). See `docs/builtins.md` |
| **Announcements** | scheduled announcements, with a preview | add, edit, remove and play now (operator) |
| **Codecs** | codec providers and what each gives; transcoder load per cross-mode bridge | — |
| **Host** | CPU and memory used, network interfaces | — |
| **Logs** | olud's recent log lines | — |
| **Users** | your account; for admins, every user and API token | change your password; add users and tokens, set roles (admin) |
| **MCP** | the MCP server: its address, access tokens, and what may be changed through it | switch it and editing on or off, tick items editable, create and cancel tokens (admin). See `docs/mcp.md` |
| **MCP guide** | for everyone: what the MCP server is, how to connect an app, and a lookup to try | — |
| **Config** | the configuration file | edit, check and apply; reload from disk; restore a backup (admin) |
| **Audit** | who changed what, from where, and whether it worked | — |

## Secrets typed in the UI

Node passwords (AllStar), the EchoLink password, OpenBridge passphrases and IPSC keys typed on their
pages are never written to `olu.toml` and never shown again. They go to their own files (mode 0600) in
`global.data_dir`, or beside the configuration file without one, and the configuration refers to them
with `passphrase_file`.

Each new password gets a file of its own, such as
`openbridge-NAME.20261229T153000000Z-1a2b3c4d.pass` (`allstar-`, `echolink-`, `openbridge-` and
`ipsc-…key`). It is saved together with the configuration that names it: if the change is refused or
fails, or olud stops halfway, the configuration still names the previous password. A configuration
backup keeps the passwords it was made with. When a password is next typed on a page, files that
neither the configuration, a backup, nor a copy beside it (`olu.toml*`) names any more are removed.
Files with other names, also those of earlier versions (`openbridge-NAME.pass`), are left alone.

## Reflectors and Weather

**Reflectors** shows visitors who is linked to each built-in reflector, by mode: callsign, how long
they have been connected and when they were last heard. Logged in, the page also manages the
reflectors.

**Weather** shows each area of the `weather` systems with the alerts in effect, and a radar map with
the areas outlined; logged in, also each area's PBX numbers (page groups, phones), how their last
call ended, and (admins) a Test call button. Admins add numbers in the area editor ("Also call").
The map and the full text of an alert are fetched by the visitor's own browser,
from OpenStreetMap (tiles) and NOAA/NWS (radar, outlines, alerts); olud does not relay them.

## A public dashboard

With `api.public_dashboard = true`, the Dashboard, Routing, Systems, Reflectors and Weather pages
open without logging in, with nothing to change on them. IP addresses are left out by the server, also inside
status text; logs, host statistics and the configuration still need a login.
