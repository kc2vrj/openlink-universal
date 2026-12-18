# Codec support

Encode and decode are tracked separately for each profile and provider. "Claimed" means upstream source says so
and OLU has not verified it yet.

| Profile | Used by | Frame | Software provider candidates | Encode | Decode | Hardware |
|---|---|---|---|---|---|---|
| AMBE 2400x1200 (D-STAR) | D-STAR | 20 ms, 72 bits (48 voice + FEC) | provider `tcd` (`ambe-dstar`, 9 bytes as on the air) | **checked with an independent on-air decoder** (DSD's D-STAR interleave tables + mbelib, FEC included): OLU's frames decode with 0 FEC errors to the speech fixture (corr 0.90) | **verified through urfd** (USRP ↔ D-STAR, both ways); not compared with DVSI hardware | DVSI AMBE-3000/3003 |
| AMBE+2 3600x2450 (half-rate) | DMR, YSF DN, NXDN | 20 ms, 49 bits + FEC → 72 | provider `tcd`: `ambe2` (49 bits, no FEC) and `ambe2-dmr` (the same 49 bits with OLU's DMR FEC, `olu-codec::ambe2`: Golay, scrambling and interleave equal to tcd's for all 4096 values of the first 12 bits; mbelib's FEC recovers the exact 49 bits) | `ambe2`: **checked with mbelib** (corr 0.93 below its clipping level); `ambe2-dmr`: **checked with an on-air decoder** (DSD's DMR tables + mbelib): OLU's bursts decode with 0 FEC errors (corr 0.94); not compared with DVSI hardware | DMR **verified through HBlink3** (USRP ↔ DMR both ways); NXDN **verified through MMDVMHost** (both ways; the frames it transmits decode in mbelib at corr 0.94); YSF V/D mode 2 **verified through MMDVMHost** (both ways; urfd's conversion of what it transmits decodes at corr 0.94). **Passed without decoding** between DMR, NXDN and YSF, **bit-exact through three MMDVMHost repeaters** (`interop/mmdvm/ambe2.sh`) | DVSI |
| IMBE 4400 (P25 P1 voice, 88 bits; 7200 with FEC on the air) | P25 P1, YSF VW | 20 ms, 11 bytes in P25 network records; 144 bits with FEC in YSF VW (`olu-codec::imbe`: Golay(23,12) ×4, Hamming(15,11) ×3, scrambling) | provider `tcd` (`imbe`) | **checked with mbelib** (OLU's P25 records decode to the speech fixture, corr 0.94) | **verified through P25Parrot** (its replay of OLU's call decodes to the fixture, corr 0.95, level −0.8 dB); YSF VW **verified through MMDVMHost** (both ways; the 300 IMBE frames it transmits, taken out with DroidStar's code, are bit-exact to tcd's encoding; 0 FEC corrections by MMDVMHost). **Passed without decoding** between P25 and YSF VW (unit-tested bit-exact); not compared with DVSI hardware | DVSI (full-rate mode) |
| Codec2 3200 / 1600 | M17 | 20 / 40 ms, 8 bytes | provider `codec2`: the Codec2 shared library (LGPL-2.1), loaded at run time | **verified** (frames identical to codec2 @310777b `c2enc` on tone, noise, speech-like and silence input, with the Debian 1.0.5 library and the upstream build; M17 ↔ USRP through urfd) | **verified** (same audio as `c2dec` from the reference frames) | n/a |
| PCM s16le 8 kHz | USRP, IAX2/AllStar (after G.711), internal | 20 ms / 160 samples | built-in | n/a | n/a | — |
| G.711 µ-law / A-law | IAX2, USRP (µ-law RX) | 20 ms / 160 bytes | built-in (`olu-codec::g711`) | **verified** (all 256 codes round-trip; tone through Asterisk Echo, app_rpt) | **verified** | — |
| GSM 06.10 full rate | IAX2 | 20 ms / 33 bytes | built-in (`olu-codec::gsm`, written from ETSI EN 300 961) | **verified** (bit-exact against the libgsm reference on speech-like and random input; tone through Asterisk's GSM transcoding both ways) | **verified** (bit-exact, incl. 4000 random frames) | — |
| G.726, ADPCM, Speex | IAX2 | 20 ms | none yet (optional) | — | — | — |
| Opus | future SIP/WebRTC | — | libopus | — | — | — |

## Providers

A provider offers encoders and decoders for some profiles (`olu-codec`'s `Provider` trait); the
daemon keeps them in order of preference and uses the first that can encode or decode a profile.
`olud check` lists each provider's profiles and fails if a `[[cross_bridge]]` needs a codec no
provider has; at run time such a bridge is marked unavailable and everything else runs.

| Provider | Profiles | How it is supplied |
|---|---|---|
| `builtin` | µ-law, A-law, GSM 06.10 | written in OLU |
| `tcd` | IMBE, D-STAR AMBE, AMBE+2 (DMR 72-bit and 49-bit) | `libolu_tcd.so`, which the operator builds from their own tcd checkout with `providers/tcd/build.sh` (OLU ships none of tcd); `[codecs] tcd_library`; not loaded unless set |
| `codec2` | Codec2 3200, 1600 | the system's Codec2 library (`libcodec2.so.1.0` or `libcodec2.so`), or `[codecs] codec2_library`; absent = unavailable |
| DVSI (named per device) | D-STAR AMBE, AMBE+2 (49-bit; DMR 72-bit with OLU's FEC) | an AMBE-3000 or AMBE-3003 chip: ThumbDV, DV3000 or USB-3000/3003 on a serial port, or an AMBEserver over UDP; `[[codecs.dvsi]]`; preferred over the software providers. **Tested only against OLU's chip emulator** (`interop/dvsi`), not against a real chip |

### DVSI devices

`olu-codec::dvsi` drives the chip's packet interface:
- **Start-up.** Reset, then parity off, then product and version (shown by `olud check`).
- **Channel setup.** Each channel is set up as it is first used: rate (`RATEP`), gains, and `INIT`.
- **Requests.** One request at a time per device: 160 samples in, a frame out, or the reverse.
- **Channel allocation.**
  - Each rate (D-STAR, AMBE+2) gets its own channel where the chip has three.
  - An encoder and a decoder at the same rate share a channel.
  - A new stream resets only the half it uses.
  - An AMBE-3000 has one channel. It serves one stream each way at one rate; more streams on it share vocoder state, and mixed rates switch the channel back and forth. Use `max_streams` on the cross bridge to keep within that.
- **Failures.**
  - A device that stops answering is closed. Its frames fail.
  - The device is opened again on a later frame, at most every 5 s. Between attempts, frames fail at once rather than waiting for a reply.
  - A device missing at start-up does not stop the daemon.
- **Not driven:** the chip's IMBE (P25 full-rate) mode, and the older DV Dongle (AMBE-2020).

What is verified, and what is not:
- `interop/dvsi/run.sh` runs the driver against `dvsi_emu.py`. The emulator is OLU's own, written in Python apart from the driver, from the packet format other DVSI software uses. It vocodes with tcd.
- **Through a pseudo-terminal (serial path):** frames and decoded samples equal tcd's for all three profiles, at 460800 baud timing. One request and reply took about 8 ms (p99 12 ms).
- **Over UDP (as an AMBEserver) with three channels:**
  - Each profile run alone: frames and samples equal tcd's.
  - All three at once: frames equal for all three, and AMBE+2 samples equal. D-STAR samples differ, but that is not a driver fault: tcd's D-STAR and IMBE decoders draw unvoiced noise from one process-wide random generator, so their exact samples depend on what else is decoding. The speech is unchanged (corr 0.931 against 0.930 decoded alone; IMBE 0.935 against 0.935).
- **A ThumbDV at 460800 baud is limited by its serial line.** Each frame each way takes about 8 ms, so one chip carries one stream each way in real time.
- `olud check` identifies the devices. A device that goes away mid-stream is reopened and runs clean afterwards.
- **No real chip has been tested.** Byte layouts are checked against packets other software sends (parity, reset, speech and channel headers, rate words). A chip's own replies, timing and quirks are not known to OLU yet.

## Cross-mode bridges

`[[cross_bridge]]` joins systems of different modes: DMR, M17, D-STAR, NXDN, P25, YSF (V/D mode
2) and analog (USRP, IAX2) so far. Members
of the same mode hear each other directly (no transcoding); between modes each stream is decoded
once to 8 kHz PCM and encoded once per vocoder: DMR, NXDN and YSF DN share one AMBE+2 encoder (DMR's
72-bit frames carry the same 49 bits with OLU's FEC), P25 and YSF VW one IMBE encoder. Encrypted and data-only M17 streams are not
transcoded (counted as refused). DTMF is not carried to M17. Codec errors are counted and logged,
never replaced by made-up audio. Each cross bridge runs on a thread of its own at a lower CPU
priority (nice +5), so a slow or stalled provider holds up only its own bridge, and on a busy host
codec work yields to routing (docs/benchmarks.md). Vocoders are made while the bridge is idle, so a
call does not wait for them (making an AMBE+2 encoder takes about 6 ms). A bridge's status
(`/api/v1/systems`, `clients`) counts streams, frames in and out, refused streams, codec errors,
frames passed without decoding, and its load: `busy_us` (time spent decoding and encoding),
`max_us` (the longest single input) and `over_capacity` (streams refused at `max_streams`).
Codec2 models speech: a pure tone keeps its frequency but loses
about 19 dB at 3200 (more at 1600); speech-like input keeps its level.

How quality is judged: tones are a poor probe for these speech vocoders (Codec2 drops a pure
tone's level; IMBE moves 1 kHz to about 1.15 kHz), so the cross-mode kits send a synthetic speech
fixture (`interop/xcode/speech.py`) and score the decoded audio by the correlation of its
spectral envelope with what was sent (`compare.py`). One pass through a vocoder scores 0.93-0.96;
G.711 0.998. Controls: noise 0.005; the same speech in shuffled 300 ms chunks 0.10, played
backwards 0.58. An alignment must cover 80% of what was sent (shorter overlaps can correlate by
chance: before that rule, the backwards control scored 0.86 on 19 frames). mbelib decodes about 14 dB hotter than the input
and clips loud speech: only its correlation is used. The 72-bit D-STAR and DMR frames are
checked the way a receiver sees them: `dsd_dec.py` places the bits with the interleave tables of
DSD (read from a DSD checkout given at run time) and lets mbelib decode them, FEC included, so a
wrong layout shows as FEC errors (it did: the wrong byte bit order gave 447 errors in 300 frames).

DMR members are `SYSTEM:TS:TG`. The transcoder joins the DMR router as a multi-stream system on
TS1 of the first DMR member's talkgroup; the router maps it to each member's slot and talkgroup,
and DMR members hear each other unchanged. Output calls are a voice LC header, voice bursts A-F
(sync on A; EMB with colour code 1 and the embedded LC on B-E; a null fragment on F) and a
terminator with LC, from the source ID (a numeric source, else the bridge `radio_id`) to the
talkgroup. Calls are refused when the LC service options or an EMB show privacy. The kit reads
every burst back with MMDVMHost's own DMR classes (`dmr_check.cpp`, compiled from a checkout at
run time) and builds the DMR talker's call with them.

D-STAR output streams start with a header (MY: the source if it is a callsign, else the bridge
`callsign`; UR CQCQCQ; RPT1/RPT2 filled in by the sending system), then voice frames numbered
0-20 with the slow-data sync on frame 0 and filler elsewhere; the last frame is flagged (a
silent one is added when the audio ended on a frame boundary).

P25 output records carry the header and status bytes P25 network peers send, LCF 0 (group),
the bridge's `radio_id` as source unless the source is a number, algorithm 0x80; link-control
and encryption-sync parity is zero. P25Gateway, P25Parrot and OLU accept that, and an MMDVMHost
repeater transmits it (`interop/mmdvm/p25.sh`). A call ends on a whole LDU: the last one is
completed with silence (up to 160 ms), since a repeater transmits only whole LDUs.

IMBE likewise passes between P25 and YSF VW as its 88 bits.

AMBE+2 pass-through: on a cross bridge, a stream from DMR, NXDN or YSF reaches the other two of
these as its 49 parameter bits, re-blocked (3 per DMR burst, 4 per NXDN frame, 5 per YSF frame)
with the destination's FEC; only the silence that completes a last frame is encoded. The stream
is decoded only for the bridge's other members (analog, M17, D-STAR, P25). The transcoder's
status counts these frames as `passed`.

Rules: AMBE+2 is passed through between DMR, NXDN and YSF DN (framing verified for all three). YSF "VW" full-rate is
IMBE-family, not AMBE+2, and is verified per mode before use. OLU never infers compatibility from a codec name.
The Pi-Star reference applies a bitstream gain offset (b2) on AMBE+2 passthrough; this is planned as an optional
per-route level adjustment.

## The cross-mode matrix

`interop/matrix/matrix.sh` joins every mode on one cross bridge, each through an independent peer:
DMR, NXDN, YSF and P25 repeaters (MMDVMHost on emulated modems, through DMRGateway, NXDNGateway,
YSFGateway and P25Gateway), D-STAR and M17 on urfd, a USRP station, and (with `AST`) an AllStar
app_rpt node in Asterisk that OLU's IAX2 node links to, whose radio is a USRP station. Each mode's
radio or station talks in turn with the same 6 s of speech; what every other mode receives is
decoded by a decoder that is not OLU's and scored against the speech (envelope correlation,
`compare.py`): DMR, YSF and D-STAR with DSD's tables and mbelib, NXDN and P25 with mbelib (frames
taken out by MMDVMHost's classes), M17 with Codec2's reference `c2dec`; the USRP and IAX2 sides
are the audio the stations receive. All 56 directions pass (no FEC errors, correlation ≥ 0.85)
on 3 runs (2026-12-07); the table gives each direction's lowest score of the three. Cells without
IAX2 are the same on every run; those through Asterisk vary with its timing (IAX2 → USRP
0.931-0.991):

| from \ to | DMR | NXDN | YSF | P25 | D-STAR | M17 | USRP | IAX2 |
|---|---|---|---|---|---|---|---|---|
| DMR | — | 0.942 | 0.942 | 0.913 | 0.869 | 0.926 | 0.961 | 0.947 |
| NXDN | 0.942 | — | 0.942 | 0.913 | 0.869 | 0.926 | 0.961 | 0.946 |
| YSF | 0.942 | 0.942 | — | 0.913 | 0.869 | 0.926 | 0.961 | 0.956 |
| P25 | 0.891 | 0.891 | 0.891 | — | 0.851 | 0.927 | 0.936 | 0.928 |
| D-STAR | 0.909 | 0.909 | 0.909 | 0.889 | — | 0.915 | 0.93 | 0.929 |
| M17 | 0.915 | 0.915 | 0.915 | 0.925 | 0.887 | — | 0.95 | 0.94 |
| USRP | 0.942 | 0.942 | 0.942 | 0.921 | 0.871 | 0.95 | — | 0.992 |
| IAX2 | 0.938 | 0.938 | 0.938 | 0.914 | 0.867 | 0.952 | 0.931 | — |

Between DMR, NXDN and YSF the AMBE+2 frames are passed without decoding, so those cells are one
vocoder pass; USRP ↔ IAX2 is analog to analog (G.711 on the AllStar link); the rest are a decode
and an encode. The weakest is P25 → D-STAR (IMBE then D-STAR AMBE, 0.851). `compare.py` also
tries GOT shifted by fractions of a 20 ms frame (Asterisk can deliver audio part way into one).
Levels: mbelib's output runs 13-16 dB above its input (it decodes tcd's own encoding of the
speech at +15.7 dB for AMBE+2, +15.6 dB for IMBE, +12.8 dB for D-STAR AMBE), and the transcoded
calls decode at the same levels, so OLU adds no gain of its own; the USRP, IAX2 and M17 sides,
decoded at unity gain, are within 1.6 dB of the speech.

## Benchmarks: time and quality by provider

`interop/xcode/bench.sh` runs every profile the providers can both encode and decode over the
6 s speech fixture, alone and in tandem (decode to PCM, encode for the next codec), and scores the
result against the fixture with `compare.py` (envelope correlation; level difference). Times are
per 20 ms of audio, a tandem's the sum over its codecs; "real-time channels per core" is 20 ms
over the median encode + decode time. Quality here is measured on the providers' own decoding;
each profile's decoding is checked against independent decoders by the interop tests.
Host: x86_64, Intel Core i5-6500 @ 3.20GHz, 4 cores; 2026-12-07.

| Run | Provider | Encode µs (median / p99 per 20 ms) | Decode µs (median / p99) | Real-time channels per core | Envelope corr | Level dB |
|---|---|---|---|---|---|---|
| ulaw | builtin | 0.7 / 5.2 | 0.4 / 3.7 | 18066 | 0.992 | 0.1 |
| alaw | builtin | 0.5 / 1.7 | 0.4 / 3.1 | 21857 | 0.983 | 0.0 |
| gsm | builtin | 16.7 / 33.0 | 5.2 / 21.4 | 913 | 0.974 | -0.7 |
| codec2-3200 | codec2 | 50.7 / 115.4 | 33.5 / 73.4 | 237 | 0.94 | 1.6 |
| codec2-1600 | codec2 | 50.6 / 91.5 | 37.4 / 75.4 | 227 | 0.936 | 1.4 |
| imbe | tcd | 855.6 / 1149.6 | 107.8 / 204.2 | 20 | 0.933 | 0.1 |
| ambe-dstar | tcd | 878.3 / 1289.0 | 516.5 / 1061.5 | 14 | 0.92 | 1.1 |
| ambe2-dmr | tcd | 362.4 / 1707.8 | 39.6 / 60.8 | 49 | 0.961 | 0.4 |
| ambe2 | tcd | 364.2 / 1538.5 | 38.4 / 80.5 | 49 | 0.961 | 0.4 |
| ambe2+ambe-dstar | tcd+tcd | 1258.4 / 2868.6 | 576.1 / 1174.3 | 10 | 0.905 | 2.1 |
| ambe2+imbe | tcd+tcd | 1210.2 / 3268.6 | 147.3 / 276.2 | 14 | 0.913 | 0.6 |
| ambe2+codec2-3200 | tcd+codec2 | 405.0 / 1636.7 | 71.7 / 105.9 | 41 | 0.899 | 3.8 |
| ambe-dstar+ambe2 | tcd+tcd | 1228.4 / 1589.0 | 544.0 / 1107.3 | 11 | 0.917 | -1.1 |
| ambe-dstar+imbe | tcd+tcd | 1759.4 / 2512.4 | 613.3 / 1252.3 | 8 | 0.904 | -1.2 |
| ambe-dstar+codec2-3200 | tcd+codec2 | 921.8 / 1229.1 | 538.8 / 1100.2 | 13 | 0.899 | -1.8 |
| imbe+ambe2 | tcd+tcd | 1224.2 / 1565.0 | 139.5 / 282.2 | 14 | 0.911 | -0.0 |
| imbe+ambe-dstar | tcd+tcd | 1798.8 / 2226.9 | 885.8 / 1480.2 | 7 | 0.893 | 0.8 |
| imbe+codec2-3200 | tcd+codec2 | 934.5 / 1367.6 | 145.0 / 315.8 | 18 | 0.926 | -0.1 |
| codec2-3200+ambe2 | codec2+tcd | 408.8 / 627.0 | 68.8 / 122.4 | 41 | 0.898 | 0.9 |
| codec2-3200+ambe-dstar | codec2+tcd | 991.7 / 1401.9 | 709.5 / 1572.9 | 11 | 0.907 | 3.1 |
| codec2-3200+imbe | codec2+tcd | 967.2 / 1283.5 | 152.1 / 288.1 | 17 | 0.916 | 1.6 |
| ambe2+ambe-dstar+imbe | tcd+tcd+tcd | 2146.1 / 4206.0 | 654.7 / 1319.9 | 7 | 0.884 | 0.0 |
| ambe2+ambe2 | tcd+tcd | 727.7 / 2918.7 | 77.2 / 126.3 | 24 | 0.939 | 1.4 |
| ambe-dstar+ambe-dstar | tcd+tcd | 1767.3 / 2646.6 | 1041.7 / 2310.8 | 7 | 0.881 | -1.8 |
| imbe+imbe | tcd+tcd | 1758.9 / 4826.7 | 218.5 / 844.4 | 10 | 0.905 | 0.1 |
| codec2-3200+codec2-3200 | codec2+codec2 | 103.7 / 161.7 | 70.3 / 147.6 | 114 | 0.88 | 3.6 |

Reading it: one vocoder pass scores 0.92-0.96; each further decode and re-encode costs about
0.02-0.05 even within the same codec (ambe2+ambe2: 0.939 against 0.961), which is why DMR, NXDN
and YSF DN pass AMBE+2 and P25 and YSF VW pass IMBE between them without decoding. The software
AMBE encoders dominate the cost (about 0.4 ms per 20 ms for AMBE+2, 0.85 ms for D-STAR AMBE and
IMBE, median; tails to a few ms), so one x86_64 core of this class carries on the order of ten
D-STAR or P25 transcoded streams, or about fifty AMBE+2. ARM64 is not measured yet. A cross
bridge's `max_streams` caps the streams it transcodes at once; the P25 repeater test's bridge
(P25 ↔ USRP) reported 0.73 ms of codec work per input frame, 4.8 ms at most.

Licence/patent: AMBE/AMBE+2/IMBE are DVSI technologies. Some patents have expired and others may not have.
Software AMBE providers sit behind off-by-default cargo features, and the operator is responsible for
confirming they may use them. OLU bundles no firmware.
