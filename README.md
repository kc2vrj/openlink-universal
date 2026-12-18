# OpenLink Universal (OLU)

OLU is a multiprotocol router and transcoder for amateur-radio digital voice networks. One daemon,
`olud`, runs DMR masters and peers, reflectors for every common mode, and AllStar nodes. It bridges
talkgroups between them, in the same mode or across modes, and has a web UI to run it all. It is
written in Rust and replaces HBLink3: it imports an existing `hblink.cfg` and `rules.py`.

## What it does

- **DMR:** Homebrew master and peer, OpenBridge, IPSC links to c-Bridges and Motorola repeaters
  (`docs/ipsc.md`), and talkgroup bridges with HBLink3's rules
  (static and talk-activated talkgroups, timers, slot and talkgroup rewriting, ACLs).
- **Reflectors and links:** M17, YSF, NXDN, P25 Phase 1 and D-STAR (DExtra, DCS, DPlus), either
  as a reflector that hotspots connect to or as a client linked to someone else's.
- **AllStar:** IAX2 links to AllStarLink nodes, and hub nodes registered with the network that
  any node can link to (`docs/allstar-hub.md`). USRP for local app_rpt and DVSwitch setups.
- **EchoLink:** an EchoLink node that stations connect to and that links out to other nodes and
  conferences, joined to an analog bridge (`docs/echolink.md`).
- **Cross-mode bridges:** one conversation across DMR, D-STAR, YSF, NXDN, P25, M17 and analog
  (AllStar, USRP). AMBE+2 passes between DMR, NXDN and YSF without re-encoding; other pairs are
  transcoded. Speakers keep their callsign or DMR ID across modes.
- **Built in:** a parrot (echo), National Weather Service alerts read aloud, and scheduled spoken
  announcements (`docs/builtins.md`).
- **Running it:** a web UI and a terminal console (`olu-tui`) with users and roles, a REST API
  with WebSocket events, Prometheus metrics, a Grafana dashboard, and Home Assistant and Node-RED
  examples (`docs/integrations.md`). Changes apply live and restart only what they touch.
- **Made for the internet:** per-source rate limits, login lockouts and a sandboxed systemd unit
  (`SECURITY.md`).

## Status

Version 0.1.0, before the first release. Every protocol is tested against independent
implementations (HBLink3, MMDVMHost and its gateways, urfd, Asterisk app_rpt), and OLU runs a live
server: DMR masters, Brandmeister and TGIF links, D-STAR reflectors and AllStar hubs. Not tested
yet: radios attached directly, DVSI vocoder chips, and ARM64. `TEST_RESULTS.md` lists every test
with its date and result; `ROADMAP.md` lists what is left.

## Quick start

Build from source (Rust 1.85 or later):

```sh
cargo build --release -p olud -p olu-tui
cp configs/example.toml olu.toml        # or import from HBLink3, below
# in olu.toml, under [api], set users_file = "users.toml"
./target/release/olud user add admin --role admin --config olu.toml   # asks for a password
export OLU_LOCAL_PASSPHRASE='choose-one'   # the passphrase hotspots use on the LOCAL master
./target/release/olud check --config olu.toml
./target/release/olud run --config olu.toml
```

Then open the web UI at the `[api] listen` address (`http://127.0.0.1:8080/` in the example) and
log in. To create the administrator in the browser, skip `olud user add` and use the one-time setup
code printed when `olud run` starts. Point a hotspot at this host, port 62031, with that passphrase. The example's other
links are off until you fill in their addresses and secrets.
`olu-tui --url http://127.0.0.1:8080 --user admin` gives the same controls in a terminal.

Moving from HBLink3:

```sh
./target/release/olud import-hblink hblink.cfg rules.py --secrets-dir secrets > olu.toml
```

For a server, use the Debian package or the container image and run olud under systemd.
`docs/deployment.md` covers installing, codecs, firewalls, upgrades and monitoring.

### Codecs

Same-mode bridging needs nothing extra, and M17 uses Codec2 from the system library. Cross-mode
bridges with D-STAR, DMR, YSF, NXDN or P25 need AMBE and IMBE vocoders, which OLU does not ship:
build the `tcd` provider from your own tcd checkout, or use a DVSI device (`CODEC_SUPPORT.md`).

## Documentation

| Document | Covers |
|---|---|
| `docs/deployment.md` | installing (Debian package, container, source), configuration, moving from HBLink3, upgrades |
| `docs/web-ui.md` | the web UI's pages and what each one changes |
| `configs/example.toml` | every setting, with comments |
| `docs/allstar-hub.md` | AllStar hub nodes: registration, linking, stats |
| `docs/ipsc.md` | IPSC links: joining a c-Bridge, running an IPSC network |
| `docs/echolink.md` | the EchoLink node: settings, ports, loops, the web page |
| `docs/builtins.md` | echo, weather alerts, announcements |
| `docs/integrations.md` | API tokens, Prometheus and Grafana, Home Assistant, Node-RED, XLX directory |
| `SECURITY.md` | users, roles, tokens, TLS, and a checklist for internet-facing servers |
| `PROTOCOL_SUPPORT.md`, `CODEC_SUPPORT.md` | each protocol and vocoder, and how it was tested |
| `COMPATIBILITY.md`, `docs/hblink3-parity.md` | the software OLU was tested against; HBLink3 feature by feature |
| `ARCHITECTURE.md`, `DEVELOPMENT.md` | how the code is laid out; building and testing |
| `CHANGELOG.md` | changes |

## Source, issues and contributing

Code: https://github.com/kc2vrj/openlink-universal (mirrored from
https://git.nannery.pro/pnannery/openlink-universal). Report bugs and ask questions in GitHub
issues; report security problems privately (`SECURITY.md`). Pull requests are welcome:
`DEVELOPMENT.md` covers building and testing.

## Licence

GPL-3.0-or-later (`LICENSE`). `NOTICE` and `THIRD_PARTY_LICENSES.md` credit the projects OLU
learned from or was tested against.
