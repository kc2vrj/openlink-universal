#!/usr/bin/env bash
# OLU's DVSI provider against the DVSI chip emulator (dvsi_emu.py, vocoding with tcd), on a
# pseudo-terminal (as a ThumbDV or DV3000 appears) and on UDP (as an AMBEserver). Loopback only.
#   TCD_LIB=/path/libolu_tcd.so [OUT=dir] interop/dvsi/run.sh
# This checks the driver (packets, serial framing, parity switch-off, channel setup and routing,
# recovery after the device goes away) and that frames and samples come back unchanged. It does
# not check a real DVSI chip: none has been available.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${TCD_LIB:?set TCD_LIB to libolu_tcd.so}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olu-codec --example dvsi_check || exit 1
cargo build -q --release -p olud || exit 1
check_bin=$root/target/release/examples/dvsi_check
olud=$root/target/release/olud
python3 "$root/interop/xcode/speech.py" "$OUT/speech.pcm" 6 2000

pass=0 fail=0
check() {
    if eval "$2"; then echo "PASS $1"; pass=$((pass + 1)); else echo "FAIL $1"; fail=$((fail + 1)); fi
}
pids=()
trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null' EXIT
start_emu() {  # NAME ARGS...
    local name=$1; shift
    python3 "$here/dvsi_emu.py" --tcd "$TCD_LIB" --log "$OUT/$name.log" "$@" > "$OUT/$name.out" 2>&1 &
    pids+=($!)
    for _ in $(seq 50); do grep -q ready "$OUT/$name.out" && return 0; sleep 0.1; done
    echo "emulator $name did not start"; cat "$OUT/$name.out"; exit 1
}

# 1. A ThumbDV-like AMBE-3000 on a pseudo-terminal, with the time 460800 baud would take.
start_emu tty --pty "$OUT/ttyDVSI" --baud 460800
"$check_bin" "$OUT/speech.pcm" "$TCD_LIB" "serial:$OUT/ttyDVSI:460800" > "$OUT/tty.jsonl" 2> "$OUT/tty.err"
# 2. An AMBEserver with an AMBE-3003: each profile alone, then all three at once.
start_emu udp --udp 127.0.0.1:22460 --channels 3
"$check_bin" "$OUT/speech.pcm" "$TCD_LIB" "udp:127.0.0.1:22460@3" > "$OUT/udp.jsonl" 2> "$OUT/udp.err"

exact() {  # FILE MODE: every run of MODE equal to tcd, no errors
    python3 - "$1" "$2" <<'PY'
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if '"profile"' in l]
rows = [r for r in rows if r["mode"] == sys.argv[2]]
# tcd's D-STAR decoder draws its unvoiced noise from a process-wide random generator, so with
# other channels decoding in the emulator at the same time its samples differ (the speech does
# not: corr 0.931 vs 0.930 decoded alone). Concurrently, D-STAR samples are only counted.
def samples_ok(r):
    if sys.argv[2] == "concurrent" and r["profile"] == "ambe-dstar":
        return True
    return r["samples_equal"] == r["samples"]
ok = len(rows) == 3 and all(r["frames"] > 0 and r["frames_equal"] == r["frames"] and r["samples"] == r["frames"] * 160 and samples_ok(r) and r["errors"] == 0 for r in rows)
for r in rows:
    print("   ", r["profile"], f'{r["frames_equal"]}/{r["frames"]} frames, {r["samples_equal"]}/{r["samples"]} samples, {r["us_median"]} us median, {r["us_p99"]} us p99')
sys.exit(0 if ok else 1)
PY
}
check "serial (pty): device identified" "grep -q '\"product\":\"AMBE3000R\"' $OUT/tty.jsonl"
check "serial (pty): D-STAR AMBE, AMBE+2 and DMR frames and samples equal tcd's" "exact $OUT/tty.jsonl alone"
check "serial (pty): one frame each way within 20 ms at 460800 baud (p99)" "python3 -c \"import json,sys; r=[json.loads(l) for l in open('$OUT/tty.jsonl') if 'us_p99' in l]; sys.exit(0 if r and max(x['us_p99'] for x in r) < 20000 else 1)\""
check "AMBEserver (UDP, 3 channels): device identified" "grep -q '\"product\":\"AMBE3003\"' $OUT/udp.jsonl"
check "AMBEserver: each profile alone equal to tcd" "exact $OUT/udp.jsonl alone"
check "AMBEserver: three profiles at once on their own channels: frames equal to tcd, AMBE+2 samples too" "exact $OUT/udp.jsonl concurrent"

# 3. olud: check identifies the devices; a device that is missing does not stop the daemon, and
#    a cross bridge uses the DVSI provider for AMBE.
cat > "$OUT/olu.toml" <<EOF
version = 1
[api]
enabled = false
[codecs]
tcd_library = "$TCD_LIB"
[[codecs.dvsi]]
name = "thumbdv"
serial = "$OUT/ttyDVSI"
[[codecs.dvsi]]
name = "ambeserver"
server = "127.0.0.1:22460"
channels = 3
EOF
"$olud" check --config "$OUT/olu.toml" > "$OUT/check.out" 2>&1
check "olud check: both devices identified, DVSI listed before tcd" "grep -q 'dvsi device thumbdv: AMBE3000R' $OUT/check.out && grep -q 'dvsi device ambeserver: AMBE3003' $OUT/check.out && [ \$(grep -n 'codec provider thumbdv' $OUT/check.out | cut -d: -f1) -lt \$(grep -n 'codec provider tcd' $OUT/check.out | cut -d: -f1) ]"
sed "s|$OUT/ttyDVSI|$OUT/ttyMISSING|" "$OUT/olu.toml" > "$OUT/missing.toml"
"$olud" check --config "$OUT/missing.toml" > "$OUT/missing.out" 2>&1
check "olud check: a missing device is reported" "grep -q 'dvsi device thumbdv' $OUT/missing.out && ! grep -q 'OK (' $OUT/missing.out"

# 4. The device goes away mid-stream and comes back, frames paced as a live stream (6 s per
#    profile): killed at 2 s, back at 3 s; the driver fails frames at once while it is gone, opens
#    it again after its 5 s back-off, and the last profile runs clean.
python3 - "$OUT" "$check_bin" "$TCD_LIB" "$here/dvsi_emu.py" <<'PY' > "$OUT/recover.jsonl" 2> "$OUT/recover.err"
import os, subprocess, sys, time
out, check_bin, tcd, emu = sys.argv[1:]
emu_cmd = ["python3", emu, "--tcd", tcd, "--udp", "127.0.0.1:22461"]
e = subprocess.Popen(emu_cmd, stdout=subprocess.PIPE, text=True)
e.stdout.readline()
c = subprocess.Popen([check_bin, f"{out}/speech.pcm", tcd, "udp:127.0.0.1:22461"], env=dict(os.environ, DVSI_PACE_MS="20"), stdout=subprocess.PIPE, text=True)
time.sleep(2.0)
e.kill(); e.wait()
time.sleep(1.0)
e = subprocess.Popen(emu_cmd, stdout=subprocess.PIPE, text=True)
o, _ = c.communicate(timeout=120)
e.kill()
print(o, end="")
PY
check "recovery: frames fail while the device is gone, and run clean after it is back" "python3 -c \"
import json,sys
rows=[json.loads(l) for l in open('$OUT/recover.jsonl') if l.startswith('{')]
runs=[r for r in rows if 'profile' in r]
st=rows[-1]
ok=len(runs)==3 and runs[0]['errors']>0 and runs[2]['errors']==0 and runs[2]['frames_equal']==runs[2]['frames'] and st['errors']>0
print('   ', [(r['profile'], r['errors'], r['frames_equal']) for r in runs]); sys.exit(0 if ok else 1)\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
