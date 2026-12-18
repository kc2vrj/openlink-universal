#!/usr/bin/env bash
# NXDN interop between OLU, NXDNGateway and NXDNParrot, entirely on 127.0.0.1.
#   NXDNCLIENTS=/path/to/NXDNClients [OUT=dir] interop/nxdn/run.sh
# NXDNCLIENTS is a built checkout (NXDNGateway/NXDNGateway, NXDNParrot/NXDNParrot).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${NXDNCLIENTS:?set NXDNCLIENTS to a built NXDNClients checkout}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-nxdn --example nxdn_station || exit 1
olud=$root/target/release/olud
st=$root/target/release/examples/nxdn_station

run=$OUT/gw-run
mkdir -p "$run"
: > "$run/NXDN.csv"
: > "$run/none.txt"
sed "s|@RUN@|$run|g; s|@HERE@|$here|g" "$here/NXDNGateway.ini" > "$run/NXDNGateway.ini"

"$NXDNCLIENTS/NXDNParrot/NXDNParrot" 42021 > "$OUT/parrot.log" 2>&1 &
P=$!
RUST_LOG=info "$olud" run --config "$here/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
sleep 1
(cd "$run" && "$NXDNCLIENTS/NXDNGateway/NXDNGateway" "$run/NXDNGateway.ini" > "$OUT/gateway.log" 2>&1) &
G=$!
trap 'kill $P $O $G 2>/dev/null; pkill -f "NXDNGateway $run" 2>/dev/null; wait 2>/dev/null' EXIT
sleep 6

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
api() { curl -s 127.0.0.1:18084/api/v1/systems; }
# Voice markers of the first call from source $2 in capture $1 (header to trailer).
voice_markers() {
  awk -v src="$2" '
    match($0, /"kind":"[a-z]*"/) { kind = substr($0, RSTART + 8, RLENGTH - 9) }
    { s = $0; sub(/.*"src":/, "", s); sub(/,.*/, "", s); m = $0; sub(/.*"marker":/, "", m); sub(/}.*/, "", m) }
    kind == "header" && s == src && !on { on = 1; next }
    on && kind == "voice" { printf "%s ", m }
    on && kind == "trailer" && s == src { exit }
  ' "$1"
}
# NXDNParrot echoes each bridged call about 2 s after it ends; let it finish between scenarios.
drain() { sleep 6; }
EXP="$(seq -s ' ' 0 19) "

check "NXDNGateway linked to OLU reflector TG 10200" "api | grep -q '\"callsign\":\"N0GW\"'"
check "OLU client linked to NXDNParrot" "api | grep -q '\"NXU\":{[^}]*\"state\":\"linked (TG 10)\"'"

# 1: repeater -> NXDNGateway -> OLU reflector -> station on the reflector.
"$st" net 127.0.0.1:41400 N0LIS 10200 6 > "$OUT/s1-listener.jsonl" &
L=$!
sleep 0.5
"$st" icom 14021 127.0.0.1:14020 5 send:3101:10200:20 > "$OUT/s1-icom.jsonl"
wait $L
check "gateway->OLU: header from 3101 to TG 10200 with start flag" "grep -q '\"kind\":\"header\",\"src\":3101,\"dst\":10200,\"flags\":5' $OUT/s1-listener.jsonl"
check "gateway->OLU: 20 voice frames in order" "[ \"\$(voice_markers $OUT/s1-listener.jsonl 3101)\" = \"$EXP\" ]"
check "gateway->OLU: trailer with end flag" "grep -q '\"kind\":\"trailer\",\"src\":3101,\"dst\":10200,\"flags\":9' $OUT/s1-listener.jsonl"

drain

# 2: station on the OLU reflector -> NXDNGateway -> repeater.
"$st" icom 14021 127.0.0.1:14020 6 > "$OUT/s2-icom.jsonl" &
L=$!
sleep 0.5
"$st" net 127.0.0.1:41400 N0TLK 10200 5 send:3202:20 > "$OUT/s2-talker.jsonl"
wait $L
check "OLU->gateway: header, 20 voice frames in order, trailer reach the repeater" "grep -q '\"kind\":\"header\",\"src\":3202,\"dst\":10200' $OUT/s2-icom.jsonl && [ \"\$(voice_markers $OUT/s2-icom.jsonl 3202)\" = \"$EXP\" ] && grep -q '\"kind\":\"trailer\",\"src\":3202' $OUT/s2-icom.jsonl"

drain

# 3: station on the OLU reflector -> bridge -> OLU client -> NXDNParrot, echoed back.
"$st" net 127.0.0.1:41400 N0ECH 10200 9 send:3303:20 > "$OUT/s3-echo.jsonl"
check "parrot echo via OLU client: header re-addressed to TG 10200, 20 voice frames in order, trailer" "grep -q '\"kind\":\"header\",\"src\":3303,\"dst\":10200' $OUT/s3-echo.jsonl && [ \"\$(voice_markers $OUT/s3-echo.jsonl 3303)\" = \"$EXP\" ] && grep -q '\"kind\":\"trailer\",\"src\":3303,\"dst\":10200,\"flags\":9' $OUT/s3-echo.jsonl"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
