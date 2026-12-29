# Changelog

## Unreleased

- Building needs Rust 1.88 (was 1.85).
- **Changed:** `/api/v1/events` refuses a token in its address (`?token=`), as addresses end up in
  logs. Send `Authorization: Bearer TOKEN`. The Node-RED flow does: import it again, and take the token
  out of `OLU_EVENTS_URL`.
- A password typed on a page is saved in one step with the configuration that names it, in a new
  file each time. A change that fails or is interrupted leaves the previous password in use, and a
  configuration backup keeps the passwords it was made with.
- `GET /api/v1/ready` tells whether every enabled system is up (200 or 503).
- AllStar status reports go over HTTPS.
- Replaced dependencies with known soundness problems or no maintainer (`lru`, `paste`,
  `rustls-pemfile`). CI fails on any such notice, checks weekly, and pins everything it downloads;
  release files carry a signed statement of where they were built.
- `docs/deployment.md` describes a full backup and restore.
- The web pages catch up on calls missed while disconnected, notice a connection that died (after sleep
  or a network change), and ask every 5 s where live updates are blocked. No reload is needed.
- DMR calls show how strongly the repeater or hotspot received them, in dBm, where it measures that:
  live on the dashboard, then the call's average (`rssi_dbm` in the API, `call_signal` events).
- Added an MCP server at `/mcp`, off by default: talkgroups, reflectors, connected stations and radio settings to look up,
  and, with an access token, changes to what the new MCP page marks editable. See `docs/mcp.md`. An
  older olud refuses a configuration with an `[mcp]` section.
- Talkgroups and bridges can be renamed on the Talkgroups and Routing pages (`rename_to` over the
  API). A talkgroup's cross bridge, announcements and MCP mark follow it. Renaming a cross bridge
  restarts only that bridge.
- A new weather area's talkgroup goes on both slots of the masters by default.
- Added opt-in D-STAR GPS-A forwarding to APRS-IS from selected direct RF gateways.
- The same gate sends M17 positions (GNSS data in the META field, specification version 2), YSF
  positions (V/D voice data channel) and DMR positions (GPS Info in embedded signalling).
- D-PRS works out the APRS-IS passcode from the login's callsign when `passcode_file` is left out, and
  the Keys page has a passcode generator.
- `stations = ["*"]` in a D-PRS source reports every station; `address` and `peer` are optional.
- `show_on_map` under `[global.dprs]` shows those stations on the Weather page's map to logged-in
  users. It works without an APRS-IS login too; nothing is then sent.
- D-PRS reads NXDN positions (Icom and Kenwood data calls) from gateways linked to an NXDN
  reflector, with callsigns from RadioID.net's NXDN ID list.
- OpenBridge calls refused by the talkgroup, subscriber or slot rules have their own counter
  (`olu_system_dropped_filtered_total`) and one log line per call with the reason and talkgroup.
  They were counted as malformed.
- The `tcd` vocoder library no longer loses over 500 KB each time a vocoder starts. Rebuild it
  with `providers/tcd/build.sh` and restart olud.
- A DMR call accepted on a talkgroup that no bridge carries no longer keeps a second copy of the
  same call, arriving on a linked system, from being bridged.
- The OpenBridge page shows and edits which talkgroups a link accepts (`tg_ts1` and `tg_ts2` of its
  `[system.acl]`), and how many packets it refused.
- `status_checkers` under `[global]` lists services that test DMR masters by logging in without the
  passphrase; their refused logins are no longer logged as warnings.
- `olu_process_swap_bytes` reports olud's memory in swap, and the soak recorder counts it.
- The install script verifies the package checksum and can install a named release.

## 1.1.0-beta.1

- Added interactive and non-interactive setup with `olud init`. Setup validates the configuration
  and preserves existing files. The web UI can create its first administrator with a one-time
  setup code from the service log.
- Added `olud ports`, listener labels in the web UI, and example configs for a DMR master,
  TGIF, independent reflectors, and a multi-mode hub.
- Added Debian 12 amd64 package smoke tests for installation, startup, upgrade and removal.
  The package derives library dependencies from its binaries.
- Weather alerts to a PBX: an area can call page groups and phones on an Asterisk or FreePBX system
  over IAX2 with each new alert (`[[system.trunk]]` on a plain `iax2` system, `[[system.area.call]]`),
  with a Test call button on the Weather page.
- Public Reflectors page (who is linked, by mode, for how long) and public Weather page (alerts by area,
  with a radar map).
- Public dashboard: the Systems page is shown too. IP addresses inside status text (an OpenBridge's
  target) are now hidden from visitors as well; before, only whole address fields were.
- Web UI: the top bar groups its pages into menus, so none run off the side of the screen.
- IPSC (IP Site Connect), for c-Bridges and Motorola repeaters (`docs/ipsc.md`):
  - System modes `ipsc-peer` (join an IPSC network) and `ipsc-master` (run one), with
    authentication, the member list and peer-to-peer links, group and private voice on the slots
    linked. Voice becomes ordinary DMR inside OLU, so IPSC talkgroups go in any bridge.
  - IPSC page in the web UI and `/api/v1/ipsc`; the key is kept in a 0600 file in data_dir.
  - `olud check` checks IPSC keys (1-40 hex digits).
  - Tested against DMRlink in both roles; not yet against a c-Bridge.
- EchoLink (`docs/echolink.md`):
  - System mode `echolink`: an EchoLink node that stations and other nodes connect to and that
    links out, with directory login and station list, kept links, allow and deny lists, welcome
    text and a heartbeat timeout, mixed onto one analog bridge. A loop guard refuses a station
    that is also linked through an AllStar hub on this server.
  - EchoLink page in the web UI (a searchable connect box) and `/api/v1/echolink`; the password
    is kept in a 0600 file in data_dir.
  - `packaging/systemd/olu-ufw.py` opens 5198/udp and 5199/udp for an echolink system.
  - Interop kit (`interop/echolink/run.sh`) against a reference EchoLink node: 7/7 pass. Logged
    in to the live EchoLink directory and loaded its station list (2026-12-15).
- Phase 0: upstream/licence audit, ADRs, protocol/codec matrices, roadmap.
- Phase 1:
  - DMR Homebrew master and peer, and OpenBridge, as sans-IO state machines.
  - DMR LC FEC: BPTC(196,96), RS(12,9), Hamming, embedded LC.
  - Conference-bridge router with HBLink3 semantics, plus a loop guard.
  - TOML config, and import of HBLink3 hblink.cfg/rules.py via `olud import-hblink`.
  - The `olud` daemon with a read-only REST API, a systemd unit and CI.
  - Verified against independent implementations: LC FEC byte-exact vs MMDVMHost; HBLink3 interop
    harness (`interop/hblink3/run.sh`); `fake_repeater` interop tool.
  - Router event `LoopDropped` renamed `DuplicateDropped` (covers loops and multi-path duplicates).
- Phase 2 (M17):
  - `olu-m17` crate: base-40 addresses, CRC, LSF TYPE field, the 54-byte IP stream frame and the
    reflector control messages.
  - Sans-IO M17 reflector and reflector client.
  - Config modes `m17-reflector` and `m17-client`, and `[[m17_bridge]]` module bridges routed by a
    new M17 router (one stream per bridge, loop guard).
  - Last-heard records M17 callsigns and modules.
  - Interop: `interop/urfd/run.sh` against a locally built urfd; `m17_radio` test station.
- Phase 2 (YSF):
  - `olu-ysf` crate: FICH codec (CRC-CCITT, Golay(24,12), K=5 convolutional/Viterbi, interleave),
    byte-exact against a reference encoder; 155-byte data frame; poll, unlink, status and
    options packets.
  - Sans-IO YSF reflector and client.
  - Config modes `ysf-reflector` and `ysf-client`, and `[[ysf_bridge]]`.
  - The M17 router became the protocol-neutral same-mode bridge router (`olu-router::bridge`),
    used by M17 and YSF; `BridgeFrame` trait in `olu-core`.
  - API: reflector clients are under `clients`; same-mode bridges are under `pass_bridges`.
  - Interop: `interop/ysf/run.sh` against YSFGateway and YSFParrot; `ysf_station` test tool.
- Phase 2 (D-STAR, DExtra):
  - `olu-dstar` crate: radio header with CRC (matches a reference checksum), DSVT voice packets,
    DExtra link packets, and a sans-IO reflector and client.
  - DCS and DPlus link protocols: the reflector and client share a protocol-neutral codec.
  - Config modes `dstar-reflector` and `dstar-client` with `protocol = "dextra" | "dcs" | "dplus"`, and
    `[[dstar_bridge]]`.
  - Interop: `[PROTO=dcs|dplus] interop/dstar/run.sh` against urfd; `dstar_station` test tool.
- Phase 2 (NXDN):
  - `olu-nxdn` crate: NXDND/NXDNP/NXDNU packets, a one-TG reflector and a gateway-style client.
  - Config modes `nxdn-reflector` and `nxdn-client`, and `[[nxdn_bridge]]`.
  - Interop: `interop/nxdn/run.sh` against NXDNGateway and NXDNParrot; `nxdn_station` test tool.
- Phase 2 (P25 Phase 1):
  - `olu-p25` crate: network records, a one-TG reflector, a gateway-style client, and blocking
    of encrypted calls.
  - Config modes `p25-reflector` and `p25-client`, and `[[p25_bridge]]`.
  - Interop: `interop/p25/run.sh` against P25Gateway and P25Parrot; `p25_station` test tool.
- Phase 3 (USRP):
  - `olu-usrp` crate: USRP packets and a sans-IO point-to-point endpoint (key, unkey, silence
    timeout, text and DTMF events).
  - Config mode `usrp` and `[[usrp_bridge]]`.
  - Interop: `interop/usrp/run.sh` against an AllStarLink app_rpt node over chan_usrp;
    `usrp_station` test tool.
- Phase 3 (IAX2 / AllStar):
  - `olu-iax2` crate: RFC 5456 frames and IEs, G.711 µ-law/A-law, and a sans-IO endpoint that places
    and answers calls (call tokens, MD5, ACK/VNAK/retransmit, keepalives, redial).
  - AllStarLink profile: node linking with the `!NEWKEY1!`/`!NEWKEY!` keying modes and
    `!!DISCONNECT!!` on deliberate drops.
  - Config mode `iax2` (`profile = "plain" | "allstar"`, `[[system.call]]`, `[[system.accept]]`).
  - `[[analog_bridge]]` joins USRP and IAX2 systems (one router for 8 kHz PCM); `[[usrp_bridge]]`
    is still accepted. `olu_core::PcmFrame` is the shared frame.
  - Interop: `interop/iax2/run.sh` against Asterisk chan_iax2 and an app_rpt node.
  - IAX2 registration: `[[system.register]]` keeps a registration with a server (refreshed at 5/6
    of the granted period, released on shutdown); `[[system.peer]]` lets peers register with us,
    and `[[system.call]] peer = "<user>"` calls one at its registered address.
  - Receive jitter buffer per call (`jitter_ms`, default 60, 0 to turn it off): reorders voice,
    fills short gaps with silence, drops late frames. Its counters are in the status API.
  - `olu-codec` crate: G.711 (moved from `olu-iax2`) and GSM 06.10 full rate, bit-exact with the
    libgsm reference (`interop/gsm/run.sh`). IAX2 offers and accepts GSM; `codecs` sets the offer.
  - DTMF: `PcmFrame.dtmf` carries a digit between systems. IAX2 sends and receives DTMF frames
    (plain) and `D` link texts (AllStar); USRP sends and receives DTMF packets.
  - Virtual nodes: `[[system.call]] node` links from another of the system's nodes; accepts answer
    per node; `[[analog_bridge]]` members `SYSTEM:NODE` bridge one node.
  - USRP: µ-law voice received, `rx_gain_db`/`tx_gain_db`, lost/late counters in the status API.
- Fix: IAX2 timestamps fall behind the clock with a slow source (the far end's jitter buffer
  grows to match); they are re-stamped once 40 ms behind. The jitter buffer no longer overwrites
  frames stamped alike, and the last part-frame of a transmission is padded, not dropped.
- Phase 4 (codecs, started):
  - `olu-codec` provider interface (`Provider`, `Encoder`, `Decoder`, `Registry`) with the built-in
    codecs and a Codec2 provider that loads the Codec2 library at run time.
  - `[[cross_bridge]]`: M17 ↔ USRP/IAX2 through a transcoder in `olud` (decode once, encode once per
    mode; same-mode members passed through). `[codecs] codec2_library`.
  - `olud check` lists codec providers and fails on a cross bridge without a codec path.
  - Cross-mode matrix test `interop/matrix/matrix.sh`: 56 directions between DMR, NXDN, YSF,
    P25, D-STAR, M17, USRP and IAX2 (an AllStar link, with `AST`), each decoded independently.
  - `compare.py` tries sub-frame alignments (2.5 ms steps) and uses numpy when installed.
  - M17 output: a source that is not callsign-like (a radio ID, a node number) is replaced by the
    bridge callsign, since reflectors refuse it. `dstar_station` and `m17_radio` send on a fixed
    clock.
  - Cross bridges: `max_streams` (capacity admission, refusals counted as `over_capacity`);
    transcoder load in the status (`busy_us`, `max_us`); codec work moved off the async workers.
  - Phase 5 management API (`/api/v1`, OpenAPI description at `/api/v1/openapi.json`):
    - Users and roles (readonly, operator, admin), with Argon2id passwords, session cookies or bearer tokens, API tokens, login throttling and CSRF protection.
    - An audit log, optional TLS (rustls) and security headers.
    - Configuration editing: check, apply, reload (also on SIGHUP), backups and rollback, editing a single system or bridge with the file's comments kept, and enabling or disabling systems. Atomic writes, and the previous configuration is restored if the new one fails to start. Changes to `[api]` are flagged as needing a restart.
    - Live data: active calls, routing topology, codecs and device status, host CPU, memory and network, recent logs, and warnings (bridge loops, missing codecs, members that carry nothing, an exposed API).
    - Route tests, a WebSocket event stream, Prometheus `/metrics` and an optional public dashboard.
    - `olud user` manages users and tokens from the shell.
  - Web UI, served by olud at `/` (no build step, no third-party code, light and dark themes). Pages:
    - Dashboard: on air, last heard, warnings, load.
    - Systems: enable and disable, with peers and clients.
    - Routing: a visual graph, a bridge editor for every bridge kind, and route tests.
    - Codecs and transcoder load; host CPU, memory and network; live logs.
    - Configuration editor with check, apply, reload, backups and restore.
    - Users and API tokens; audit log.
    - A public dashboard when enabled.
  - `olu-tui`, a terminal console for use over SSH, with the web UI's controls through the same API:
    - Pages: dashboard, systems (enable and disable), routing (edit, create and delete bridges; route tests), codecs, host, logs, configuration (edit, check, apply, reload, backups and restore), users and tokens, audit log.
    - Edits open in `$VISUAL` or `$EDITOR` as TOML; olud checks every change before saving it.
    - Logs in with `--user` (password from `OLU_PASSWORD` or a prompt) or an API token in `OLU_TOKEN`; `--ca` trusts a private HTTPS certificate.
  - Integrations (`docs/integrations.md`):
    - A Grafana dashboard (`packaging/grafana`) and a Prometheus scrape job (`packaging/prometheus`).
    - A Home Assistant package (`packaging/home-assistant`): sensors and an enable/disable command.
    - A Node-RED flow (`packaging/node-red`): status, live calls from the event stream, and control.
  - `olu-tui`: last heard now lists the newest call first, as olud and the web UI do.
  - A bridge may now name a disabled system: that member is skipped until the system is enabled again, so a system can be switched off without editing its bridges.
  - DVSI provider (`olu-codec::dvsi`, `[[codecs.dvsi]]`):
    - Drives AMBE-3000/3003 chips: ThumbDV, DV3000 or USB-3000/3003 on a serial port, or an AMBEserver over UDP.
    - Does D-STAR AMBE and AMBE+2; the DMR 72-bit frame is made with OLU's FEC.
    - Allocates the chip's channels per rate and resets only the half (encoder or decoder) a new stream uses.
    - Reopens a device that went away, with a 5 s back-off; `olud check` identifies devices.
    - Tested only against OLU's emulator (`interop/dvsi`): no real chip has been tested.
  - Cross bridges encode once per vocoder. DMR, NXDN and YSF DN share one AMBE+2 encoder, and P25 and YSF VW one IMBE encoder, instead of one per mode. That cuts the work to a third.
  - IAX2: sent timestamps catch up with the clock only after 10 frames in a row more than 40 ms behind. Before, one late frame was enough: the sender then jumped ahead, Asterisk's jitter buffer inserted a made-up frame, and the audio after it played 20 ms late. The cross-mode test failed on this in 2 of 5 runs before the fix (YSF → IAX2, USRP → IAX2).
  - P25: no part of an encrypted call passes. Each call is held until its encryption status is
    known (up to 300 ms at the start of every call); before, up to one LDU1 could pass.
  - Remote hostnames are looked up again every 5 minutes and on failure every 10 s; a name that
    does not resolve no longer stops `olud` from starting; an IPv4 socket gets an IPv4 address.
  - YSF V/D mode 1 received in cross bridges (`Content::VoiceDmr`): its 72-bit AMBE+2 frames are
    passed without decoding. `ysf_vch build1` and `ysf_check` V/D mode 1 counts for the kit.
  - Codec benchmark `interop/xcode/bench.sh` (`codec_bench` example): encode/decode time per
    provider and the quality of single codecs and tandems; results in CODEC_SUPPORT.md.
  - P25 repeater test `interop/mmdvm/p25.sh` (P25Gateway + MMDVMHost; `p25_check` on MMDVMHost's
    P25 classes). Transcoded P25 calls end on a whole LDU (the last one completed with silence).
  - YSF Voice FR ("VW") in `[[cross_bridge]]`: `olu-codec::imbe` (the 7200 bit/s IMBE FEC),
    VW framing in `olu-ysf::voice` (interleave by formula; frames with data read), cross bridge
    `ysf_mode = "dn" | "vw"`. Pass-through now joins profiles of the same vocoder, so IMBE goes
    between P25 and YSF VW undecoded. Test `interop/mmdvm/ysf_vw.sh` with `ysf_vw` (DroidStar's
    VW code, built by `ysf_vw_build.sh`); `ysf_check` reads VW with MMDVMHost's IMBE FEC.
  - AMBE+2 passed between DMR, NXDN and YSF on a cross bridge without decoding:
    `olu-codec::ambe2` (DMR FEC: Golay(24,12)/(23,12), scrambling, interleave); status counter
    `passed`. Test `interop/mmdvm/ambe2.sh` (three repeaters, bit-exact); `dsd_dec.py dmr49`.
  - tcd shim interface 2: 49-bit frames taken straight from the encoder (tcd's packing read
    uninitialised memory into the last bit); `ambe2-dmr` frames get OLU's FEC. Rebuild the shim.
  - YSF V/D mode 2 in `[[cross_bridge]]`: `olu-ysf::voice` (whitening generated by its LFSR,
    the CSD and DCH data channels, the voice channel, a call builder); V/D mode 1 and VW refused.
    Repeater test `interop/mmdvm/ysf.sh` with `ysf_check` (MMDVMHost's YSF classes) and
    `ysf_vch` (urfd's voice conversion).
  - NXDN in `[[cross_bridge]]`: `olu-nxdn::voice` (LICH, SACCH and FACCH1 with their CRCs,
    49-bit AMBE+2 frames, a call builder); `nxdn_id` for 16-bit sources; transcoded calls carry
    the first NXDN member's talkgroup in the SACCH. Readdressed headers keep both FACCH1 copies
    and their CRCs consistent. Repeater test `interop/mmdvm/nxdn.sh` with `nxdn_check` (built on
    MMDVMHost's NXDN classes); `dsd_dec.py` decodes 49-bit frames (`ambe49`).
  - Repeater test `interop/mmdvm`: OLU's own MMDVM modem emulator (`modem_emu.py`, MMDVMHost's
    UDP modem link) records what MMDVMHost transmits and plays a radio's call to it; MMDVMHost
    and DMRGateway are built outside the repository. `dmr_check` gained `check-air` and
    `wakeup`. `compare.py` requires 80% overlap and searches negative offsets.
  - DMR in `[[cross_bridge]]` (members `SYSTEM:TS:TG`; AMBE+2 72-bit; full calls with header,
    superframes and terminator; privacy refused). `olu-dmr::burst` and the Golay (20,8) and QR
    (16,7,6) codes. `interop/xcode/dmr.sh` through HBlink3, with `dmr_check.cpp` (MMDVMHost's DMR
    classes) checking every burst; `fake_repeater` gained `bursts:`/`record:`; `speech.py` a
    peak level.
  - D-STAR in `[[cross_bridge]]` (AMBE 2400x1200; header, sequence, slow-data sync, last flag).
    `interop/xcode/dstar.sh` against urfd; `dsd_dec.py` checks 72-bit D-STAR/DMR frames with DSD's
    interleave tables and mbelib; `dstar_station` gained `ambe:`/`record:`.
  - MSRV is 1.85 (was declared 1.80, which the locked dependencies never allowed).
  - `tcd` provider: `providers/tcd/olu_tcd.cpp` and `build.sh` build `libolu_tcd.so` from the
    operator's tcd checkout (IMBE, D-STAR AMBE, AMBE+2); `[codecs] tcd_library` loads it.
  - P25 in `[[cross_bridge]]` (IMBE; LDU1/LDU2 records; `radio_id`). `interop/xcode/p25.sh` with
    P25Parrot and mbelib; synthetic speech fixture and envelope scoring (`speech.py`,
    `compare.py`, `mbe_dec.py`); stations gained `play:`/`rec:` and `imbe:`/`record:`.
  - Interop: `interop/codec2/run.sh` (bit-exact vs the reference tools), `interop/xcode/run.sh`
    (M17 ↔ USRP via urfd). `codec_file` example; `m17_radio` sends payloads from a file and records.
- Fix: `olud` stopped only on Ctrl-C; SIGTERM (systemd, `kill`) ended it without the goodbye each
  protocol sends (IAX2 HANGUP, unlinks). It now shuts down gracefully on both.
- Fix: locally assigned stream IDs (NXDN, P25, YSF, USRP) come from one process-wide counter.
  Before, two systems of the same kind started at the same ID, so a bridge between them dropped
  the second system's calls as duplicates.
- Phase 6 (hardening for internet exposure):
  - UDP guard on every listener: `allow`/`deny` lists and `max_pps_per_source` (global and per
    system), with a bounded source table. New metrics `olu_system_dropped_denied_total` and
    `olu_system_dropped_rate_limited_total`; dashboard, web UI and TUI show them.
  - DMR master: per-address lockout after 5 bad passphrases; half-finished logins expire and do
    not count toward `max_peers`.
  - IAX2: per-address lockout after 5 failed authentications; open transactions capped (1024,
    16 per address).
  - Reflectors: at most 16 clients per IP address.
  - Protocol event log lines capped per system (20 per 10 s, the rest counted).
  - HTTP:
    - connection caps, idle and header timeouts, a request timeout and a TLS handshake
      timeout;
    - a per-client rate limit (`api.max_requests_per_second`) and WebSocket caps with pings;
    - `api.trusted_proxies`;
    - more security headers.
  - API logins: a per-user lockout (20 failures in 15 minutes), at most 4 password checks at
    once, and input length limits.
  - Config: a non-loopback API needs users and TLS or a trusted proxy, unless `api.insecure`.
  - Audit log rotation (16 MiB, 5 kept).
  - systemd: `Type=notify` with a watchdog (`WatchdogSec=30`), a stricter sandbox and resource
    ceilings.
  - Hostile-traffic integration test; SECURITY.md rewritten with a deployment guide.
- Built-in services (`docs/builtins.md`):
  - `mode = "echo"`: a DMR parrot. It records a transmission and plays it back unchanged at its
    pace, after `delay_ms`.
  - `mode = "weather"`: National Weather Service alerts read aloud on each area's talkgroup:
    - as they are issued, on request (a key-up on the talkgroup), and optionally on repeat;
    - text-to-speech through any command (Piper or espeak-ng), then AMBE+2, then DMR;
    - it waits for a quiet talkgroup and leaves the group hangtime between calls.
  - Built-in systems need no `listen` or passphrase. They join bridges as a new router kind,
    `Internal`: many streams, on the slot each rule names.
  - `/api/v1/warnings` flags a weather system with no AMBE+2 encoder, no text-to-speech command,
    or an area talkgroup no rule carries. The web UI lists each area's alerts.
- `olud import-hblink`:
  - `--secrets-dir DIR` writes passphrases to 0600 files and refers to them with
    `passphrase_file`;
  - a peer to a local playback (parrot) server becomes the built-in echo.
- Cross bridges can join a DMR conference bridge: a member `"bridge:NAME:TG"` puts the
  transcoder into that `[[bridge]]` as one more rule, so every system on the conference is
  bridged to the other mode, and the conference's ON/OFF triggers still apply. Before, a DMR
  member could not also be in a conference bridge.

- Cross bridges level audio between vocoders: an AGC (target -18 dBFS per speech block, +15/-20 dB, gated) and a soft limiter on every decoded stream. Measured on real speech through tcd: DMR -> D-STAR no longer clips on loud input (464 clipped samples -> 0); output levels across a 30 dB spread of talkers now land within about 3 dB; Whisper word errors for quiet or loud talkers fall (e.g. D-STAR -> DMR loud 22% -> 15%, DMR -> D-STAR quiet 15% -> 7%), and never rise. Same-mode bridges and the echo pass frames unchanged, as before.
- Web UI dashboard redesigned for operators:
  - an on-air banner (who, which talkgroup and its name, where else it is heard, a timer);
  - a card per link or master (hotspots connected by callsign);
  - talkgroups by name with which systems carry them now;
  - recent activity with bridged calls merged into one row ("N0ABC on XRF020 D -> DMR TG 31340 CLUBNET"), with relative times;
  - server figures and warnings below.
- `global.data_dir`: recent calls (last heard) are saved there and survive restarts.
- `global.callsign_lookup`: callsigns and first names for DMR and P25 radio IDs, from the RadioID.net user list (kept in data_dir, refreshed daily). The dashboard shows them.
  In cross bridges, a speaker heard by callsign (D-STAR, YSF, M17, analog) is sent into DMR and P25 under their own radio ID from the list (their lowest ID that fits 24 bits, so not a hotspot's); a callsign not in the list keeps the bridge's `radio_id`.
  The other way, a DMR or P25 speaker goes into D-STAR, YSF and M17 under their callsign from the list.
- Cross bridges: `level_control` (default on) and `level_dbfs` (default -18) per bridge.
- Packaging: a Debian package (`packaging/deb/build.sh`) and a container image
  (`packaging/docker/`: Dockerfile, compose file), with `olud health` for container health checks.
  `docs/deployment.md`: installing, moving over from HBLink3, upgrades, monitoring.
- Soak test: `packaging/soak/` samples olud's metrics every 5 minutes and reports memory growth,
  CPU, restarts, systems down, drops and codec errors.
- State files (recent calls, the callsign list) are written owner-only whatever the umask.
- Fixed: audio from an AllStar node that was only in a cross bridge ("SYSTEM:NODE") never reached the bridge; it was tagged by node only when the node was also in an analog bridge. Found on a live AllStarLink 3 node.
- Cross bridges: a numeric source from analog (USRP, AllStar) is used as the DMR or P25 source only if it has 7 digits (a DMR ID, as DVSwitch sends); AllStar node numbers go out under the bridge's `radio_id`, and analog sources never as NXDN IDs.
- Cross bridges: a 300 Hz high-pass filter on analog input (`analog_highpass_hz`, 0 for none) removes CTCSS tones and hum before the vocoders. A live AllStar node passed its 141.3 Hz PL tone on (flat audio, no receive high-pass); the filter takes it down 26 dB with speech unchanged.
- D-STAR DCS reflectors answer a station under the name it linked to when that is another name for the same reflector (XLX, DCS, XRF or REF and the same number, e.g. XLX999 for DCS999): keepalives and the RPT2 of voice sent to that station carry it, as an XLX reflector does. DExtra and DPlus links do not name the reflector, so they keep the configured callsign.
- XLX directory registration ("call home"): an optional `[xlx_callhome]` section reports the reflector to the XLX directory (xlxapi.rlx.lu) every `push_secs` (default 600), the way the XLX dashboard does, so it appears in the XLX host list hotspots download. The ownership hash is created once and kept in `global.data_dir` (`xlx-callhome.hash`, mode 0600) instead of /tmp, so a reboot does not lock the name.
- YSF reflectors take an optional `reflector_id`, the 5-digit ID they report in status replies, so it can match the ID registered in the public host list (DVRef). Unset, it still comes from the name. Also on the Reflectors page as "Listed ID".
- OpenBridge passphrases longer than 20 bytes are cut to 20, as HBLink3 does. Before, a longer passphrase made every packet fail the HMAC check at an HBLink3 partner.
- Saving a configuration no longer drops D-STAR, M17 or AllStar links that the change did not touch: an unchanged reflector, reflector link or IAX2 system keeps its socket and linked stations across the engine restart. Before, a hotspot linked to a D-STAR reflector heard nothing for about a minute after any save, until it relinked.
- When olud stops, reflectors and IAX2 systems no longer say goodbye. Hotspots and AllStar nodes take a goodbye as a deliberate unlink and stay unlinked; a link that goes quiet they retry, so they come back on their own after a restart.
- Logins survive restarts: sessions are saved (as SHA-256 hashes) in `users.sessions.json` beside the users file, and a session in use is renewed, so it ends `session_hours` after the last use rather than after login. The web UI says when a login has ended and goes to the login page, instead of quietly dropping to the read-only view.
- Codec2 is also found as libcodec2.so.1.2 (Ubuntu 24.04, Debian 13) without a `codec2_library` setting.
- Reflectors page: add, change, start/stop and remove built-in M17, YSF, NXDN, P25 and D-STAR (DExtra, DPlus, DCS) reflectors that hotspots connect in to; shows connected stations and how to connect. API: GET/POST /api/v1/reflectors, PUT/DELETE /api/v1/reflectors/NAME.
- AllStar page: AllStar nodes on this server, with their links out and the nodes allowed to link in. API: GET/POST /api/v1/allstar, PUT/DELETE /api/v1/allstar/NAME.
- Removing a system also removes its bridge memberships (bridges left with too few members go too).
- Talkgroups page: every mode on a talkgroup in one place. Create a talkgroup, choose the DMR masters/peers and slots carrying it, and tick any other modes to join it (D-STAR modules, AllStar nodes, YSF, M17, NXDN, P25, USRP); the app keeps the `[[bridge]]` and its cross bridge in step (rules that stay keep their timers and triggers). API: GET/POST /api/v1/talkgroups, PUT/DELETE /api/v1/talkgroups/NAME.
- D-STAR page: reflector links managed from the web UI. Search the public reflector lists (XRF/XLX, REF, DCS) by name, link a module (optionally joining a cross bridge), move a link to another module, connect/disconnect, remove. One link per module: several modules of one reflector are several links, each with its own local port (30010-30099) and own module letter. API under /api/v1/dstar.
- Cross bridges: a noise expander on analog input (`analog_noise_reduction`, on by default) turns hiss and background noise down by up to 12 dB between words; speech is unchanged.
- Fixed: saving a DMR bridge from the Routing page wrote its `[[bridge.rule]]` tables above the bridges, and the file no longer parsed (the change was refused, nothing was written). Changed items keep their place; new ones go at the end.
- Routing page: a cross bridge lists DMR bridges (`bridge:NAME`) among its member choices, says what each member's second field takes, and explains a member that cannot work before saving (a DMR system already in a joined bridge, a bridge name where a slot and talkgroup belong).
- Web UI on phones: two-row header with a sideways-scrolling menu, a tappable bridge list in place of the routing graph, tables (systems, announcements) as cards, larger touch targets; desktop layout unchanged.
- Announcements (`mode = "announce"`): text read aloud into DMR bridges, on demand, once, daily or every N minutes, edited on the web UI's Announcements page with a preview; kept in data_dir, no restart. The router can send a built-in system's call into a named bridge (`route_into`) and say whether a bridge is quiet.
- Weather page in the web UI: alerts in effect per area, and for admins the areas themselves. Find a place's NWS zones by "City, ST" or ZIP code (`GET /api/v1/weather/lookup`), add, rename or remove areas, and set each one's talkgroup and slot; the DMR bridges carrying them change in the same save (`PUT /api/v1/weather/SYSTEM`). New `geocoder` setting; two areas may no longer share a talkgroup and slot.
- Each cross bridge runs on its own thread at nice +5, so codec work yields to routing on a busy host: under 10 transcoded calls, passthrough's longest delay fell from 31-39 ms to 22-23 ms.
- `interop/load/run.sh` and the `dmr_load` example: a load test against the design targets (500 endpoints, 100 rooms, 50 calls, 10 transcoded); results in docs/benchmarks.md.
- Cross-mode bridges make their vocoders while idle, ready for the next call: starting them took 6–10 ms on the first frame of every call (an AMBE+2 encoder alone about 6 ms); now the first frame takes as long as any other (about 1 ms).
- `api.public_dashboard` now opens the real Dashboard and Routing pages without a login (a "Log in" link for the rest), from the systems, last heard, bridges and topology endpoints and a guest event stream, all with addresses blanked; logs, host statistics, warnings, route tests and configuration still need a login.

- Saving a change restarts only the systems it touches (and the bridges they are in); every other system keeps running with its links.
- AllStar hub nodes: an IAX2 system with `[system.hub]` is a node registered with the AllStarLink network, with no radio, that any node can link to. Registration every minute, node lookup in the network's DNS directory with an optional check of the caller's address, allow and deny lists, a 20 ms mixer (each node hears the others, the bridge hears all), link lists for linked nodes' dashboards, and kept links (`links`) dialled and redialled. A hub reports to the AllStar stats server like app_rpt's `statpost_url`, so it shows in the network's list of active nodes. `docs/allstar-hub.md`.
- AllStar page: hubs with their registration, linked nodes and nodes kept linked; connect and disconnect nodes; *Keep linked* and pin/unpin save a node in `links` without restarting the hub; the node password is typed on the page and kept in a 0600 file in data_dir.
- A kept AllStar link is not redialled while that node is linked in to the hub.
- Rename systems from the web UI (D-STAR links, AllStar nodes): every bridge membership follows. API: `POST /api/v1/systems/NAME/rename` (admin).
- A bridge member naming a node the AllStar system does not have now says which nodes it has.
- OpenBridge page: add, edit and remove OpenBridge connections; the passphrase is kept in a 0600 file in data_dir. API: `/api/v1/openbridge`.
- Fixed: the shipped example configuration failed `olud check` (a disabled announcement system required `global.data_dir`). Only an enabled one needs it now, and a test keeps the example valid.
- New: `docs/web-ui.md`, the web UI's pages and what each role can change.
