# ADR-0003: Project licence GPL-3.0-or-later

Status: accepted (2026-12-03, confirmed by the maintainers).

The dependency review is in `docs/research/UPSTREAM_MATRIX.md`. The codec providers most likely to be linked
(tcd's vocoders) and the protocol references (hblink3, urfd, xlxd) are GPL-3.0. Codec2 (LGPL-2.1) and mbelib
(ISC) are compatible with GPL-3.0. GPL-2.0-only projects (the MMDVM tools) are used only as references and interop
targets, never linked, so they do not constrain the choice. GPL-3.0-or-later keeps every planned provider legally
combinable in one binary. A permissive licence would force each GPL provider into a separate process.

Codecs restricted by patents or licences (AMBE family) are behind cargo features that are off by default, and
each one carries a licence/patent note in CODEC_SUPPORT.md. OLU never bundles DVSI firmware or MD380 firmware images.
