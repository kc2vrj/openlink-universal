#!/usr/bin/env bash
# USRP interop test: OLU against an AllStarLink app_rpt node (chan_usrp) in parrot mode.
# Loopback only; the Asterisk modules that reach outside services are not loaded.
#
#   AST=/path/to/asterisk/install OUT=/tmp/usrp-run interop/usrp/run.sh
#
# AST is an Asterisk prefix (sbin/asterisk, lib/asterisk/modules) built with app_rpt.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
: "${AST:?set AST to the Asterisk install prefix}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"/{etc,var/lib,var/spool,run,log}
for f in "$HERE"/asterisk/*.conf; do
  sed "s|@RUN@|$OUT|g; s|@AST@|$AST|g; s|@OLU_PORT@|34201|g; s|@AST_PORT@|32201|g" "$f" > "$OUT/etc/$(basename "$f")"
done
cargo build -q --manifest-path "$ROOT/Cargo.toml" -p olud -p olu-usrp --example usrp_station
T="$ROOT/target/debug"
pids=()
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
"$AST/sbin/asterisk" -C "$OUT/etc/asterisk.conf" -f > "$OUT/asterisk.log" 2>&1 & pids+=($!)
RUST_LOG=info "$T/olud" run --config "$HERE/olu.toml" > "$OUT/olud.log" 2>&1 & pids+=($!)
sleep 8

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
field() { python3 -c "import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])" "$1" "$2"; }

for n in 1 2; do
  "$T/examples/usrp_station" 32202 127.0.0.1:34202 14 tone:150 > "$OUT/call$n.json"
  cat "$OUT/call$n.json"
  check "call $n: parrot audio comes back through OLU (>=140 of 150 frames are the 1 kHz tone)" "[ $(field "$OUT/call$n.json" tone_frames) -ge 140 ]"
  check "call $n: app_rpt unkey arrives as an unkey" "[ $(field "$OUT/call$n.json" rx_unkey) -ge 1 ]"
done
check "OLU logged the LOCAL->AST call and the AST->LOCAL reply" \
  "[ \$(grep -c 'call end protocol=\"analog\" system=LOCAL' <(sed 's/\x1b\[[0-9;]*m//g' $OUT/olud.log)) -eq 2 ] && [ \$(grep -c 'call end protocol=\"analog\" system=AST' <(sed 's/\x1b\[[0-9;]*m//g' $OUT/olud.log)) -eq 2 ]"
check "chan_usrp shows the channel to OLU" "'$AST/sbin/asterisk' -C '$OUT/etc/asterisk.conf' -rx 'usrp show channels' | grep -q 34201"
echo "$pass passed, $fail failed (logs in $OUT)"
[ "$fail" -eq 0 ]
