#!/usr/bin/env bash
# D-STAR interop between OLU and a locally built urfd, entirely on 127.0.0.1.
#   URFD=/path/to/urfd [PROTO=dextra|dcs|dplus] [OUT=dir] interop/dstar/run.sh
# Uses interop/urfd/urfd.ini (DExtra on 127.0.0.1:31001, DCS on 31051, DPlus on 21001). Nothing connects off the machine.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${URFD:?set URFD to the urfd binary}"
PROTO=${PROTO:-dextra}
case $PROTO in
  dextra) UP=31001; PFX=XRF ;;
  dcs) UP=31051; PFX=DCS ;;
  dplus) UP=21001; PFX=REF ;;
  *) echo "PROTO must be dextra, dcs or dplus"; exit 2 ;;
esac
# Expected voice markers. urfd's DPlus side replaces the last frame's AMBE with its
# end-of-stream pattern (0x55).
if [ "$PROTO" = dplus ]; then EXP="$(seq -s ' ' 0 40) 85 "; REFLCALL='reflector_callsign = "REF999"'; else EXP="$(seq -s ' ' 0 41) "; REFLCALL=; fi
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-dstar --example dstar_station || exit 1
olud=$root/target/release/olud
st="$root/target/release/examples/dstar_station $PROTO"

run=$OUT/urfd-run
mkdir -p "$run"
: > "$run/empty.dat"
for f in blacklist interlink terminal; do : > "$run/urfd.$f"; done
printf '*\n' > "$run/urfd.whitelist"
sed "s|@RUN@|$run|g" "$root/interop/urfd/urfd.ini" > "$run/urfd.ini"
sed "s|@PROTO@|$PROTO|g; s|@URFD_PORT@|$UP|g; s|@REFLCALL@|$REFLCALL|" "$here/olu.toml" > "$OUT/olu.toml"

"$URFD" "$run/urfd.ini" > "$OUT/urfd.log" 2>&1 &
U=$!
sleep 2
RUST_LOG=info "$olud" run --config "$OUT/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
trap 'kill $U $O 2>/dev/null; wait $U $O 2>/dev/null' EXIT
sleep 4

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
api() { curl -s 127.0.0.1:18083/api/v1/systems; }

check "OLU $PROTO client linked to urfd (${PFX}999)" "api | grep -q '\"XUP\":{[^}]*\"state\":\"linked (${PFX}999)\"'"

# 1: station on OLU XRF:A talks (2 superframes); station on urfd C hears it.
$st 127.0.0.1:$UP N0LIS B C 5 > "$OUT/s1-urfd-listener.jsonl" &
L=$!
$st 127.0.0.1:30101 W1AW B A 4 "send:W1AW:XRF990 A:1a2b:42" > "$OUT/s1-olu-talker.jsonl"
wait $L
check "OLU->urfd: header from W1AW heard on urfd C" "grep -q '\"event\":\"header\",\"stream_id\":\"1a2b\",\"my\":\"W1AW\"' $OUT/s1-urfd-listener.jsonl"
check "OLU->urfd: 42 voice frames, in order, last flagged" "[ \$(grep -c '\"event\":\"voice\",\"stream_id\":\"1a2b\"' $OUT/s1-urfd-listener.jsonl) -eq 42 ] && [ \"\$(grep '\"stream_id\":\"1a2b\"' $OUT/s1-urfd-listener.jsonl | grep -o '\"marker\":[0-9]*' | cut -d: -f2 | tr '\n' ' ')\" = \"$EXP\" ] && grep '\"event\":\"voice\",\"stream_id\":\"1a2b\"' $OUT/s1-urfd-listener.jsonl | tail -1 | grep -q '\"last\":true'"

# 2: station on urfd C talks; station on OLU XRF:A hears it.
$st 127.0.0.1:30101 N0LIS B A 5 > "$OUT/s2-olu-listener.jsonl" &
L=$!
$st 127.0.0.1:$UP N0CALL B C 4 "send:N0CALL:${PFX}999 C:3c4d:42" > "$OUT/s2-urfd-talker.jsonl"
wait $L
check "urfd->OLU: header from N0CALL heard on OLU XRF:A, RPT2 rewritten, CRC valid" "grep '\"stream_id\":\"3c4d\",\"my\":\"N0CALL\"' $OUT/s2-olu-listener.jsonl | head -1 | grep -q '\"rpt2\":\"XRF990 A\",\"suffix\":\"OLU\",\"crc_ok\":true'"
check "urfd->OLU: 42 voice frames, in order, last flagged" "[ \$(grep -c '\"event\":\"voice\",\"stream_id\":\"3c4d\"' $OUT/s2-olu-listener.jsonl) -eq 42 ] && [ \"\$(grep '\"event\":\"voice\",\"stream_id\":\"3c4d\"' $OUT/s2-olu-listener.jsonl | grep -o '\"marker\":[0-9]*' | cut -d: -f2 | tr '\n' ' ')\" = \"$EXP\" ] && grep '\"event\":\"voice\",\"stream_id\":\"3c4d\"' $OUT/s2-olu-listener.jsonl | tail -1 | grep -q '\"last\":true'"

# 3: OLU reflector basics.
$st 127.0.0.1:30101 K1ABC B B 4 > "$OUT/s3-keepalive.jsonl"
if [ "$PROTO" = dplus ]; then
  check "OLU reflector links a DPlus station and sends keepalives" "grep -q linked $OUT/s3-keepalive.jsonl && grep -q '\"event\":\"keepalive\"' $OUT/s3-keepalive.jsonl"
else
  check "OLU reflector keepalive carries its callsign" "grep -q '\"event\":\"keepalive\",\"from\":\"XRF990\"' $OUT/s3-keepalive.jsonl"
  $st 127.0.0.1:30101 K1ABC B Q 2 > "$OUT/s3-nak.jsonl"
  check "OLU reflector NAKs an unknown module" "grep -q nak $OUT/s3-nak.jsonl"
fi

# 4: the link survives urfd's 30 s keepalive timeout.
sleep 30
check "OLU->urfd link survives 40 s" "api | grep -q '\"XUP\":{[^}]*\"state\":\"linked (${PFX}999)\"' && ! grep -q 'N0OLU.*keepalive timeout' $OUT/urfd.log"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
