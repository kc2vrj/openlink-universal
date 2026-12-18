#!/usr/bin/env bash
# Codec benchmark: per-provider encode/decode time and the speech quality of single codecs and of
# tandems (decode to PCM and re-encode), scored against the speech fixture by compare.py.
#   TCD_LIB=/path/libolu_tcd.so [OUT=dir] interop/xcode/bench.sh
# Prints a Markdown table. Quality is measured on the providers' own decoding; each profile's
# decoding is checked against independent decoders by the interop tests.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${TCD_LIB:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olu-codec --example codec_bench
python3 "$here/speech.py" "$OUT/speech.pcm" 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_bench" "$OUT/speech.pcm" "$OUT/runs" > "$OUT/bench.jsonl"
echo "Host: $(uname -m), $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'), $(nproc) cores; $(date -u +%Y-%m-%d)"
echo
echo "| Run | Provider | Encode µs (median / p99 per 20 ms) | Decode µs (median / p99) | Real-time channels per core | Envelope corr | Level dB |"
echo "|---|---|---|---|---|---|---|"
while read -r line; do
  run=$(python3 -c "import json,sys; print(json.loads(sys.argv[1])['run'])" "$line")
  q=$(python3 "$here/compare.py" "$OUT/speech.pcm" "$OUT/runs/$run.pcm")
  python3 -c "
import json, sys
r, q = json.loads(sys.argv[1]), json.loads(sys.argv[2])
print(f\"| {r['run']} | {r['provider']} | {r['enc_us_median']} / {r['enc_us_p99']} | {r['dec_us_median']} / {r['dec_us_p99']} | {int(r['rt_channels'])} | {q['envelope_corr']} | {q.get('level_db', '')} |\")" "$line" "$q"
done < "$OUT/bench.jsonl"
