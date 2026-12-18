# Compatibility

Interop claims appear here only with a test record in TEST_RESULTS.md.

| Counterpart | Protocol | Result | Date |
|---|---|---|---|
| OLU ↔ OLU | HBP master/peer, OpenBridge | pass (loopback) | 2026-12-03 |
| HBLink3 @1db27305c290 | HBP: OLU master ← HBLink3 peer; OLU peer → HBLink3 master | pass (loopback, voice both ways) | 2026-12-03 |
| HBLink3 @1db27305c290 | OpenBridge both directions | pass (loopback) | 2026-12-03 |
| DMRlink @1f50db2 (dmr_utils @aca6b63, Python 2.7) | IPSC: OLU master with two DMRlink peers (list, peer-to-peer registration); OLU peer in a DMRlink master's network with a DMRlink peer; voice both ways through DMRlink's playback, all voice frames bit-exact; authentication on | pass (loopback) | 2026-12-14 |
| c-Bridge, Motorola MOTOTRBO repeaters | IPSC | not tested | — |
| AllStarLink app_rpt @f633c99 with chan_echolink on Asterisk 22.12.0 | EchoLink: the reference node connects to OLU and OLU connects to it; speech both ways between USRP stations on each side; disconnect (BYE) and heartbeat timeout drops; a caller not in the directory refused; both sides on a stand-in directory | pass (loopback, 7/7) | 2026-12-14 |
| MMDVMHost @348d65ac1381 | DMR LC FEC (vectors) | byte-exact | 2026-12-03 |
| MMDVMHost @348d65a + YSFGateway (YSFClients @b709e41), urfd @bd0c114's YSF conversion in the checker | Repeater path, YSF V/D mode 2: OLU's transcoded call is taken as network YSF and transmitted: 62 frames, sync/FICH/CSD/DCH all valid under MMDVMHost's YSF classes, no voice repeat errors; urfd's conversion of the voice decodes with 0 FEC errors (corr 0.94). A radio's call (BER 0.0%) reaches the USRP station through OLU (corr 0.96) | pass (loopback, no RF) | 2026-12-06 |
| YSFGateway (YSFClients @b709e41) | YSF: YSFGateway links to an OLU reflector; voice both ways between a hotspot stand-in and OLU stations | pass (loopback) | 2026-12-03 |
| YSFParrot (same) | YSF: OLU client links; round trip through the parrot | pass (loopback) | 2026-12-03 |
| AllStarLink app_rpt @f633c99 on Asterisk 22.12.0 (chan_iax2) | AllStar: OLU node links to app_rpt and app_rpt links to OLU; voice both ways each way; deliberate disconnect from either side | pass (loopback) | 2026-12-04 |
| Asterisk 22.12.0 chan_iax2 (no app_rpt) | Plain IAX2: OLU calls Echo() with MD5 auth and call token; Asterisk calls OLU with MD5 auth (Milliwatt); hangup both ways | pass (loopback) | 2026-12-04 |
| AllStarLink app_rpt @f633c99 on Asterisk 22.12.0 (chan_iax2) | Virtual node: OLU's second node 1997 on the same system and port links to 1999 and carries voice both ways, bridged on its own | pass (loopback) | 2026-12-04 |
| AllStarLink app_rpt @f633c99 on Asterisk 22.12.0 (chan_iax2) | DTMF: digits from a USRP station on OLU run an app_rpt link function (`*99`); app_rpt in command mode for OLU's node sends link DTMF that reaches the station | pass (loopback) | 2026-12-04 |
| Asterisk 22.12.0 chan_iax2 (no app_rpt) | DTMF frames: digits sent to Echo() come back | pass (loopback) | 2026-12-04 |
| Asterisk 22.12.0 chan_iax2 (no app_rpt) | GSM: OLU calls with GSM only; Asterisk transcodes to µ-law and calls OLU's other system; tone both ways | pass (loopback) | 2026-12-04 |
| Codec2 @310777b (`c2enc`, `c2dec`), and the Debian 1.0.5 library | Codec2 3200 and 1600 frames and decoded audio | bit-exact | 2026-12-04 |
| urfd @bd0c114e43ad + Codec2 @310777b | Cross-mode: a station on urfd sends reference-encoded Codec2; OLU transcodes to a USRP station (297/300 tone frames); a USRP tone through OLU decodes with the reference decoder (147/150); M17 members on the same bridge get urfd's payloads unchanged | pass (loopback) | 2026-12-04 |
| MMDVMHost @348d65a + DMRGateway @d75d466 (DMRGateway logged in to OLU's master; MMDVMHost on OLU's emulated modem over UDP) | Repeater path, DMR: OLU's transcoded call is taken as network voice and transmitted: 3 headers, 100 voice bursts, 11 terminators, all read right by MMDVMHost's classes, voice 0 FEC errors (corr 0.94). A radio's call (Downlink Activate, then voice on TS2) is received with BER 0.0% and reaches the USRP station through OLU (corr 0.96) | pass (loopback, no RF) | 2026-12-06 |
| HBlink3 @1db27305 + MMDVMHost @348d65a DMR classes + DSD tables + mbelib | Cross-mode DMR: speech from a USRP station reaches a repeater on OLU's master and one on HBlink3; every burst reads back right with MMDVMHost (LC, slot type, sync, EMB, embedded LC) and decodes with 0 FEC errors (corr 0.94); an MMDVMHost-built call from HBlink3 decoded by OLU to the station (corr 0.96, +0.4 dB) and passed unchanged to OLU's master | pass (loopback) | 2026-12-06 |
| urfd (DExtra) + DSD @59423fa tables + mbelib @9a04ed5 | Cross-mode D-STAR: speech from a USRP station reaches urfd and OLU's own module as AMBE that decodes with 0 FEC errors (corr 0.90); urfd's stream decoded by OLU back to the station (corr 0.93, +0.2 dB) | pass (loopback) | 2026-12-04 |
| P25Parrot (P25Clients @9893f49) + mbelib @9a04ed5 | Cross-mode P25: speech from a USRP station, transcoded to P25 by OLU, decodes with mbelib (corr 0.94); P25Parrot replays the call and OLU decodes it back to the station (corr 0.95, −0.8 dB) | pass (loopback) | 2026-12-04 |
| mbelib @9a04ed5 | Decodes OLU's (tcd provider) IMBE and 49-bit AMBE+2 frames to the speech sent | pass | 2026-12-04 |
| libgsm (in Asterisk 22.12.0) | GSM 06.10 encoder and decoder output | bit-exact | 2026-12-04 |
| Asterisk 22.12.0 chan_iax2 (no app_rpt) | Registration: OLU registers with Asterisk (dynamic peer) and is called there; Asterisk registers with OLU (`register =>`) and is called there; OLU releases on shutdown | pass (loopback) | 2026-12-04 |
| AllStarLink app_rpt @f633c99 on Asterisk 22.12.0 (chan_usrp) | USRP: app_rpt node with `rxchannel = USRP/...`, parrot on; tone → app_rpt → back through OLU, unkey both ways, 2 calls | pass (loopback) | 2026-12-03 |
| MMDVMHost @348d65a + P25Gateway (P25Clients @9893f49) | Repeater path, P25 Phase 1: OLU's transcoded call is taken as network P25 (0% loss) and transmitted: 35 frames (header, 34 LDUs, terminator), sync/NID/LC valid under MMDVMHost's P25 classes, IMBE FEC clean, 300/300 IMBE frames bit-exact to tcd's encoding (mbelib corr 0.92). A radio's call (BER 0.0%) reaches the USRP station through OLU (corr 0.93) | pass (loopback, no RF) | 2026-12-06 |
| P25Clients @9893f49 (P25Gateway, P25Parrot) | P25: gateway links statically; repeater↔OLU both ways; OLU client ↔ parrot echo; encrypted call blocked | pass (loopback) | 2026-12-03 |
| MMDVMHost @348d65a + NXDNClients @4286c0a NXDNGateway (Icom protocol to MMDVMHost; linked to OLU's NXDN reflector; MMDVMHost on OLU's emulated modem) | Repeater path, NXDN: OLU's transcoded call is taken as network NXDN and transmitted: 77 frames, sync/LICH/SACCH/FACCH1 all valid under MMDVMHost's NXDN classes, VCALL in the voice SACCHs, voice 0 FEC errors (mbelib corr 0.94). A radio's call (BER 0.0%) reaches the USRP station through OLU (corr 0.96) | pass (loopback, no RF) | 2026-12-06 |
| NXDNClients @4286c0a (NXDNGateway, NXDNParrot) | NXDN: gateway links statically; repeater↔OLU both ways; OLU client ↔ parrot echo | pass (loopback) | 2026-12-03 |
| urfd @bd0c114e43ad | D-STAR DPlus: same checks as DExtra, except the NAK check (DPlus links name no module) | pass (loopback) | 2026-12-03 |
| urfd @bd0c114e43ad | D-STAR DCS: same checks as DExtra | pass (loopback) | 2026-12-03 |
| urfd @bd0c114e43ad | D-STAR DExtra: OLU client → urfd; stations on urfd ↔ stations on an OLU reflector, voice both ways | pass (loopback) | 2026-12-03 |
| urfd @bd0c114e43ad | M17: OLU client → urfd reflector; stations on urfd ↔ stations on an OLU reflector, voice both ways | pass (loopback) | 2026-12-03 |

DVSwitch Analog_Bridge is not tested: only closed binaries are available, and it needs an AMBE partner (Phase 4). OLU's USRP DTMF packets (type 1) follow its format but are unverified against it.

Not yet tested: DroidStar, M17Gateway (as a client of an OLU reflector), mrefd, DGIdGateway, DVMHost, and MMDVMHost on real RF.

On the live AllStarLink network (2026-12-13): an OLU hub registered (register.allstarlink.org),
looked nodes up in the network's DNS directory, linked both ways with ASL3 nodes (app_rpt 3.10.8),
and appeared with its links in the network's list of active nodes (stats.allstarlink.org).

On the live EchoLink directory (2026-12-15): an OLU EchoLink node logged in (version 1.00R
accepted) and loaded the full station list. No station-to-station call over the internet yet.

## Known counterpart behaviour

- **urfd (M17):** relays M17 streams with the stream ID byte-swapped (it reads the ID in network order
  and writes it back in host order). Audio is unaffected. OLU's stream-ID loop guard cannot recognise
  such a stream if it comes back. An echo is still blocked by bridge contention, because the bridge
  is busy with the original stream (router test `echo_with_rewritten_stream_id_is_blocked_by_contention`).
- **urfd (D-STAR):** sends headers with a CRC that does not match their contents (stale after it
  rewrites RPT2, or zero). OLU accepts any incoming header CRC and writes a correct one on output.
  urfd also repeats the header during a stream, for stations that join late.
- **urfd (DCS):** sends two keepalives per period: a bare 9-byte reflector callsign and the
  22-byte form. OLU accepts both. A DCS voice packet carries no header CRC, so OLU computes one.
- **urfd (DPlus):**
  - Sends the last frame of a stream as 32 bytes with a length byte of 0x1D, not 0x20, and with
    its end-of-stream AMBE pattern in place of the voice. OLU accepts either length byte.
  - Sends every module's streams to every DPlus station, so the OLU client keeps only headers whose
    RPT2 names its module.
  - Times out DPlus stations after 10 s, so OLU polls every second on DPlus links.
- **NXDNGateway:**
  - Passes reflector data to the repeater only when it is a group call to the linked TG, so OLU
    re-addresses routed calls to the reflector's TG.
  - NXDNParrot answers polls from any address and replies to the last sender, so the test gateway's
    parrot entry points at an unused port.
- **P25Gateway:**
  - Picks its current TG from the first RF call's 0x65 record and drops that call's records before
    it (0x62-0x64). The interop test sends a warm-up call first.
  - Re-addresses reflector traffic to its linked TG itself.
  - Test ports moved off 42020, which the host's cloudflared uses.
- **chan_iax2 (Asterisk):**
  - Requires call tokens by default: the first NEW gets a CALLTOKEN reply, and the caller sends
    NEW again with the token and sequence numbers restarted.
  - With a jitter buffer (AllStarLink turns it on), received text frames go through the buffer
    but HANGUP is acted on at once. After voice, text can sit in the buffer for about a second, so
    a HANGUP sent straight after a text frame loses the text. OLU waits for the far end to hang up
    after `!!DISCONNECT!!` (up to 2 s) before sending its own.
  - Starts the dialplan only when the caller acknowledges ACCEPT.
  - Its jitter buffer grows to match a source that runs slower than its timestamps; it then
    sends repeated and early timestamps. OLU stamps from its clock once a source falls 40 ms
    behind, and its own buffer keeps frames that share a timestamp.
  - Registration: retries a registration that got no answer only after 5/6 of the refresh period
    (50 s by default); the interop kit runs `iax2 reload` once OLU is up. It destroys the
    registration call after REGACK and starts a new one for each refresh.
  - APPARENT_ADDR is a raw socket address in host byte order (family little-endian on x86/ARM);
    OLU sends that layout and reads either byte order.
- **app_rpt (AllStarLink):**
  - Keys a link on voice and unkeys about 50 ms after voice stops, once both ends have sent
    `!NEWKEY1!`; older nodes send `!NEWKEY!` and use radio key/unkey control frames instead.
  - Identifies the linking node by caller ID number.
  - Keeps an inbound link listed for 10 s after an unexpected hangup (in case it reconnects);
    `!!DISCONNECT!!` first means a deliberate drop, listed no longer.
  - Sends `L <links>` and `T <node> ...` telemetry texts; OLU logs them.
  - Carries DTMF between nodes as `D <to node> <from node> <counter> <digit>` texts, `0` meaning
    whichever node receives it. Link functions start with the function character (`*`).
  - Sends DTMF to a link only in command mode for that node (`ilink,4`).
  - `channel request hangup all` on the Asterisk CLI also hangs up app_rpt's own channels and
    restarts the node thread; the interop kit hangs up single channels.
- **chan_usrp (AllStarLink):**
  - Sends only while app_rpt keys its transmitter, and sends one header-only unkey when it stops.
  - Reads its socket from inside its write path, so it receives only while app_rpt is writing to
    the channel (always, once the node runs).
  - Writes the type word in host order; OLU accepts a type that only makes sense read that way.
  - Sends no DTMF packets: app_rpt detects DTMF in the audio.
  - Holds its receiver keyed for 4 write cycles after the last voice packet unless it gets an unkey,
    so OLU always ends a transmission with one.
