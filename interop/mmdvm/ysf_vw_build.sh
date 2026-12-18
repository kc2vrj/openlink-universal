#!/usr/bin/env bash
# Builds ysf_vw (see ysf_vw.cpp) from a DroidStar checkout: DROIDSTAR=/path OUT=dir interop/mmdvm/ysf_vw_build.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
: "${DROIDSTAR:?}" "${OUT:?}"
D=$DROIDSTAR
{
  sed -n '/^const uint32_t IMBE_INTERLEAVE\[\] = {/,/};/p' "$D/ysf.cpp"
  sed -n '/^void YSF::encode_imbe(uint8_t\* data, const uint8_t\* imbe)/,/^}/p' "$D/ysf.cpp" | sed 's/^void YSF::encode_imbe/static void encode_imbe/'
  sed -n '/^void YSF::decode_vw(uint8_t\* data)/,/^}/p' "$D/ysf.cpp" \
    | sed 's/^void YSF::decode_vw(uint8_t\* data)/static void decode_vw(uint8_t* data, std::vector<uint8_t>\& m_rximbecodecq)/; s/\.append(/.push_back(/'
} > "$OUT/droidstar_vw.h"
for f in IMBE_INTERLEAVE 'static void encode_imbe' 'static void decode_vw'; do
  grep -q "$f" "$OUT/droidstar_vw.h" || { echo "could not extract $f from $D/ysf.cpp" >&2; exit 1; }
done
g++ -std=c++17 -O1 -w -I"$D" -I"$OUT" "$here/ysf_vw.cpp" "$D"/YSFFICH.cpp "$D"/YSFConvolution.cpp "$D"/Golay24128.cpp "$D"/chamming.cpp "$D"/CRCenc.cpp -o "$OUT/ysf_vw"
