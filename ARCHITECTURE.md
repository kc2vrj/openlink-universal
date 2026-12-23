# Architecture

See `docs/adr/` for decisions. Overview:

```
            +-------------------- olud (one process) ---------------------+
 UDP/TCP    |  protocol adapters (one task per instance, per role)        |
 ---------> |   dmr::{master,peer,openbridge}  dstar  ysf  fcs  nxdn      |
            |   p25  m17  iax2  usrp                                       |
            |        |  StreamEvent (typed, protocol-neutral)  ^            |
            |        v                                         |            |
            |   router: rooms, bindings, ACL, arbitration, loop/dedup,     |
            |           hang timers, rewrite, passthrough vs transcode     |
            |        |                                         ^            |
            |        v                                         |            |
            |   codec engine: providers (software first, hardware pools), |
            |   decode-once / encode-once-per-profile, PCM DSP            |
            |                                                             |
            |   control plane: config (TOML, validated, atomic reload),   |
            |   file-backed state, metrics, REST/WS API (Axum)          |
            +-------------------------------------------------------------+
                 ^ web dashboard (JavaScript)   ^ TUI (Ratatui, via API)
```

## Workspace layout (Cargo)

| Crate | Purpose |
|---|---|
| `crates/olu-core` | IDs, `StreamEvent`, `CodecProfile`, endpoint/room types, ACL ranges, shared errors |
| `crates/olu-router` | Room router, bindings, arbitration, dedup/loop guard, rewrite rules |
| `crates/olu-config` | Versioned TOML schema, validation, secret references |
| `crates/olu-dmr` | Homebrew (HBP) wire codec, master, peer, OpenBridge |
| `crates/olu-m17` | M17 addresses, CRC, IP frames, reflector and reflector client |
| `crates/olu-ysf` | YSF FICH codec, network frames, reflector and reflector client |
| `crates/olu-p25` | P25 Phase 1 network records, reflector, client, encryption guard |
| `crates/olu-usrp` | USRP packets and a point-to-point PCM endpoint |
| `crates/olu-iax2` | IAX2 frames, registration, jitter buffer, and a call endpoint with an AllStarLink profile (virtual nodes, link DTMF) |
| `crates/olu-codec` | Codec provider interface and registry; built-in G.711 and GSM 06.10; Codec2 through the shared library |
| `crates/olu-nxdn` | NXDN reflector network packets, reflector and client |
| `crates/olu-dstar` | D-STAR header/CRC, DSVT, DExtra, DCS and DPlus reflector and client |
| `crates/olu-migrate` | `hblink.cfg` and static `rules.py` import (parsed, never executed) |
| `crates/olud` | Daemon binary wiring adapters + router + API |
| `crates/olu-echolink` | EchoLink packet and directory formats |
| `crates/olu-tui` | Ratatui client for the management API |

## Concurrency rules
- Each adapter instance owns its socket and state machine on its own Tokio task. Nothing global is locked
  on the packet path.
- Adapters talk to the router over bounded mpsc channels. When a channel is full, frames of that stream
  are dropped and counted, and the router keeps running.
- Codec work runs on dedicated blocking threads per provider channel. Hardware I/O never runs on the async
  executor.
- Timers (keepalive, stream timeout, hang time) are per-instance `tokio::time` intervals.

## Wire-format rule
Every parser takes `&[u8]` and returns a typed value or a typed error. It never panics or indexes out of bounds,
and parser vectors, loopback tests and randomized ingress tests cover portions of the supported protocols. Every encoder round-trips through its parser in tests.
