# ADR-0001: Rust + Tokio core, C/C++ codecs over FFI

Status: accepted (2026-12-03)

## Context
The core must run hundreds of UDP endpoints with low jitter on x86_64 and ARM64 (Pi, Jetson). It has to parse
untrusted packets from the internet. Existing implementations are Python/Twisted (HBLink3) and C++ (urfd, xlxd,
MMDVM tools).

## Options
1. **Extend HBLink3.** It is Python with a single-threaded Twisted reactor and no type safety, and its
   protocol coverage is DMR only. Its throughput and codec integration would cap OLU.
2. **Extend urfd.** It is C++ and already multiprotocol, but its architecture is reflector-module-centric:
   it has no Homebrew master/OpenBridge parity, no IAX2/USRP, and no router abstraction. Its GPL-3.0 code can
   still be reused selectively.
3. **Clean Rust implementation.** It gives memory-safe parsing of hostile input, async I/O, one static
   binary per target, and FFI for the proven C/C++ vocoders.

## Decision
Option 3. Protocols are clean-room Rust state machines, using HBLink3, MMDVM tools and urfd as behavioural
references and interop targets. Codecs are C/C++ behind a `CodecProvider` trait, built with `cc`/`cmake` and
compiled only with explicit cargo features. The API uses Axum, the UI React/TypeScript, the TUI Ratatui, and
storage SQLite (sqlx), with PostgreSQL optional later.

## Consequences
Every protocol is reimplemented, which costs more up front, so interop tests against the reference
implementations are mandatory before a mode is called native. Codec providers run on dedicated blocking
threads, so they cannot stall the async router.
