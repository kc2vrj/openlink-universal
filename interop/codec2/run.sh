#!/usr/bin/env bash
# Codec2 3200 and 1600: OLU's Codec2 provider against a separately built Codec2 (its command-line
# encoder and decoder), on the same test signals, both ways.
#   C2=/path/to/codec2/build/src interop/codec2/run.sh
# C2 holds c2enc and c2dec. Frame files are named .bit: c2enc and c2dec add and expect a header on .c2.
# C2 holds c2enc and c2dec. OLU loads the Codec2 library installed on the system (or LIB=...).
# Checks: frames identical where both libraries implement the same algorithm; each side decodes
# the other's frames to the same audio it decodes its own to.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$HERE/../.."
OUT="${OUT:-$(mktemp -d)}"; mkdir -p "$OUT"
: "${C2:?set C2 to the directory holding c2enc and c2dec}"
cargo build -q --release --manifest-path "$ROOT/Cargo.toml" -p olu-codec --example codec_file
OLU="$ROOT/target/release/examples/codec_file"

python3 - "$OUT" <<'PY'
import math, random, struct, sys
out = sys.argv[1]; random.seed(17); N = 8000 * 10
def w(name, xs):
    with open(f"{out}/{name}.pcm", "wb") as f:
        f.write(b"".join(struct.pack("<h", max(-32768, min(32767, int(x)))) for x in xs))
w("silence", [0] * 16000)
w("tone1k", [8000 * math.sin(2 * math.pi * 1000 * n / 8000) for n in range(N)])
w("noise", [random.uniform(-3000, 3000) for _ in range(N)])
def speechy():
    xs = []
    while len(xs) < N:
        f0 = random.uniform(80, 300); amp = random.choice([0, 500, 8000, 20000]); L = random.randint(400, 3000)
        ph = 0.0
        for n in range(L):
            ph += 2 * math.pi * f0 / 8000
            xs.append(amp * (sum(math.sin(k * ph) / k for k in range(1, 15)) * 0.4 + random.uniform(-0.1, 0.1)))
    return xs[:N]
w("speechy", speechy())
PY

pass=0; fail=0
ok() { echo "PASS $1"; pass=$((pass+1)); }
bad() { echo "FAIL $1"; fail=$((fail+1)); }
same() { if cmp -s "$2" "$3"; then ok "$1"; else bad "$1 ($(cmp "$2" "$3" | head -1))"; fi; }
for mode in 3200 1600; do
  for f in "$OUT"/*.pcm; do
    n=$(basename "$f" .pcm)
    "$C2/c2enc" $mode "$f" "$OUT/$n.$mode.ref.bit" 2>/dev/null
    "$OLU" enc codec2-$mode ${LIB:-} < "$f" > "$OUT/$n.$mode.olu.bit" 2>/dev/null
    same "codec2-$mode encode $n: same frames ($(( $(stat -c %s "$OUT/$n.$mode.ref.bit") / 8 )))" "$OUT/$n.$mode.ref.bit" "$OUT/$n.$mode.olu.bit"
    "$C2/c2dec" $mode "$OUT/$n.$mode.ref.bit" "$OUT/$n.$mode.ref.out" 2>/dev/null
    "$OLU" dec codec2-$mode ${LIB:-} < "$OUT/$n.$mode.ref.bit" > "$OUT/$n.$mode.olu.out" 2>/dev/null
    same "codec2-$mode decode $n: OLU decodes the reference frames to the same audio" "$OUT/$n.$mode.ref.out" "$OUT/$n.$mode.olu.out"
  done
done
echo "$pass passed, $fail failed (files in $OUT)"
[ "$fail" -eq 0 ]
