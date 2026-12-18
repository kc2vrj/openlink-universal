#!/usr/bin/env bash
# Cross-mode interop: analog (USRP) <-> P25 (IMBE) through OLU's transcoder and the tcd provider,
# with P25Parrot (P25Clients) as the independent P25 peer and mbelib as the independent IMBE
# decoder. Loopback only.
#   TCD_LIB=/path/libolu_tcd.so P25CLIENTS=/path/P25Clients MBE=/path/libmbe.so [OUT=dir] interop/xcode/p25.sh
# Audio is a synthetic speech fixture (speech.py); compare.py scores the decoded audio by the
# correlation of its spectral envelope with what was sent (one IMBE pass ~0.94; the same speech shuffled ~0.10).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${TCD_LIB:?set TCD_LIB to libolu_tcd.so}" "${P25CLIENTS:?set P25CLIENTS to a built P25Clients checkout}" "${MBE:?set MBE to libmbe.so from mbelib}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-p25 --example p25_station || exit 1
olud=$root/target/release/olud
station=$root/target/release/examples/usrp_station
p25=$root/target/release/examples/p25_station
python3 "$here/speech.py" "$OUT/speech.pcm" 6
sed "s|@TCD@|$TCD_LIB|" "$here/olu-p25.toml" > "$OUT/olu.toml"

"$P25CLIENTS/P25Parrot/P25Parrot" 42021 > "$OUT/parrot.log" 2>&1 &
P=$!
RUST_LOG=info "$olud" run --config "$OUT/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
trap 'kill $P $O 2>/dev/null; wait $P $O 2>/dev/null' EXIT
sleep 3

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
score() { python3 "$here/compare.py" "$OUT/speech.pcm" "$1"; }
corr() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get('envelope_corr', 0))" "$1"; }

check "transcoder running with the tcd provider" "grep -q 'tcd provider loaded' $OUT/olud.log && grep -q 'cross bridge started' $OUT/olud.log"
# The client polls every 5 s until P25Parrot answers: wait for the link, up to 15 s.
for _ in $(seq 30); do curl -s 127.0.0.1:18083/api/v1/systems | grep -q '"P25U":{[^}]*"state":"linked' && break; sleep 0.5; done
check "OLU client P25U linked to P25Parrot" "curl -s 127.0.0.1:18083/api/v1/systems | grep -q '\"P25U\":{[^}]*\"state\":\"linked'"

# The USRP station speaks for 6 s; a P25 station on OLU's reflector records the IMBE frames.
# P25Parrot gets the same call through P25U and plays it back ~2 s after it ends: OLU decodes
# that echo back to the USRP station.
"$p25" net 127.0.0.1:41010 N0NET 24 record:"$OUT/p25-net.imbe" > "$OUT/p25-net.jsonl" &
N=$!
sleep 2
"$station" 32411 127.0.0.1:34411 20 play:"$OUT/speech.pcm" rec:"$OUT/echo.pcm" > "$OUT/usrp.json"
wait $N
head -c $((300 * 11)) "$OUT/p25-net.imbe" > "$OUT/p25-call.imbe"
python3 "$here/mbe_dec.py" "$MBE" imbe "$OUT/p25-call.imbe" "$OUT/p25-call.mbe.pcm"
s1=$(score "$OUT/p25-call.mbe.pcm"); echo "USRP->P25, decoded by mbelib: $s1"
check "USRP->P25: OLU's IMBE frames decode with mbelib to the speech sent (envelope corr >= 0.85)" "python3 -c 'import sys; sys.exit(not $(corr "$s1") >= 0.85)'"
check "USRP->P25: one record per 20 ms (>= 299 voice records in the call)" "[ \$(stat -c %s $OUT/p25-net.imbe) -ge $((299 * 11)) ]"
check "USRP->P25: source ID is the bridge's radio_id, group call, unencrypted, ended by 0x80" "grep -q '\"src\":3100001' $OUT/p25-net.jsonl && grep -q '\"lcf\":0' $OUT/p25-net.jsonl && grep -q '\"kind\":\"80\"' $OUT/p25-net.jsonl"
s2=$(score "$OUT/echo.pcm"); echo "USRP->P25->P25Parrot->P25->USRP: $s2"
check "P25->USRP: P25Parrot's replay of the call, decoded by OLU, is the speech sent (corr >= 0.85)" "python3 -c 'import sys; sys.exit(not $(corr "$s2") >= 0.85)'"
check "P25->USRP: level within 6 dB" "python3 -c 'import json,sys; sys.exit(not abs(json.loads(sys.argv[1])[\"level_db\"]) <= 6)' '$s2'"
curl -s 127.0.0.1:18083/api/v1/systems > "$OUT/status.json"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('$OUT/status.json'))['xc:Y']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
