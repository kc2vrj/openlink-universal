# Third-party licences

Vendored test fixtures and reference data are listed in `NOTICE`.
licences can be audited with `cargo deny check licenses` (configuration to follow).
Codec providers loaded at run time, not shipped with OLU:

| Provider | Library | Licence | How |
|---|---|---|---|
| `tcd` | tcd vocoders (nostar/tcd: imbe_vocoder, mbe; GPL-3.0, parts ISC) | GPL-3.0 | built by the operator from their own checkout with `providers/tcd/build.sh` (OLU's own GPL-3.0-or-later interface file), `dlopen`ed |
| `codec2` | Codec2 (drowe67/codec2) | LGPL-2.1 | `dlopen` of the system library (`libcodec2.so.1.0`), through the `libloading` crate (ISC) |

Planned linked codec providers and their licences: see `docs/research/UPSTREAM_MATRIX.md` and `CODEC_SUPPORT.md`.
