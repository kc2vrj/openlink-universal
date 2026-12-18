#!/usr/bin/env bash
# M17 interop between OLU and a locally built urfd, entirely on 127.0.0.1.
#   URFD=/path/to/urfd/reflector/urfd [OUT=dir] interop/urfd/run.sh
# Builds olud and the m17_radio test station, starts urfd and olud, runs the scenarios and prints
# a pass/fail line per check. Nothing connects off the machine.
#
# Building urfd for this test (no DHT, no transcoder): in urfd/reflector, copy ../config/urfd.mk
# here, set DHT = false, and run `make urfd` (needs libcurl and nlohmann-json headers).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${URFD:?set URFD to the urfd binary}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-m17 --example m17_radio || exit 1
olud=$root/target/release/olud
radio=$root/target/release/examples/m17_radio

run=$OUT/urfd-run
mkdir -p "$run"
: > "$run/empty.dat"
for f in whitelist blacklist interlink terminal; do : > "$run/urfd.$f"; done
printf '*\n' > "$run/urfd.whitelist"
sed "s|@RUN@|$run|g" "$here/urfd.ini" > "$run/urfd.ini"

"$URFD" "$run/urfd.ini" > "$OUT/urfd.log" 2>&1 &
U=$!
sleep 2
RUST_LOG=info "$olud" run --config "$here/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
trap 'kill $U $O 2>/dev/null; wait $U $O 2>/dev/null' EXIT
sleep 3

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
frames() { grep -c '"event":"frame"' "$1"; }

check "OLU client UP linked to urfd module C" "curl -s 127.0.0.1:18081/api/v1/systems | grep -q '\"UP\":{[^}]*\"state\":\"linked\"'"

# 1: station on OLU REF:A talks; station on urfd C hears it.
"$radio" 127.0.0.1:17100 N0CALL C 6 > "$OUT/s1-urfd-listener.jsonl" &
L=$!
"$radio" 127.0.0.1:17200 W1AW A 4 send:M17-OLU\ A:1a2b:25 > "$OUT/s1-olu-talker.jsonl"
wait $L
check "urfd accepts a station link (ACKN)" "grep -q '\"event\":\"linked\"' $OUT/s1-urfd-listener.jsonl"
check "OLU->urfd: 25 frames from W1AW heard on urfd C" "[ \$(grep '\"src\":\"W1AW\"' $OUT/s1-urfd-listener.jsonl | grep -c '\"event\":\"frame\"') -ge 25 ]"
check "OLU->urfd: last-frame flag delivered" "grep '\"src\":\"W1AW\"' $OUT/s1-urfd-listener.jsonl | grep -q '\"last\":true'"

# 2: station on urfd C talks; station on OLU REF:A hears it.
"$radio" 127.0.0.1:17200 W1AW A 6 > "$OUT/s2-olu-listener.jsonl" &
L=$!
"$radio" 127.0.0.1:17100 N0CALL C 4 send:URF999\ \ C:3c4d:25 > "$OUT/s2-urfd-talker.jsonl"
wait $L
check "urfd->OLU: frames from N0CALL heard on OLU REF:A" "[ \$(grep '\"src\":\"N0CALL\"' $OUT/s2-olu-listener.jsonl | grep -c '\"event\":\"frame\"') -ge 24 ]"
check "urfd->OLU: last-frame flag delivered" "grep '\"src\":\"N0CALL\"' $OUT/s2-olu-listener.jsonl | grep -q '\"last\":true'"
check "urfd->OLU: audio payload sequence intact" "[ \"\$(grep '\"src\":\"N0CALL\"' $OUT/s2-olu-listener.jsonl | grep -o '\"payload0\":[0-9]*' | cut -d: -f2 | sort -nu | wc -l)\" -ge 24 ]"

# 3: keepalives. urfd pings every 3 s and drops a client after 30 s of silence; OLU's link must
# still be up after 40 s.
"$radio" 127.0.0.1:17200 K1ABC B 5 > "$OUT/s3-olu-ping.jsonl"
check "OLU reflector sends PING with its designator" "grep -q '\"event\":\"ping\",\"from\":\"M17-OLU\"' $OUT/s3-olu-ping.jsonl"
sleep 35
check "OLU->urfd link survives 40 s of keepalives" "curl -s 127.0.0.1:18081/api/v1/systems | grep -q '\"UP\":{[^}]*\"state\":\"linked\"' && ! grep -q 'N0OLU.*keepalive timeout' $OUT/urfd.log"

# 4: an unconfigured module is refused.
"$radio" 127.0.0.1:17200 K1ABC Q 2 > "$OUT/s4-nack.jsonl"
check "OLU reflector NACKs unknown module" "grep -q nack $OUT/s4-nack.jsonl"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
