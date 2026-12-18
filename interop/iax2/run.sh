#!/usr/bin/env bash
# IAX2 interop test: OLU against Asterisk's chan_iax2 and an AllStarLink app_rpt node.
# Loopback only; chan_iax2 binds 127.0.0.1 and no module that reaches outside services is loaded.
#
#   AST=/path/to/asterisk/install OUT=/tmp/iax2-run interop/iax2/run.sh
#
# AST is an Asterisk prefix built with app_rpt (sbin/asterisk, lib/asterisk/modules).
# Stations: S1 is node 1999's radio (USRP straight to Asterisk); S2-S4 sit on OLU.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
: "${AST:?set AST to the Asterisk install prefix}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"/{etc,var/lib,var/spool,run,log}
for f in "$HERE"/asterisk/*.conf; do
  sed "s|@RUN@|$OUT|g; s|@AST@|$AST|g" "$f" > "$OUT/etc/$(basename "$f")"
done
cargo build -q --manifest-path "$ROOT/Cargo.toml" -p olud -p olu-usrp --example usrp_station
T="$ROOT/target/debug"
STATION="$T/examples/usrp_station"
CLI() { "$AST/sbin/asterisk" -C "$OUT/etc/asterisk.conf" -rx "$1"; }
pids=()
olud_pid=
cleanup() { for p in "${pids[@]}" $olud_pid; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
"$AST/sbin/asterisk" -C "$OUT/etc/asterisk.conf" -f > "$OUT/asterisk.log" 2>&1 & pids+=($!)
sleep 8

start_olud() { RUST_LOG=info "$T/olud" run --config "$HERE/$1" > "$OUT/olud-$1.log" 2>&1 & olud_pid=$!; }
stop_olud() { kill "$olud_pid"; wait "$olud_pid" 2>/dev/null || true; olud_pid=; }
calls() { curl -s 127.0.0.1:18087/api/v1/systems 2>/dev/null | python3 2>/dev/null -c "import json,sys; d=json.load(sys.stdin)[sys.argv[1]]; print(' '.join(c['remote']+':'+c['state'] for c in (d.get('clients') or [])))" "$1"; }
wait_for() { for _ in $(seq 1 "$3"); do [[ "$(calls "$1")" == *"$2"* ]] && return 0; sleep 1; done; return 1; }
retry() { local n=$1; shift; for _ in $(seq 1 "$n"); do eval "$*" && return 0; sleep 1; done; return 1; }
field() { python3 -c "import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])" "$1" "$2"; }
# talk FROM_PORT TO_PEER LISTEN_PORT PEER NAME: station at (FROM) sends 150 tone frames, the
# station at (LISTEN) records.
talk() {
  "$STATION" "$3" "$4" 12 > "$OUT/$5.rx.json" & local rx=$!
  "$STATION" "$1" "$2" 12 tone:150 > "$OUT/$5.tx.json"
  wait $rx
  echo "$5: $(cat "$OUT/$5.rx.json")"
}

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }

echo "--- OLU dials: node 1998 links to app_rpt node 1999; plain call to Echo()"
start_olud olu-dial.toml
sleep 2
# Asterisk tried to register before OLU was up and would wait 50 s to try again: reload instead.
CLI 'iax2 reload' > /dev/null
check "OLU node 1998 links to app_rpt node 1999" "wait_for ASL 1999:up 20"
check "IAX2 registration: Asterisk registers with OLU (astreg, MD5, call token)" "retry 10 \"CLI 'iax2 show registry' | grep astreg | grep -q Registered\""
check "IAX2 registration: OLU registers with Asterisk (dynamic peer olureg at 127.0.0.1:4571)" "retry 10 \"CLI 'iax2 show peers' | grep '^olureg' | grep -q 4571\""
check "app_rpt lists node 1998 as an inbound, established link" "retry 5 \"CLI 'rpt lstats 1999' | grep -q '^1998 .*IN .*ESTABLISHED'\""
talk 32302 127.0.0.1:34302 32301 127.0.0.1:34301 olu-to-node
check "OLU -> app_rpt: S2's tone keys node 1999 (>=140/150 tone frames at S1)" "[ \$(field $OUT/olu-to-node.rx.json tone_frames) -ge 140 ]"
check "OLU -> app_rpt: node 1999 unkeys after S2 stops" "[ \$(field $OUT/olu-to-node.rx.json rx_unkey) -ge 1 ]"
talk 32301 127.0.0.1:34301 32302 127.0.0.1:34302 node-to-olu
check "app_rpt -> OLU: S1's tone on node 1999 reaches S2 through OLU (>=140/150)" "[ \$(field $OUT/node-to-olu.rx.json tone_frames) -ge 140 ]"
check "app_rpt -> OLU: OLU ends the transmission when node 1999 stops" "[ \$(field $OUT/node-to-olu.rx.json rx_unkey) -ge 1 ]"
check "virtual node: OLU's node 1997, on the same system and port, also links to 1999" "retry 10 \"CLI 'rpt lstats 1999' | grep -q '^1997 .*IN .*ESTABLISHED'\""
talk 32301 127.0.0.1:34301 32305 127.0.0.1:34305 node-to-vnode
check "virtual node: S1's tone on node 1999 reaches S5 through node 1997 (>=140/150)" "[ \$(field $OUT/node-to-vnode.rx.json tone_frames) -ge 140 ]"
talk 32305 127.0.0.1:34305 32301 127.0.0.1:34301 vnode-to-node
check "virtual node: S5's tone through node 1997 keys node 1999 (>=140/150 at S1)" "[ \$(field $OUT/vnode-to-node.rx.json tone_frames) -ge 140 ]"
"$STATION" 32302 127.0.0.1:34302 3 dtmf:*99 > /dev/null
check "DTMF, AllStar: S2's *99 goes to node 1999 as link DTMF; app_rpt runs its function 99" "retry 5 '[ -f $OUT/dtmf-from-olu ]'"
"$STATION" 32302 127.0.0.1:34302 6 > "$OUT/dtmf-from-node.json" & st=$!
sleep 1
CLI 'rpt fun 1999 *41998' > /dev/null
sleep 2
CLI 'rpt fun 1999 45' > /dev/null
wait $st; CLI 'rpt fun 1999 #' > /dev/null
echo "dtmf-from-node: $(cat "$OUT/dtmf-from-node.json")"
check "DTMF, AllStar: in command mode for 1998, node 1999's digits 45 reach S2 through OLU" "[ \"\$(field $OUT/dtmf-from-node.json rx_dtmf)\" = 45 ]"
check "plain IAX2: OLU's MD5-authenticated call to Echo(), placed to Asterisk's registered address, is up" "wait_for PLAIN 600:up 15"
talk 32304 127.0.0.1:34304 32303 127.0.0.1:34303 echo
check "plain IAX2: S4's tone goes to Asterisk Echo() and comes back to S3 (>=140/150)" "[ \$(field $OUT/echo.rx.json tone_frames) -ge 140 ]"
"$STATION" 32303 127.0.0.1:34303 4 > "$OUT/dtmf-echo.json" & st=$!
"$STATION" 32304 127.0.0.1:34304 3 dtmf:123# > /dev/null
wait $st; echo "dtmf-echo: $(cat "$OUT/dtmf-echo.json")"
check "DTMF, plain IAX2: S4's digits 123# go to Echo() as DTMF frames and come back to S3" "[ \"\$(field $OUT/dtmf-echo.json rx_dtmf)\" = '123#' ]"
"$STATION" 32303 127.0.0.1:34303 8 > "$OUT/milliwatt.json" & mw=$!
sleep 1
CLI 'channel originate IAX2/olureg/700 application Milliwatt' > /dev/null
sleep 5
# Hang up only the Milliwatt call: "all" would also hang up app_rpt's own channels.
mwchan=$(CLI 'core show channels concise' | grep -o '^IAX2/olureg-[0-9]*' | head -1)
CLI "channel request hangup $mwchan" > /dev/null
wait $mw; echo "milliwatt: $(cat "$OUT/milliwatt.json")"
check "plain IAX2: Asterisk calls OLU at its registered address (MD5); its 1004 Hz Milliwatt reaches S3 (>=100 frames)" "[ \$(field $OUT/milliwatt.json tone_frames) -ge 100 ]"
check "plain IAX2: Asterisk's hangup ends that call in OLU" "sleep 2; ! calls PLAIN | grep -q '700:'"
stop_olud
check "OLU hangs up on shutdown; app_rpt drops both links (1998, 1997)" "sleep 3; ! CLI 'rpt lstats 1999' | grep -q '^199[78] '"
check "IAX2 registration: OLU releases its registration on shutdown" "! CLI 'iax2 show peers' | grep '^olureg' | grep -q 4571"

echo "--- app_rpt dials: node 1999 links to OLU node 1998"
start_olud olu-accept.toml
sleep 3
CLI 'rpt cmd 1999 ilink 3 1998' > /dev/null
check "app_rpt node 1999 links to OLU node 1998" "wait_for ASL 1999:up 15"
check "app_rpt shows the link as outbound and established" "retry 5 \"CLI 'rpt lstats 1999' | grep -q '^1998 .*OUT .*ESTABLISHED'\""
talk 32302 127.0.0.1:34302 32301 127.0.0.1:34301 in-olu-to-node
check "inbound link: S2 -> S1 (>=140/150)" "[ \$(field $OUT/in-olu-to-node.rx.json tone_frames) -ge 140 ]"
talk 32301 127.0.0.1:34301 32302 127.0.0.1:34302 in-node-to-olu
check "inbound link: S1 -> S2 (>=140/150)" "[ \$(field $OUT/in-node-to-olu.rx.json tone_frames) -ge 140 ]"
CLI 'rpt cmd 1999 ilink 1 1998' > /dev/null
check "app_rpt disconnects; OLU drops the call" "sleep 3; [ -z \"\$(calls ASL)\" ]"
stop_olud

echo "--- codecs: GSM from OLU, transcoded by Asterisk to µ-law and back into OLU"
start_olud olu-codec.toml
check "GSM: OLU's GSM-only call is answered and Asterisk bridges it back to OLU in µ-law" "wait_for ULAW 101:up 30"
check "GSM: Asterisk reports the OLU call's format as gsm" "retry 5 \"CLI 'iax2 show channels' | grep olugsm | grep -q -i gsm\""
talk 32302 127.0.0.1:34302 32303 127.0.0.1:34303 gsm-out
check "GSM: S2's tone, GSM-encoded by OLU and decoded by Asterisk, reaches S3 (>=140/150)" "[ \$(field $OUT/gsm-out.rx.json tone_frames) -ge 140 ]"
talk 32303 127.0.0.1:34303 32302 127.0.0.1:34302 gsm-in
check "GSM: S3's tone, GSM-encoded by Asterisk and decoded by OLU, reaches S2 (>=140/150)" "[ \$(field $OUT/gsm-in.rx.json tone_frames) -ge 140 ]"
stop_olud
echo "$pass passed, $fail failed (logs in $OUT)"
[ "$fail" -eq 0 ]
