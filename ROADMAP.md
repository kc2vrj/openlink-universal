# Roadmap

Statuses: unimplemented, implemented/untested, unit tested, simulator tested,
reference tested, hardware tested, production verified.

| Phase | Scope | State |
|---|---|---|
| 0 | Workspace inspection, upstream/licence audit, architecture, matrices, test plan | done (2026-12-03) |
| 1 | DMR Homebrew master + peer, OpenBridge, TG routing/rewrite, ACLs, hblink.cfg/rules import, minimal API | done: reference tested vs HBLink3, and the master vs DMRGateway + MMDVMHost |
| 2 | M17, YSF, D-STAR (DExtra/DPlus/DCS), NXDN, P25 reflectors and clients, same-mode bridges | done: reference tested vs urfd, YSFGateway/YSFParrot, NXDNGateway/NXDNParrot, P25Gateway/P25Parrot (2026-12-03). Open: FCS, Wires-X, D-STAR XLX interlink, M17 packet mode |
| 3 | USRP, IAX2 client/server, AllStar | done: vs chan_usrp, chan_iax2 and app_rpt (2026-12-04); AllStar hub nodes live on the AllStarLink network (2026-12-13). Open: G.726/ADPCM/Speex, Analog_Bridge |
| 4 | Codec engine and cross-mode bridges | done: Codec2, tcd (AMBE, AMBE+2, IMBE), AMBE+2 pass-through, the 56-direction matrix through independent peers (2026-12-07). Open: a real DVSI chip (the provider is tested only against an emulator) |
| 5 | REST/WebSocket API, web UI, TUI, integrations | done (2026-12-09), extended since: pages for talkgroups, D-STAR links, reflectors, AllStar, OpenBridge, weather, announcements |
| 6 | Hardening, fuzz/soak/load, benchmarks, packaging | done on x86_64: hardening, hostile-traffic test, load test, Debian package, container image, systemd unit, soak recorder. Open: ARM64 build and benchmark, the soak report |
| 7 | First public release | next: setup without editing files (`olud init`), first-run admin from the web UI, prebuilt downloads (deb, tarballs, container) for amd64/arm64/armhf, release CI |
| 8 (opt) | MMDVM modem direct, SIP/WebRTC PTT, federation, voting, APRS, physical audio I/O | optional |

## Phase 1 milestones
1. HBP packet codec (DMRD, RPTL/RPTK/RPTC/RPTPING/RPTCL/RPTO, RPTACK/MSTNAK/MSTPONG/MSTCL, RPTSBKN) + fixtures.
2. Master state machine: login challenge (SHA-256 salt), config, ping, timeout, REPEAT, MAX_PEERS, REG ACL.
3. Peer state machine: login → auth → config → (options) → connected, ping/pong, missed-ping reconnect.
4. OpenBridge: HMAC-SHA1, NETWORK_ID, TARGET_SOCK check, slot-1 rule / BOTH_SLOTS.
5. Router: static/dynamic TG bridges, timers (ON/OFF/RESET), slot/TG rewrite, stream tracking, loop guard.
6. `hblink.cfg` + static `rules.py` (BRIDGES dict) import without executing Python.
7. Daemon + loopback integration tests (peer ↔ master ↔ peer, OpenBridge pair).
8. Minimal REST: health, peers, last heard.
