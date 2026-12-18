#!/usr/bin/env bash
# Cross-mode interop: M17 (Codec2 3200) <-> analog (USRP), through OLU's transcoder, with a
# locally built urfd as the M17 reflector and a separately built Codec2 as the independent
# encoder (for what the M17 station sends) and decoder (for what it receives). Loopback only.
#   URFD=/path/to/urfd C2=/path/to/codec2/build/src [OUT=dir] interop/xcode/run.sh
# urfd is built as for interop/urfd (no DHT, no transcoder). C2 holds c2enc and c2dec.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${URFD:?set URFD to the urfd binary}"
: "${C2:?set C2 to the directory holding c2enc and c2dec}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-m17 --example m17_radio || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
olud=$root/target/release/olud
radio=$root/target/release/examples/m17_radio
station=$root/target/release/examples/usrp_station

# A 6 s 1 kHz tone, encoded by the reference Codec2 encoder (.bit: no file header).
python3 - "$OUT" <<'PY'
import math, struct, sys
with open(f"{sys.argv[1]}/tone.pcm", "wb") as f:
    f.write(b"".join(struct.pack("<h", int(8000 * math.sin(2 * math.pi * 1000 * n / 8000))) for n in range(8000 * 6)))
PY
"$C2/c2enc" 3200 "$OUT/tone.pcm" "$OUT/tone.bit" 2>/dev/null

run=$OUT/urfd-run
mkdir -p "$run"
for f in whitelist blacklist interlink terminal; do : > "$run/urfd.$f"; done
printf '*\n' > "$run/urfd.whitelist"
sed "s|@RUN@|$run|g" "$root/interop/urfd/urfd.ini" > "$run/urfd.ini"
"$URFD" "$run/urfd.ini" > "$OUT/urfd.log" 2>&1 &
U=$!
sleep 2
RUST_LOG=info "$olud" run --config "$here/olu.toml" > "$OUT/olud.log" 2>&1 &
O=$!
trap 'kill $U $O 2>/dev/null; wait $U $O 2>/dev/null' EXIT
sleep 3

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
field() { python3 -c "import json,sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])" "$1" "$2"; }
# Tone frames (1 kHz share > 0.8, RMS > 316) in a raw PCM file, per 20 ms.
tones() { python3 - "$1" <<'PY'
import math, struct, sys
d = open(sys.argv[1], "rb").read(); x = struct.unpack(f"<{len(d)//2}h", d); n = 0
k = 2 * math.cos(2 * math.pi * 1000 / 8000)
for i in range(0, len(x) - 159, 160):
    f = x[i:i+160]; e = sum(v * v for v in f); s1 = s2 = 0.0
    for v in f: s1, s2 = v + k * s1 - s2, s1
    if e > 0 and (s1*s1 + s2*s2 - k*s1*s2) / (e * 80) > 0.8 and e / 160 > 1e5: n += 1
print(n)
PY
}

check "OLU's transcoder is running (codec2 provider loaded)" "grep -q 'cross bridge started' $OUT/olud.log"
check "OLU client UP linked to urfd module C" "curl -s 127.0.0.1:18082/api/v1/systems | grep -q '\"UP\":{[^}]*\"state\":\"linked\"'"

# 1: M17 -> analog. A station on urfd C sends the reference-encoded tone (150 M17 frames).
"$station" 32401 127.0.0.1:34401 10 > "$OUT/m17-to-usrp.json" &
S=$!
"$radio" 127.0.0.1:17200 W1AW A 10 record:"$OUT/ref-a.bin" > "$OUT/ref-a.jsonl" &
R=$!
"$radio" 127.0.0.1:17100 K1ABC C 9 send:URF999\ \ C:5a5a:0 payload:"$OUT/tone.bit" > "$OUT/m17-talker.jsonl"
wait $S $R
echo "m17-to-usrp: $(cat "$OUT/m17-to-usrp.json")"
check "M17->USRP: the tone arrives as audio (>=280/300 tone frames)" "[ \$(field $OUT/m17-to-usrp.json tone_frames) -ge 280 ]"
check "M17->USRP: the transmission ends with an unkey" "[ \$(field $OUT/m17-to-usrp.json rx_unkey) -ge 1 ]"
check "M17->M17 on the same bridge is passed through untouched (REF:A gets urfd's exact payloads)" "cmp -s $OUT/ref-a.bin $OUT/tone.bit"

# 2: analog -> M17. The USRP station sends a 3 s tone; the station on urfd C records what comes.
"$radio" 127.0.0.1:17100 K1ABC C 8 record:"$OUT/urfd-c.bit" > "$OUT/urfd-c.jsonl" &
R=$!
sleep 1
"$station" 32401 127.0.0.1:34401 5 tone:150 > /dev/null
wait $R
"$C2/c2dec" 3200 "$OUT/urfd-c.bit" "$OUT/urfd-c.pcm" 2>/dev/null
n=$(tones "$OUT/urfd-c.pcm")
echo "usrp-to-m17: $(grep -c '"event":"frame"' "$OUT/urfd-c.jsonl") M17 frames, $n tone frames after the reference decoder"
check "USRP->M17: OLU's Codec2 frames decode with the reference decoder to the tone (>=140/150)" "[ $n -ge 140 ]"
check "USRP->M17: frames carry OLU's callsign and end with the last-frame flag" "grep '\"src\":\"N0OLU\"' $OUT/urfd-c.jsonl | grep -q '\"last\":true'"
check "USRP->M17: sent as Codec2 3200 voice (type 5)" "! grep '\"event\":\"frame\"' $OUT/urfd-c.jsonl | grep -vq '\"type\":5,'"

curl -s 127.0.0.1:18082/api/v1/systems > "$OUT/status.json"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('$OUT/status.json'))['xc:X']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
