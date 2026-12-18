#!/usr/bin/env bash
# EchoLink interop test: OLU's EchoLink node against Asterisk's chan_echolink and an app_rpt node.
# Loopback only, in a network namespace of its own that has nothing but loopback: neither side can
# reach the real EchoLink directory servers (both use fakedir.py on 127.0.0.1:5200), and
# chan_echolink's APRS reports go nowhere.
#
#   AST=/path/to/asterisk/install [OUT=/tmp/el-run] interop/echolink/run.sh
#
# AST is an Asterisk prefix built with app_rpt and chan_echolink (sbin/asterisk,
# lib/asterisk/modules). Needs root, or unprivileged user namespaces, for unshare(1).
# OLU is node N0CALL-R (900001) on 127.0.0.1; the far side is N0CALL-L (900002) on 127.0.0.2,
# both on the fixed ports 5198/5199. Stations: S1 is node 1999's radio (USRP straight to
# Asterisk); S2 sits on OLU, bridged with its EchoLink node.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
: "${AST:?set AST to the Asterisk install prefix}"
if [ -z "${OLU_EL_KIT_NETNS:-}" ]; then
  cargo build -q --release --manifest-path "$ROOT/Cargo.toml" -p olud
  cargo build -q --release --manifest-path "$ROOT/Cargo.toml" -p olu-usrp --example usrp_station
  T=$(cd "${CARGO_TARGET_DIR:-$ROOT/target}" && pwd)/release
  OUT=${OUT:-$(mktemp -d)}
  export AST OUT T OLU_EL_KIT_NETNS=1
  if [ "$(id -u)" -eq 0 ]; then exec unshare -n -- "$0" "$@"; else exec unshare -rn -- "$0" "$@"; fi
fi
ip link set lo up
XC="$ROOT/interop/xcode"
STATION="$T/examples/usrp_station"
PEER="python3 $HERE/elpeer.py"
mkdir -p "$OUT"/{etc,var/lib,var/spool,run,log}
for f in "$HERE"/asterisk/*.conf; do
  sed "s|@RUN@|$OUT|g; s|@AST@|$AST|g" "$f" > "$OUT/etc/$(basename "$f")"
done
sed "s|@RUN@|$OUT|g" "$HERE/olu.toml" > "$OUT/olu.toml"
(umask 077; printf 'kit-password' > "$OUT/echolink.pass")
OLU_PASSWORD=kit-admin-password "$T/olud" user add kit --role admin --config "$OUT/olu.toml" > /dev/null
TOKEN=$("$T/olud" user token kit-token --role admin --config "$OUT/olu.toml" 2> /dev/null | head -1)
python3 "$XC/speech.py" "$OUT/speech.pcm" 6 8000

CLI() { "$AST/sbin/asterisk" -C "$OUT/etc/asterisk.conf" -rx "$1"; }
pids=()
ast_pid=
olud_pid=
cleanup() { for p in "${pids[@]}" $ast_pid $olud_pid; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT

# The directory: OLU, the far side, the capture peer (127.0.0.3). Not the stranger (127.0.0.4).
python3 "$HERE/fakedir.py" 127.0.0.1 5200 "$OUT/fakedir.log" \
  N0CALL-R,900001,127.0.0.1 N0CALL-L,900002,127.0.0.2 N0CALL,900003,127.0.0.3 & pids+=($!)
sleep 1
"$AST/sbin/asterisk" -C "$OUT/etc/asterisk.conf" -f > "$OUT/asterisk.log" 2>&1 & ast_pid=$!
RUST_LOG=info "$T/olud" run --config "$OUT/olu.toml" > "$OUT/olud.log" 2>&1 & olud_pid=$!

api() { curl -s -H "Authorization: Bearer $TOKEN" "127.0.0.1:18087$1" "${@:2}"; }
el() { api /api/v1/systems | python3 -c "import json,sys; print(json.dumps(json.load(sys.stdin)['ECHOLINK'].get('echolink') or {}))" 2>/dev/null; }
# OLU's stations as CALL:in or CALL:out.
stations() { el | python3 -c "import json,sys; d=json.load(sys.stdin); print(' '.join(s['callsign']+(':in' if s['inbound'] else ':out') for s in d.get('stations') or []))" 2>/dev/null; }
logged_in() { el | python3 -c "import json,sys; l=json.load(sys.stdin)['login']; sys.exit(not (l['logged_in'] and l['entries']==3 and l['own_node']==900001))" 2>/dev/null; }
wait_for() { for _ in $(seq 1 "$2"); do [[ " $(stations) " == *" $1 "* ]] && return 0; sleep 1; done; return 1; }
now() { date +%s.%N; }
# Seconds (fractional) from START to now.
since() { awk -v a="$1" -v b="$(now)" 'BEGIN { printf "%.2f", b - a }'; }
between() { awk -v x="$1" -v lo="$2" -v hi="$3" 'BEGIN { exit !(x >= lo && x <= hi) }'; }
# gone_after START CALL LIMIT: polls until CALL is no longer listed, then prints the seconds since
# START; prints "never" if it is still listed LIMIT seconds after START.
gone_after() {
  while [[ " $(stations) " == *" $2:"* ]]; do
    between "$(since "$1")" 0 "$3" || { echo never; return; }
    sleep 0.1
  done
  since "$1"
}
retry() { local n=$1; shift; for _ in $(seq 1 "$n"); do eval "$*" && return 0; sleep 1; done; return 1; }
field() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2]))" "$1" "$2"; }
corr_ok() { python3 -c "import json,sys; sys.exit(not json.loads(sys.argv[1]).get('envelope_corr', 0) >= 0.8)" "$1"; }
# speak FROM_PORT FROM_PEER LISTEN_PORT LISTEN_PEER NAME: the station at FROM plays the speech,
# the one at LISTEN records it; prints compare.py's verdict.
speak() {
  "$STATION" "$3" "$4" 12 rec:"$OUT/$5.pcm" > "$OUT/$5.rx.json" & local rx=$!
  "$STATION" "$1" "$2" 10 play:"$OUT/speech.pcm" > "$OUT/$5.tx.json"
  wait $rx
  python3 "$XC/compare.py" "$OUT/speech.pcm" "$OUT/$5.pcm"
}

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }

echo "--- both sides log in to fakedir.py and load its list"
retry 30 logged_in || echo "OLU not logged in: $(el)"
retry 30 "CLI 'echolink dbdump' | grep -q N0CALL-R" || echo "the far side has no directory"

echo "--- (1) the far side connects to OLU"
$PEER cmd 127.0.0.2 "o.conip 127.0.0.1" > /dev/null
check "1. far side connects to OLU (o.conip 127.0.0.1); OLU lists N0CALL-L inbound, app_rpt links node 3900001" \
  "wait_for N0CALL-L:in 10 && retry 10 \"CLI 'rpt lstats 1999' | grep -q '^3900001 '\""

echo "--- (3, 4) speech both ways over that connection"
q=$(speak 32302 127.0.0.1:34302 32301 127.0.0.1:34301 olu-to-far); echo "OLU -> far side: $q"
check "3. speech from OLU's bridge (S2) reaches the far side's node (S1), correlation >= 0.8" "corr_ok '$q'"
q=$(speak 32301 127.0.0.1:34301 32302 127.0.0.1:34302 far-to-olu); echo "far side -> OLU: $q"
check "4. speech from the far side's node (S1) reaches OLU's bridge (S2), correlation >= 0.8" "corr_ok '$q'"

echo "--- (5) the far side disconnects"
# It must be listed when the disconnect is sent, or the drop proves nothing.
[[ " $(stations) " == *" N0CALL-L:in "* ]] && listed=yes || listed=no
t0=$(now)
$PEER cmd 127.0.0.2 "o.dconip 127.0.0.1" > /dev/null
after=$(gone_after "$t0" N0CALL-L 2.0)
echo "listed before: $listed; dropped after: $after s"
check "5. far side's disconnect (BYE) drops it from OLU within 2 s (listed before, gone <= 2.0 s after the command)" \
  "[ $listed = yes ] && [ '$after' != never ] && between '$after' 0 2.0"

echo "--- (2) OLU connects to the far side"
sleep 2
api /api/v1/echolink/ECHOLINK/connect -X POST -H 'content-type: application/json' -d '{"target":"900002"}' > "$OUT/connect.json"
echo "connect: $(cat "$OUT/connect.json")"
check "2. OLU connects to the far side (POST connect 900002); OLU lists N0CALL-L outbound, app_rpt links it" \
  "wait_for N0CALL-L:out 20 && retry 10 \"CLI 'rpt lstats 1999' | grep -q '^3900001 '\""

echo "--- fixtures: the far side's connect (SDES) and goodbye (BYE), as sent to the peer at 127.0.0.3"
cap=$($PEER capture 127.0.0.3 N0CALL 127.0.0.2 "$OUT"); echo "capture: $cap"
# The connect packet's tool item (6) names the far side's software: rewrite the word before its
# node number to the same-length neutral "Station", so lengths and padding stay as captured.
python3 - "$OUT/far-sdes.bin" <<'PY'
import sys
p = sys.argv[1]
try:
    b = bytearray(open(p, "rb").read())
except FileNotFoundError:
    sys.exit()
i = 16
while i + 1 < len(b) and b[i]:
    if b[i] == 6:
        text = b[i + 2 : i + 2 + b[i + 1]]
        word = text.split(b" ")[0]
        text[: len(word)] = b"Station"[: len(word)].ljust(len(word), b"-")
        b[i + 2 : i + 2 + len(text)] = text
        break
    i += 2 + b[i + 1]
open(p, "wb").write(b)
PY

echo "--- (7) a caller not in the directory"
r=$($PEER refused 127.0.0.4 N0STRAY 127.0.0.1 40); echo "stranger: $r"
check "7. a caller not in fakedir.py's list (N0STRAY at 127.0.0.4) is refused with BYE" \
  "[ \"\$(field '$r' bye)\" = True ] && [ \"\$(field '$r' sdes)\" = False ] && [[ \" \$(stations) \" != *N0STRAY* ]]"

echo "--- (6) the far side dies"
# Listed when the far side dies; only log lines written after the kill count.
[[ " $(stations) " == *" N0CALL-L:out "* ]] && listed=yes || listed=no
log_at=$(stat -c %s "$OUT/olud.log")
t0=$(now)
kill -9 "$ast_pid"; wait "$ast_pid" 2>/dev/null || true; ast_pid=
after=$(gone_after "$t0" N0CALL-L 40)
echo "listed before: $listed; dropped after: $after s"
timed_out() { tail -c +$((log_at + 1)) "$OUT/olud.log" | grep 'EchoLink station disconnected' | grep 'N0CALL-L' | grep -q 'heartbeat timeout'; }
check "6. killing the far side drops it after the heartbeat timeout (rtcp_timeout 2: 10-20 s after the kill, 9.5-21 s allowed; logged as a heartbeat timeout after the kill)" \
  "[ $listed = yes ] && [ '$after' != never ] && between '$after' 9.5 21 && timed_out"

echo "$pass passed, $fail failed (logs in $OUT)"
[ "$fail" -eq 0 ]
