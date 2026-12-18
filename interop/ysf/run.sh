#!/usr/bin/env bash
# YSF interop between OLU and locally built YSFGateway and YSFParrot, entirely on 127.0.0.1.
#   YSFCLIENTS=/path/to/YSFClients [OUT=dir] interop/ysf/run.sh
# YSFCLIENTS must contain built YSFGateway/YSFGateway and YSFParrot/YSFParrot. YSFGateway needs
# libmosquitto at build time; it tries an MQTT broker on 127.0.0.1 and runs without one.
# Nothing connects off the machine (FCS, which would look up public servers, is disabled).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${YSFCLIENTS:?set YSFCLIENTS to the YSFClients build directory}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-ysf --example ysf_station || exit 1
olud=$root/target/release/olud
st=$root/target/release/examples/ysf_station

run=$OUT/run
mkdir -p "$run"
cp "$here/YSFHosts.json" "$run/"
: > "$run/FCSRooms.txt"
sed "s|@RUN@|$run|g" "$here/YSFGateway.ini" > "$run/YSFGateway.ini"

RUST_LOG=info "$olud" run --config "$here/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
"$YSFCLIENTS/YSFParrot/YSFParrot" 42012 > "$OUT/parrot.log" 2>&1 &
P=$!
# The modem stand-in must be listening before the gateway starts.
"$st" modem 127.0.0.1:42301 127.0.0.1:42300 40 send:N0MDM:20 > "$OUT/modem.jsonl" &
M=$!
(cd "$run" && exec "$YSFCLIENTS/YSFGateway/YSFGateway" YSFGateway.ini) > "$OUT/ysfgateway.log" 2>&1 &
G=$!
trap 'kill $O $P $M $G 2>/dev/null; wait 2>/dev/null' EXIT
sleep 1

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
api() { curl -s 127.0.0.1:18082/api/v1/systems; }

# 1: YSFGateway links to OLU (startup reflector), and an OLU-side gateway station listens.
"$st" gw 127.0.0.1:42110 G0LIS 30 > "$OUT/s1-listener.jsonl" &
L=$!
sleep 3
check "YSFGateway linked to OLU reflector" "api | grep -q '\"callsign\":\"N0GW\"'"
check "OLU answers status requests (42-byte YSFS)" "$st status 127.0.0.1:42110 | grep -q '\"len\":42,\"id\":[0-9]*,\"name\":\"OLU GW TEST\"'"
# The modem sends 20 frames from N0MDM at t=2 s; they travel modem -> YSFGateway -> OLU -> G0LIS.
sleep 3
check "modem->YSFGateway->OLU: 20 frames from N0MDM heard on OLU" "[ \$(grep -c '\"src\":\"N0MDM\"' $OUT/s1-listener.jsonl) -ge 20 ]"
check "frames arrive with valid FICH, header first, terminator last" "grep '\"src\":\"N0MDM\"' $OUT/s1-listener.jsonl | sed -n '1p' | grep -q '\"fich_ok\":true,\"fi\":0' && grep '\"src\":\"N0MDM\"' $OUT/s1-listener.jsonl | tail -1 | grep -q '\"eot\":true,\"fich_ok\":true,\"fi\":2'"
check "payload order intact" "[ \"\$(grep '\"src\":\"N0MDM\"' $OUT/s1-listener.jsonl | grep -o '\"marker\":[0-9]*' | cut -d: -f2 | tr '\n' ' ')\" = \"\$(seq -s ' ' 0 19) \" ]"

# 2: an OLU-side station talks; YSFGateway delivers to the modem.
"$st" gw 127.0.0.1:42110 G0TLK 6 send:W1AW:15 > "$OUT/s2-talker.jsonl"
sleep 1
check "OLU->YSFGateway->modem: 15 frames from W1AW" "[ \$(grep -c '\"src\":\"W1AW\"' $OUT/modem.jsonl) -ge 15 ]"
check "frames to the modem keep FICH and end flag" "grep '\"src\":\"W1AW\"' $OUT/modem.jsonl | tail -1 | grep -q '\"eot\":true,\"fich_ok\":true,\"fi\":2'"
wait $L

# 3: OLU client YUP links to YSFParrot; a station on YREF talks, the parrot plays it back through
# YUP and the ysf_bridge to YREF.
check "OLU client linked to YSFParrot" "api | grep -q '\"YUP\":{[^}]*\"state\":\"linked (PARROT)\"'"
"$st" gw 127.0.0.1:42100 G0PAR 12 send:K1ABC:10 > "$OUT/s3-parrot.jsonl"
check "station->OLU->YSFParrot->OLU->station: 10 echoed frames" "[ \$(grep -c '\"src\":\"K1ABC\"' $OUT/s3-parrot.jsonl) -ge 10 ]"
check "echo carries valid FICH and end flag" "grep '\"src\":\"K1ABC\"' $OUT/s3-parrot.jsonl | tail -1 | grep -q '\"eot\":true,\"fich_ok\":true'"

wait $M
echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
