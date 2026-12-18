#!/usr/bin/env bash
# Cross-mode interop: analog (USRP) <-> D-STAR (AMBE 2400x1200) through OLU's transcoder and the
# tcd provider, with urfd as the D-STAR reflector and an on-air style decoder (DSD's interleave
# tables, read from a DSD checkout, plus mbelib) as the independent check. Loopback only.
#   URFD=/path/urfd TCD_LIB=/path/libolu_tcd.so MBE=/path/libmbe.so DSD=/path/dsd-checkout [OUT=dir] interop/xcode/dstar.sh
# Audio is the synthetic speech fixture (speech.py), scored by compare.py.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${URFD:?set URFD to the urfd binary}" "${TCD_LIB:?set TCD_LIB to libolu_tcd.so}" "${MBE:?set MBE to libmbe.so from mbelib}" "${DSD:?set DSD to a DSD source checkout}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-dstar --example dstar_station || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
olud=$root/target/release/olud
station=$root/target/release/examples/usrp_station
ds="$root/target/release/examples/dstar_station dextra"
python3 "$here/speech.py" "$OUT/speech.pcm" 6
# The D-STAR talker's frames: the fixture encoded once, checked with the independent decoder below.
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe-dstar < "$OUT/speech.pcm" > "$OUT/talker.ambe"
sed "s|@TCD@|$TCD_LIB|" "$here/olu-dstar.toml" > "$OUT/olu.toml"

run=$OUT/urfd-run
mkdir -p "$run"
: > "$run/empty.dat"
for f in blacklist interlink terminal; do : > "$run/urfd.$f"; done
printf '*\n' > "$run/urfd.whitelist"
sed "s|@RUN@|$run|g" "$root/interop/urfd/urfd.ini" > "$run/urfd.ini"
"$URFD" "$run/urfd.ini" > "$OUT/urfd.log" 2>&1 &
U=$!
sleep 2
RUST_LOG=info "$olud" run --config "$OUT/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
trap 'kill $U $O 2>/dev/null; wait $U $O 2>/dev/null' EXIT
sleep 4

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
score() { python3 "$here/compare.py" "$OUT/speech.pcm" "$1"; }
field() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }
dsd() { python3 "$here/dsd_dec.py" "$DSD" "$MBE" dstar "$1" "$2"; }

check "transcoder running with the tcd provider" "grep -q 'tcd provider loaded' $OUT/olud.log && grep -q 'cross bridge started' $OUT/olud.log"
check "OLU client XUP linked to urfd (XRF999 C)" "curl -s 127.0.0.1:18084/api/v1/systems | grep -q '\"XUP\":{[^}]*\"state\":\"linked'"
t=$(dsd "$OUT/talker.ambe" "$OUT/talker.pcm"); echo "fixture as D-STAR, on-air decoder: $t $(score "$OUT/talker.pcm")"
check "the D-STAR fixture frames decode with no FEC errors (layout check of the encoder)" "[ $(field "$t" fec_errors) -eq 0 ] && [ $(field "$t" fec_errors2) -eq 0 ]"

# 1: the USRP station speaks for 6 s; stations on urfd C and on OLU's XRF:A record the AMBE.
$ds 127.0.0.1:31001 N0URF B C 12 record:"$OUT/urfd-rx.ambe" > "$OUT/s1-urfd.jsonl" &
L1=$!
$ds 127.0.0.1:30111 N0XRF B A 12 record:"$OUT/xrf-rx.ambe" > "$OUT/s1-xrf.jsonl" &
L2=$!
sleep 2
"$station" 32421 127.0.0.1:34421 9 play:"$OUT/speech.pcm" > "$OUT/s1-usrp.json"
wait $L1 $L2
for who in urfd xrf; do
  r=$(dsd "$OUT/$who-rx.ambe" "$OUT/$who-rx.pcm"); s=$(score "$OUT/$who-rx.pcm"); echo "USRP->D-STAR at $who: $r $s"
  check "USRP->D-STAR ($who): FEC clean under the on-air decoder, speech kept (corr >= 0.85)" "[ $(field "$r" fec_errors) -eq 0 ] && python3 -c 'import sys; sys.exit(not $(field "$s" envelope_corr) >= 0.85)'"
done
check "USRP->D-STAR (urfd): header from N0OLU, 300+ voice frames, last flagged" "grep -q '\"event\":\"header\",[^}]*\"my\":\"N0OLU' $OUT/s1-urfd.jsonl && [ \$(grep -c '\"event\":\"voice\"' $OUT/s1-urfd.jsonl) -ge 300 ] && grep '\"event\":\"voice\"' $OUT/s1-urfd.jsonl | tail -1 | grep -q '\"last\":true'"

# 2: a station on urfd C talks with the fixture's AMBE; OLU decodes it to the USRP station.
"$station" 32421 127.0.0.1:34421 15 rec:"$OUT/s2-usrp.pcm" > "$OUT/s2-usrp.json" &
L=$!
sleep 1
$ds 127.0.0.1:31001 W1AW B C 12 send:W1AW:"XRF999 C":5e6f:300 ambe:"$OUT/talker.ambe" > "$OUT/s2-talker.jsonl"
wait $L
s=$(score "$OUT/s2-usrp.pcm"); echo "D-STAR(urfd)->USRP: $s"
check "D-STAR->USRP: urfd's stream, decoded by OLU, is the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(field "$s" envelope_corr) >= 0.85 and abs($(field "$s" level_db)) <= 6))'"
check "D-STAR->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' $OUT/s2-usrp.json"
curl -s 127.0.0.1:18084/api/v1/systems > "$OUT/status.json"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('$OUT/status.json'))['xc:Z']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
