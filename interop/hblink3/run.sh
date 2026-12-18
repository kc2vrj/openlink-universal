#!/bin/bash
# OLU <-> HBLink3 interop on 127.0.0.1 only (ports 62100-62400, 18080).
#   HBLINK_DIR  HBLink3 checkout (run from a copy; HBLink-org/hblink3 @ 1db27305c290 tested)
#   PYTHON      python with HBLink3 requirements installed
# Usage: cargo build -p olud && cargo build -p olu-dmr --example fake_repeater
#        HBLINK_DIR=... PYTHON=... interop/hblink3/run.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
OUT="${OUT:-$(mktemp -d)}"
FR="$ROOT/target/debug/examples/fake_repeater"
mkdir -p "$OUT" && cd "$OUT" || exit 1
echo '{}' | tee peer_ids.json subscriber_ids.json talkgroup_ids.json >/dev/null
RUST_LOG=info "$ROOT/target/debug/olud" run --config "$HERE/olu.toml" > olud.log 2>&1 &
OLUD=$!
sleep 1
(cd "$HBLINK_DIR" && exec "$PYTHON" -u bridge.py -c "$HERE/hblink.cfg" -r "$HERE/rules.py") > hblink.log 2>&1 &
HB=$!
trap 'kill $OLUD $HB 2>/dev/null; wait 2>/dev/null' EXIT
sleep 8
curl -s 127.0.0.1:18080/api/v1/systems > systems.json

$FR 127.0.0.1:62200 3120002 hbmaster 7 > r2_s1.log & L=$!; sleep 2
$FR 127.0.0.1:62100 3120001 olumaster 4 send:3120101:3100:2:111111 > r1_s1.log; wait $L; sleep 1

$FR 127.0.0.1:62100 3120001 olumaster 7 > r1_s2.log & L=$!; sleep 2
$FR 127.0.0.1:62200 3120002 hbmaster 4 send:3120202:9:1:222222 > r2_s2.log; wait $L; sleep 1

$FR 127.0.0.1:62200 3120002 hbmaster 7 > r2_s3.log & L=$!; sleep 2
$FR 127.0.0.1:62100 3120001 olumaster 4 send:3120303:4001:2:333333 > r1_s3.log; wait $L; sleep 1

python3 - "$OUT" <<'PY'
import json, sys, os
d = sys.argv[1]
def frames(name, stream):
    out = []
    for l in open(os.path.join(d, name)):
        e = json.loads(l)
        if e.get("event") == "frame" and e["stream"] == stream:
            out.append(e)
    return out
ok = True
def check(label, cond, detail=""):
    global ok
    print(("PASS " if cond else "FAIL ") + label + (f"  [{detail}]" if detail else ""))
    ok &= bool(cond)
sysj = json.load(open(os.path.join(d, "systems.json")))
check("HBLink3 peer logged into OLU master", any(p["peer_id"] == 312000301 and p["state"] == "connected" for p in sysj["M-OLU"]["peers"]))
check("OLU peer logged into HBLink3 master", sysj["UP-OLU"]["state"] == "connected")
def call_ok(label, fr, dst, slot):
    kinds = [f["kind"] for f in fr]
    lcs = {f["lc_dst"] for f in fr if f["lc_dst"] is not None}
    check(label, len(fr) == 20 and kinds[0] == "header" and kinds[-1] == "terminator" and all(f["dst"] == dst and f["slot"] == slot for f in fr) and lcs == {dst},
          f"{len(fr)} frames, lc={sorted(lcs)}")
call_ok("S1 OLU master -> HBLink peer -> HBLink bridge -> HBLink master (TS1 TG9, LC by dmr_utils3)", frames("r2_s1.log", 111111), 9, 1)
call_ok("S2 HBLink master -> HBLink bridge -> HBLink peer -> OLU master (TS2 TG3100)", frames("r1_s2.log", 222222), 3100, 2)
s3 = frames("r2_s3.log", 333333)
call_ok("S3a OLU router rewrite -> OLU peer -> HBLink master repeat (TS1 TG4000)", [f for f in s3 if f["dst"] == 4000], 4000, 1)
call_ok("S3b OLU router rewrite -> OLU OpenBridge (HMAC) -> HBLink bridge -> HBLink master (TS2 TG4003)", [f for f in s3 if f["dst"] == 4003], 4003, 2)
hb = open(os.path.join(d, "hblink.log")).read()
check("HBLink3 logged no OpenBridge HMAC failures", "HMAC failed" not in hb)
check("HBLink3 logged no tracebacks", "Traceback" not in hb)
print("RESULT:", "PASS" if ok else "FAIL", "logs in", d)
sys.exit(0 if ok else 1)
PY
