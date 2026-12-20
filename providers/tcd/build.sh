#!/usr/bin/env bash
# Build libolu_tcd.so, the library behind OLU's `tcd` codec provider, from your own checkout of
# tcd (https://github.com/nostar/tcd, GPL-3.0) and the interface in this directory.
#   TCD=/path/to/tcd [OUT=dir] providers/tcd/build.sh
# Then point OLU at it: [codecs] tcd_library = "<OUT>/libolu_tcd.so".
# The vocoders are software implementations of DVSI-designed codecs; you are responsible for
# confirming you may use them where you operate (see CODEC_SUPPORT.md).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
: "${TCD:?set TCD to a tcd checkout}"
OUT="${OUT:-$PWD}"
mkdir -p "$OUT"
for d in mbe imbe_vocoder; do [ -d "$TCD/$d" ] || { echo "$TCD has no $d/: not a tcd checkout" >&2; exit 1; }; done
echo "tcd: $(git -C "$TCD" log -1 --format='%h %ci' 2>/dev/null || echo 'not a git checkout')"
# MBEVocoder allocates an AMBE+2 decoder and encoder and, in checkouts so far, never frees them:
# over 500 KB lost per vocoder. Build from a corrected copy; the checkout is left as it is.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cp -r "$TCD/mbe" "$TCD/imbe_vocoder" "$TMP/"
V="$TMP/mbe/mbevocoder.cpp"
if ! grep -q 'ambe2_decoder_free' "$V"; then
  sed -i 's/^\([[:space:]]*\)delete m_mbelibParms;/&\n\1ambe2_decoder_free(d);\n\1ambe2_encoder_free(e);/' "$V"
  grep -q 'ambe2_decoder_free(d);' "$V" || { echo "cannot correct the leak in mbe/mbevocoder.cpp: unfamiliar tcd version" >&2; exit 1; }
fi
${CXX:-g++} -std=c++17 -O2 -fPIC -shared -w -I"$TMP" -I"$TCD" -I"$TCD/codec2" \
  "$HERE/olu_tcd.cpp" "$TMP"/mbe/*.cpp "$TMP"/imbe_vocoder/*.cpp -o "$OUT/libolu_tcd.so" -pthread
echo "built $OUT/libolu_tcd.so"
