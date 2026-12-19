# Development state

_Last updated: 2026-12-19_

## Release setup

- `olud init` supports unattended local setup and keeps private files beside the selected
  configuration. `olud ports` lists enabled listeners and skips local-only listeners in
  firewall commands. The package includes examples for a master, TGIF, and local reflectors.
- Debian 12 amd64 package dependency metadata is derived from the compiled binaries, and CI
  builds the package and runs the install, initialization, upgrade and removal smoke test.
- First-run web setup creates one administrator using a one-time code from the service log.
  It applies to a configured, empty users file and requires HTTPS or direct loopback.
- Production soak began 2026-12-18. The seven-day report is scheduled for 2026-12-25.

## Done
- Phase 0: research matrix, ADRs 0001-0003, roadmap.
- Phase 1 milestones 1–8, with all tests passing (see TEST_RESULTS.md):
  - HBP codec, master, peer and OpenBridge.
  - LC FEC and TG/slot rewrite.
  - Router (HBLink3 parity table in docs/hblink3-parity.md).
  - Config, hblink.cfg/rules.py import, the `olud` daemon and the REST API.

## Verified against independent implementations (2026-12-03)
- LC FEC: byte-exact against MMDVMHost's encoder (vectors in olu-dmr/tests/fixtures).
- HBLink3 interop on loopback (`interop/hblink3/run.sh`, 8/8 checks): Homebrew both roles, OpenBridge both
  ways, and TG/slot rewriting in both directions.
- Licence: GPL-3.0-or-later.

## Phase 2 — M17 (2026-12-03)
- Done: `olu-m17` (codec, reflector, client), M17 router and bridges, daemon wiring, config, API status.
- Verified: the spec's CRC and address vectors; two-daemon loopback; urfd interop 10/10
  (`interop/urfd/run.sh`, needs a urfd binary; the build notes are in that script's header).
- Gaps:
  - packet mode (SMS/data);
  - stream signature verification (spec 2.1);
  - M17Gateway and mrefd interop not run;
  - M17 ↔ DMR/other modes waits for the Phase 4 Codec2 transcoding.

## Phase 2 — YSF (2026-12-03)
- Done: `olu-ysf` (FICH codec, frames, reflector, client), daemon wiring, config, `[[ysf_bridge]]`.
  The M17 router was generalised into `olu-router::bridge` for all same-mode protocols.
- Verified:
  - FICH: byte-exact against YSFGateway's code (64 vectors).
  - Two-daemon loopback.
  - YSFGateway and YSFParrot interop, 10/10 checks on 3 runs (`interop/ysf/run.sh`).
- Gaps:
  - FCS: no open or local server to test against, so it is not built.
  - Wires-X command handling.
  - DG-ID based rooms.
  - YSF ↔ other modes needs the Phase 4 codecs (VD mode 2 uses AMBE+2).

## Phase 2 — D-STAR DExtra, DCS and DPlus (2026-12-03)
- Done: `olu-dstar` (header and CRC, DSVT, DExtra, DCS and DPlus reflector and client), daemon wiring,
  config, `[[dstar_bridge]]`.
- Verified:
  - Header CRC matches DStarGateway's checksum on 40 vectors.
  - urfd interop on 2+ runs each: DExtra 8/8, DCS 8/8, DPlus 7/7 (`[PROTO=dcs|dplus] interop/dstar/run.sh`).
- Gaps:
  - DPlus: no registration with the DPlus authentication service (a live network); the client needs
    `reflector_callsign`.
  - XLX interlink is not built.
  - GPS-A position reports can be forwarded to APRS-IS from selected direct RF gateways.
  - Legacy GPS/NMEA reports and general slow-data messages are outside the current decoder.
  - DStarGateway as a client is not tested; its build needs boost.

## AllStar hubs, OpenBridge page, renaming (2026-12-11 to 2026-12-13)
- AllStar hub nodes (`docs/allstar-hub.md`): registration, DNS node lookup with caller address
  checks, a mixer, link lists, kept links, stats reports. Live on the AllStarLink network with
  ASL3 nodes.
- Web UI: AllStar page (hubs, node password, keep linked), OpenBridge page, rename for D-STAR
  links and AllStar nodes (`docs/web-ui.md`).
- Saving a change restarts only the systems it touches.

## EchoLink (2026-12-14)
- `mode = "echolink"` (`docs/echolink.md`): an EchoLink node. Directory login, stations in and
  out, kept links, allow and deny lists, welcome text, heartbeat timeout, a mixer onto one analog
  bridge, and a loop guard against stations also linked through an AllStar hub here.
- Web UI: EchoLink page (stations, connect and keep, edit; the password is write-only);
  REST routes under `/api/v1/echolink`.
- `packaging/systemd/olu-ufw.py` opens 5198/udp and 5199/udp for an echolink system.
- Tests: unit tests in the `olu-echolink` crate and `olud`, config tests. Interop kit
  (`interop/echolink/run.sh`) against a reference EchoLink node: 7/7 PASS on 2026-12-14.
- Live: logged in to the EchoLink directory and loaded its station list (2026-12-15); no
  station-to-station call over the internet yet.

## Weather alerts to a PBX (2026-12-17)
- Weather areas can call Asterisk or FreePBX extensions and page groups through a plain IAX2
  trunk. New alerts carry the weather audio even when no AMBE+2 encoder is configured.
- The Weather page shows call outcomes and lets admins edit destinations and make a test call.
  Public views omit destinations. The PBX secret is configured through a file or environment
  reference.
- Verified on loopback with Asterisk 22.12.0 and headless Chromium (see TEST_RESULTS.md).
  The live PBX configuration and test calls are pending.

## Phase 6 — hardening for internet exposure (in progress, 2026-12-09)
- Everything below is in `SECURITY.md`, which also has the internet deployment guide (firewall,
  VPN for partner links, reverse proxy, limits to tune).
- UDP: every listener goes through `olud::guard`:
  - per-system allow/deny lists;
  - a per-source token bucket, with a bounded source table;
  - drop counters, exported as metrics and shown in the dashboard, web UI and TUI.
- Logins:
  - The DMR master and IAX2 lock an address out for 5 minutes after 5 bad secrets in a minute.
  - DMR half-finished logins no longer take peer slots.
  - IAX2 open transactions are capped.
  - Reflectors allow 16 clients per address.
  - Protocol event logging is capped per system.
- HTTP (`olud::httpguard`):
  - connection caps (total and per address) and an idle timeout;
  - header, request and TLS handshake timeouts;
  - a per-client request rate, and WebSocket caps with pings;
  - `trusted_proxies` (real client address, Secure cookie and HSTS behind a TLS proxy).
- Logins to the API: a per-user lockout, at most 4 Argon2 checks at once, and length limits.
- Startup refuses a non-loopback API without users, or without TLS or a trusted proxy
  (`api.insecure` overrides).
- The audit log rotates.
- systemd unit:
  - `Type=notify` with a watchdog that olud feeds (`olud::sdnotify`);
  - a full sandbox: seccomp, protected kernel, no capabilities, resource ceilings.
  - Checked under systemd 252: exposure 1.4, a frozen daemon restarted by the watchdog, and
    reload and stop both work.
- Hostile-traffic test: 360 000 random and mutated datagrams against every protocol listener
  of a running daemon. Nothing panics, every system still answers, and RSS stays flat.
- Built-in echo and weather alerts (`docs/builtins.md`), and an importer that turns HBLink3's
  parrot peer into the echo and moves passphrases to files.
  - A live HBLink3 configuration (11 systems, 24 bridges) imports and validates.
  - Echo and weather replace the PARROT and weather links, which pointed at services not running
    on the host.
  - The cutover of that server was done on 2026-12-11; OLU now runs it.
- Still to do in Phase 6: benchmarks against the design targets, packaging (deb, container),
  a soak test, deployment docs beyond SECURITY.md.

## Phase 5 — management API, web UI, TUI, integrations (done 2026-12-09)
- Management API (`/api/v1`, OpenAPI at `/api/v1/openapi.json`, `SECURITY.md`):
  - Users with readonly, operator and admin roles; API tokens; an audit log; optional TLS.
  - Configuration check, apply, reload (and SIGHUP), backups, rollback, single-item edits that
    keep comments, enable/disable. Writes are atomic and a failed apply restores the old file
    and engine.
  - Live data, warnings (loops, missing codecs, members that carry nothing), route tests, the
    `/api/v1/events` WebSocket and Prometheus `/metrics`.
- Web UI at `/` (`crates/olud/web`): every page checked in headless Chromium.
- `olu-tui` (`crates/olu-tui`): the same controls in a terminal; an integration test drives it
  against a running olud.
- Integrations (`docs/integrations.md`):
  - Grafana dashboard and Prometheus job: checked live.
  - Node-RED flow: checked live.
  - Home Assistant package: templates checked against live answers with Jinja2; Home Assistant
    itself was not run.
- Limits:
  - Applying any change restarts every system for a moment. D-STAR, M17 and IAX2 systems whose
    settings (and `[global]`) did not change hand their socket and links to their successor, so
    linked stations and AllStar calls carry on. Other systems' peers reconnect.
  - Changes to `[api]` take effect only after olud restarts.
  - Sessions (as hashes) are saved next to the users file and survive restarts; they end
    `session_hours` after last use. Tokens persist.
  - "Streams on air" counts each leg of a cross-mode call.

## Phase 4 — codecs and cross-mode (started 2026-12-04)
- Done: provider interface and registry (`olu-codec`); the Codec2 provider (system library loaded
  at run time); the transcoder (`olud` `xcode`) and `[[cross_bridge]]`; `olud check` lists
  providers and refuses a cross bridge with no codec path.
- Verified: Codec2 bit-exact vs the reference tools (16/16); M17 ↔ USRP through urfd 9/9 on 3 runs.
- Done: the `tcd` provider (`providers/tcd`: a C interface OLU owns, built against the operator's
  tcd checkout; IMBE, D-STAR AMBE, AMBE+2) and P25 in cross bridges. Verified: USRP ↔ P25 via
  P25Parrot with mbelib decoding, 8/8 on 3 runs.
- Done: D-STAR in cross bridges, verified USRP ↔ D-STAR through urfd (9/9 on 3 runs); the 72-bit
  D-STAR and DMR AMBE layouts checked with an independent on-air decoder (0 FEC errors).
- Done: DMR in cross bridges (`olu-dmr::burst`: voice bursts, slot type, EMB; Golay (20,8) and
  QR (16,7,6)), verified USRP ↔ DMR through HBlink3 with MMDVMHost reading every burst, 13/13
  on 3 runs.
- Done: the repeater path for DMR (`interop/mmdvm`): DMRGateway and MMDVMHost on an emulated
  modem take OLU's calls to the transmitter intact and pass a radio's call back, 11/11 on 3 runs.
  Not done: real RF; P25 and D-STAR through MMDVMHost (their gateways are not in the kit yet).
- Done: NXDN in cross bridges (AMBE+2 49-bit via tcd), verified through NXDNGateway and
  MMDVMHost (`interop/mmdvm/nxdn.sh`, 12/12 on 3 runs).
- Done: YSF V/D mode 2 in cross bridges (`olu-ysf::voice`), verified through YSFGateway and
  MMDVMHost (`interop/mmdvm/ysf.sh`, 12/12 on 3 runs). V/D mode 1 and Voice FR ("VW", IMBE)
  followed (below).
- Done: AMBE+2 passed between DMR, NXDN and YSF without decoding (`olu-codec::ambe2`, the
  transcoder's `pass` outputs), bit-exact through three repeaters (`interop/mmdvm/ambe2.sh`,
  11/11 on 3 runs). The tcd shim (interface 2) now takes the 49 bits straight from the encoder:
  tcd's own 49-bit packing could set the 49th bit from uninitialised memory, and the 72-bit DMR
  frame with it, in about 2% of frames; OLU adds the DMR FEC itself.
- Done: YSF Voice FR ("VW", IMBE) in cross bridges (`olu-codec::imbe`, `ysf_mode = "vw"`),
  verified through MMDVMHost (`interop/mmdvm/ysf_vw.sh`, 13/13 on 3 runs, IMBE bit-exact);
  pass-through generalized to "same vocoder": IMBE between P25 and YSF VW.
- Done: P25 through an MMDVMHost repeater (`interop/mmdvm/p25.sh`, 12/12 on 4 runs, IMBE
  bit-exact); P25 calls completed to whole LDUs.
- Done: codec benchmark (`interop/xcode/bench.sh`): time per provider and tandem degradation,
  x86_64, in CODEC_SUPPORT.md.
- Done: YSF V/D mode 1 received (its AMBE+2 72-bit frames passed to DMR as is and to NXDN/YSF
  V/D mode 2 as 49 bits), `interop/mmdvm/ambe2.sh` 14/14 on 3 runs. OLU sends V/D mode 2 or VW.
- Done: capacity admission (`max_streams`), transcoder load in the status, codec work off the
  async workers.
- Done: the cross-mode matrix (`interop/matrix/matrix.sh`): 56 directions over 8 modes with
  IAX2 (62/62, 3 runs); 42 over 7 without (47/47, 3 runs).
- Fixed (2026-12-08): no part of an encrypted P25 call passes any more (each call is held until
  its first algorithm ID, so P25 calls start up to 300 ms late); P25Gateway kit 6/6 with no
  record of the encrypted call reaching the listener (up to 14 did before). Remote hostnames
  (reflectors, DMR masters, OpenBridge targets, USRP and IAX2 peers) are looked up again every
  5 minutes, a name that does not resolve no longer stops the daemon, and the address family
  follows the link's socket.
- Done (2026-12-08): the DVSI provider (`olu-codec::dvsi`):
  - Supports AMBE-3000/3003 on a serial port or an AMBEserver; D-STAR AMBE and AMBE+2.
  - Verified only against OLU's own chip emulator (`interop/dvsi`, 9/9), and through the cross-mode matrix with `DVSI=1`.
  - **No real chip has been tested**: none was available.
- Done (2026-12-08): cross bridges encode once per vocoder.
- Found and fixed (2026-12-08): the IAX2 timestamp catch-up fired on a single late frame.
- Next: a real DVSI chip when one is available. ARM64 was parked until x86_64 was complete (2026-12-08). Then Phase 5.

## Phase 3 — IAX2 and AllStar (2026-12-04)
- Done: `olu-iax2` (frames, G.711, endpoint with plain and AllStar profiles), daemon wiring, config
  mode `iax2`, `[[analog_bridge]]` across USRP and IAX2.
- Verified: Asterisk chan_iax2 and app_rpt interop, 16/16 checks on 3 runs at first (`interop/iax2/run.sh`),
  with nothing in Asterisk's log about out-of-order frames, retries or unknown calls.
- Found and fixed: SIGTERM killed `olud` without goodbyes; disconnect text lost behind chan_iax2's
  jitter buffer; a VNAK/resend loop on a persistently lost frame.
- Added the same day: registration as client and registrar, calls to registered peers, and a
  receive jitter buffer. Interop now 19/19 on 3 runs.
- Finished the same day: GSM 06.10 (`olu-codec`, bit-exact vs libgsm), codec choice; DTMF both
  ways (IAX2 DTMF frames, AllStar `D` link texts, USRP DTMF packets); virtual nodes (several AllStar
  nodes on one system, bridged per node); USRP µ-law RX, gain, loss counters. Interop 29/29 on 3 runs.
- Found and fixed: the test station drifted to 26 ms frames, which grew chan_iax2's jitter buffer
  until it sent repeated timestamps; OLU's buffer overwrote frames stamped alike. OLU now re-stamps
  a slow source from its clock and keeps frames stamped alike.
- Gaps:
  - G.726, ADPCM and Speex (optional); USRP TLV metadata is logged, not forwarded.
  - DVSwitch Analog_Bridge is not tested (closed binaries; needs an AMBE partner).
  - AllStar node lookup and the AllStarLink registration service are live networks: not used.
- Next: Phase 4 (vocoders).

## Phase 3 — USRP (2026-12-03)
- Done: `olu-usrp` (packets, endpoint), daemon wiring, config mode `usrp`, `[[usrp_bridge]]`.
- Verified: AllStarLink app_rpt (Asterisk 22.12.0, chan_usrp) interop, 6/6 checks on 3 runs
  (`interop/usrp/run.sh`). The Asterisk build lives outside the repo; the kit loads no module
  that reaches outside services.
- Found and fixed: same-kind systems shared stream IDs (see CHANGELOG).
- Gaps:
  - USRP is PCM only: it cannot bridge to digital modes until the Phase 4 codecs.
  - Text/TLV metadata is logged, not forwarded; ADPCM USRP voice is ignored (µ-law is decoded
    since 2026-12-04).
  - DVSwitch Analog_Bridge is not tested.
- Next: IAX2 / AllStar linking (done 2026-12-04, below).

## Phase 2 — P25 Phase 1 (2026-12-03)
- Done: `olu-p25` (records, reflector, client, encryption guard), daemon wiring, config,
  `[[p25_bridge]]`.
- Verified: P25Gateway and P25Parrot interop, 6/6 checks (`interop/p25/run.sh`).
- Gaps:
  - No DFSI, and no DVMHost interop yet.
  - Private calls are relayed but not routed separately.

## Phase 2 — NXDN (2026-12-03)
- Done: `olu-nxdn` (packets, reflector, client), daemon wiring, config, `[[nxdn_bridge]]`.
- Verified: NXDNGateway and NXDNParrot interop, 7/7 checks on 3 runs (`interop/nxdn/run.sh`).
- Gaps:
  - NXDN frames are passed through, not decoded: no RAN or LICH checks, and no ID directory.
  - Private calls are relayed but not routed separately.
  - urfd's NXDN side is not tested; it re-encodes voice and needs an autolink module.

## Not done / known gaps (Phase 1 follow-ups)
- MMDVMHost on real RF (DMRGateway and MMDVMHost are tested on an emulated modem, Phase 4).
- XLX module selection. (RadioID callsign lookup: done 2026-12-10, `global.callsign_lookup`.) (Config reload, WebSocket events and metrics: done in Phase 5.)
- ARM64 not yet tested.

## Rules for testing
- Connections to live networks and transmitting need the network operator's approval.

## Next
1. Phase 6, the rest: the soak report after a week or more of the live server (the recorder runs
   since 2026-12-10), and the load test on ARM64. Hardening, packaging (deb, container image),
   the soak recorder, deployment docs (docs/deployment.md) and the x86_64 load test against the
   design targets (docs/benchmarks.md) are done.
2. Still open from earlier phases:
   - DMRGateway interop;
   - FCS, Analog_Bridge and the optional IAX2 codecs;
   - per-system hot reload;
   - ARM64.
3. The first public release (ROADMAP.md, phase 7).
