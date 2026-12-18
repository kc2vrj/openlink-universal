# Upstream reference matrix (Phase 0)

Audited 2026-12-03 from shallow clones of each default branch. "Pinned commit" is the HEAD at audit time.
Licence = what the repository's licence file or source headers state; it is not legal advice.
"Use" = how OLU may use it: **ref** (read for behaviour; clean-room reimplementation in Rust),
**ffi** (link as a codec provider), **interop** (independent implementation to test against), **none**.

| Project | Pinned commit (date) | Licence | Role for OLU | Use |
|---|---|---|---|---|
| HBLink-org/hblink3 | 1db27305c290 (2025-10-27) | GPL-3.0 | DMR Homebrew master/peer, OpenBridge, bridge rules — parity target | ref, interop |
| g4klx/MMDVMHost | 348d65ac1381 (2026-12-01) | GPL-2.0 | Homebrew client (55-byte DMRD), all-mode modem host | interop, ref |
| g4klx/DMRGateway | d75d466c4bb4 (2026-11-08) | GPL-2.0 | Multi-network DMR client, TG rewriting | interop, ref |
| g4klx/YSFClients | b709e418f210 (2026-12-01) | GPL-2.0 | YSFGateway / YSFReflector, FCS client | interop, ref |
| g4klx/NXDNClients | 4286c0a89d26 (2026-11-30) | GPL-2.0 | NXDNGateway / NXDNReflector | interop, ref |
| g4klx/P25Clients | 9893f49d3597 (2026-11-30) | GPL-2.0 | P25Gateway / P25Reflector | interop, ref |
| g4klx/DStarGateway | ddd6661c84f4 (2026-11-24) | GPL-2.0 | DExtra/DPlus/DCS client | interop, ref |
| f4fxl/DStarGateway | 7b75de605dca (2026-10-28) | GPL-2.0 | Alternative D-STAR gateway | interop |
| n7tae/QnetGateway | 76bf523f97b8 (2026-11-08) | GPL-2.0 | D-STAR gateway, independent implementation | interop |
| g4klx/M17Gateway | c72b989248b1 (2025-07-09) | GPL-2.0 | M17 reflector client | interop, ref |
| M17-Project/libm17 | 49c3010ab180 (2026-11-16) | GPL-2.0 | M17 framing/LSF/Golay/CRC reference | ref |
| n7tae/urfd = nostar/urfd | bd0c114e43ad (2025-12-29) | GPL-3.0 | Multiprotocol reflector (closest architectural peer) | ref, interop |
| nostar/tcd | a37a0256262a (2026-10-29) | GPL-3.0 | All-software transcoder: AMBE (D-STAR 2400x1200), AMBE+2 half-rate, IMBE, Codec2 | ffi candidate |
| LX3JL/xlxd | 087b42fc0336 (2026-11-27) | GPL-3.0 | XLX reflector + AMBEd; XLX interlink | ref, interop |
| nostar/DroidStar | 4774dda61c6f (2026-11-27) | GPL-3.0 (headers; no licence file) | Multi-mode client (DCS/XRF/REF/YSF/FCS/NXDN/P25/M17) | interop |
| DVMProject/dvmhost | a5ccc5131cc5 (2026-11-28) | GPL-2.0 | P25/DMR/NXDN host, FNE, DFSI | interop, ref |
| drowe67/codec2 | 310777b1c6f1 (2026-03-17) | LGPL-2.1 | Codec2 3200/1600 for M17 | ffi |
| szechyjs/mbelib | 9a04ed5c7817 (2019-05-28) | ISC (headers) | AMBE/AMBE+2/IMBE **decode only** | ffi (decode) |
| nostar/imbe_vocoder | 03423cb00b8e (2021-11-27) | GPL (headers, version to confirm) | IMBE 7200x4400 encode+decode | ffi candidate |
| boatbod/op25 | a43e6cd8d78b (2026-11-30) | GPL (headers, no licence file) | P25 receiver; IMBE/AMBE+2 software vocoders | ref |
| AllStarLink/app_rpt | f633c991891e (2026-12-02) | GPL-2.0 | AllStar node-to-node over IAX2 | interop, ref |
| AllStarLink/ASL3 | 87d6e1451165 (2026-11-28) | AGPL-3.0 (repo) | ASL3 packaging | interop |
| DVSwitch/Analog_Bridge, MMDVM_Bridge | dbc4c58f56a7 / 285e51e98dca (2026-07-09) | **No licence; binary-only** | USRP endpoint behaviour | interop only — no code reuse |

Not found at the guessed URLs (to locate in a later pass): `M17-Project/mrefd`, `lwvmobile/mbelib-neo`,
`nostar/OpenDV`, `nostar/m17-client`, Pi-Star AMBEd fork, OpenDMR, SoftAMBE, MD380 emulator.
Specs: M17 https://spec.m17project.org, IAX2 RFC 5456.

## Pi-Star multi-reflector (functional reference)

Summary of https://www.pistar.uk/info_multiref.php (page is a history/feature summary, not a spec):
- One XLXd binary serves D-STAR, DMR, M17 clients natively; YSF, NXDN, P25 are peered as outbound reflector links.
- DMR ↔ YSF ↔ NXDN: no transcoding (all AMBE+2). XLXd adjusts gain **inside the AMBE+2 bitstream** (b2 parameter):
  YSF→DMR +10 dB, DMR→YSF −3 dB, NXDN→DMR 0 dB, DMR→NXDN −2 dB.
- AMBEd v1.4.0: software Codec2 3200 and IMBE (encode + decode); D-STAR/DMR/YSF/NXDN AMBE via DVSI hardware.
- M17 passthrough between peered XLX via interlink revision 3 (53-byte packets with Codec2).
- AMBEd sizes max concurrent streams from detected hardware; up to 3 output codecs per stream; DSCP EF on voice.
- No capacity numbers, config schema or mapping rules are published there.

## Key findings that shape the design

1. **A complete software codec set exists, unverified.** `nostar/tcd` (GPL-3.0) contains
   software encoders and decoders for D-STAR AMBE 2400x1200, AMBE+2 half-rate (DMR/YSF-DN/NXDN), IMBE 4400 and
   Codec2. This is a claim from source headers only. Phase 4 must check its quality against hardware
   DVSI output and independent decoders before OLU advertises any profile as working.
2. **mbelib decodes only.** It cannot be the encode side of any route.
3. **The DVSwitch components are binary-only.** OLU uses them only as interop targets for USRP.
4. **HBLink3 has small latent bugs** that OLU must not copy. For example, the master `DMRA` handler uses
   an undefined `_rf_src` and does not check that the peer is registered.
5. **Licence direction.** The most valuable reuse candidates (tcd, urfd, hblink3 behaviour) are GPL-3.0. Codec2
   is LGPL-2.1 and mbelib is ISC, so both are compatible. See ADR-0003.
