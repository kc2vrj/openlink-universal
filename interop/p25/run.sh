#!/usr/bin/env bash
# P25 interop between OLU, P25Gateway and P25Parrot, entirely on 127.0.0.1.
#   P25CLIENTS=/path/to/P25Clients [OUT=dir] interop/nxdn/run.sh
# P25CLIENTS is a built checkout (P25Gateway/P25Gateway, P25Parrot/P25Parrot).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${P25CLIENTS:?set P25CLIENTS to a built P25Clients checkout}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-p25 --example p25_station || exit 1
olud=$root/target/release/olud
st=$root/target/release/examples/p25_station

run=$OUT/gw-run
mkdir -p "$run"
: > "$run/DMRIds.dat"
: > "$run/none.txt"
sed "s|@RUN@|$run|g; s|@HERE@|$here|g" "$here/P25Gateway.ini" > "$run/P25Gateway.ini"

"$P25CLIENTS/P25Parrot/P25Parrot" 42011 > "$OUT/parrot.log" 2>&1 &
P=$!
RUST_LOG=info "$olud" run --config "$here/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
sleep 1
(cd "$run" && "$P25CLIENTS/P25Gateway/P25Gateway" "$run/P25Gateway.ini" > "$OUT/gateway.log" 2>&1) &
G=$!
trap 'kill $P $O $G 2>/dev/null; pkill -f "P25Gateway $run" 2>/dev/null; wait 2>/dev/null' EXIT
sleep 6

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
api() { curl -s 127.0.0.1:18085/api/v1/systems; }
# The first call in capture $1, from its first LDU1 record to its end record: prints the IMBE
# markers, then "dst=<0x65 TG> src=<0x66 ID> end=<0|1>".
first_call() {
  awk '
    /"kind":"62"/ { on = 1 }
    !on { next }
    /"kind":"80"/ { end = 1; exit }
    { m = $0; sub(/.*"marker":/, "", m); sub(/}.*/, "", m); printf "%s ", m }
    /"dst":/ && !dst { dst = $0; sub(/.*"dst":/, "", dst); sub(/,.*/, "", dst) }
    /"src":/ && !src { src = $0; sub(/.*"src":/, "", src); sub(/,.*/, "", src) }
    END { printf "dst=%s src=%s end=%d", dst, src, end }
  ' "$1"
}
EXP="$(seq -s ' ' 0 35) "
# P25Parrot echoes each bridged call about 2 s after it ends; let it finish between scenarios.
drain() { sleep 6; }

check "P25Gateway linked to OLU reflector" "api | grep -q '\"callsign\":\"N0GW\"'"
check "OLU client linked to P25Parrot" "api | grep -q '\"P25U\":{[^}]*\"state\":\"linked (TG 10)\"'"

# P25Gateway picks its current TG from the first RF call's 0x65 record and drops that call's
# earlier records, so a short warm-up call selects TG 10200 first.
"$st" rpt 32110 127.0.0.1:42120 3 send:3100:10200:1 > "$OUT/s0-warmup.jsonl"
drain

# 1: repeater -> P25Gateway -> OLU reflector -> station on the reflector.
"$st" net 127.0.0.1:41000 N0LIS 5 > "$OUT/s1-listener.jsonl" &
L=$!
sleep 0.5
"$st" rpt 32110 127.0.0.1:42120 4 send:3101:10200:2 > "$OUT/s1-rpt.jsonl"
wait $L
check "gateway->OLU: 36 IMBE records in order, TG 10200, source 3101, end record" "[ \"\$(first_call $OUT/s1-listener.jsonl)\" = \"${EXP}dst=10200 src=3101 end=1\" ]"
drain

# 2: station on the OLU reflector -> P25Gateway -> repeater.
"$st" rpt 32110 127.0.0.1:42120 5 > "$OUT/s2-rpt.jsonl" &
L=$!
sleep 0.5
"$st" net 127.0.0.1:41000 N0TLK 4 send:3202:10200:2 > "$OUT/s2-talker.jsonl"
wait $L
check "OLU->gateway: 36 IMBE records in order, TG 10200, source 3202, end record" "[ \"\$(first_call $OUT/s2-rpt.jsonl)\" = \"${EXP}dst=10200 src=3202 end=1\" ]"
drain

# 3: station on the OLU reflector -> bridge -> OLU client (TG 10) -> P25Parrot, echoed back and
# re-addressed to the reflector's TG.
"$st" net 127.0.0.1:41000 N0ECH 8 send:3303:10200:2 > "$OUT/s3-echo.jsonl"
check "parrot echo via OLU client: 36 IMBE records in order, re-addressed to TG 10200, end record" "[ \"\$(first_call $OUT/s3-echo.jsonl)\" = \"${EXP}dst=10200 src=3303 end=1\" ]"

drain

# 4: an encrypted call (algorithm ID 0x84) from the repeater through P25Gateway: OLU holds each
# call until its first algorithm ID, so the listener gets no record of it at all.
"$st" net 127.0.0.1:41000 N0LIS 5 > "$OUT/s4-listener.jsonl" &
L=$!
sleep 0.5
"$st" rpt 32110 127.0.0.1:42120 4 send:3404:10200:2:aes > "$OUT/s4-rpt.jsonl"
wait $L
check "encrypted call blocked: no record of it passes, event logged" "[ \$(grep -c '\"event\":\"rec\"' $OUT/s4-listener.jsonl) -eq 0 ] && grep -q 'CallBlocked.*encrypted' $OUT/olud.log"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
