#!/usr/bin/env bash
# GSM 06.10: compare OLU's codec with a reference implementation, bit for bit, both ways.
#   REF=/path/to/gsmref interop/gsm/run.sh
# REF reads stdin and writes stdout: `REF enc` (s16le PCM -> 33-byte frames), `REF dec`.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$HERE/../.."
OUT="${OUT:-$(mktemp -d)}"; mkdir -p "$OUT"
: "${REF:?set REF to a reference gsm enc/dec tool}"
cargo build -q --release --manifest-path "$ROOT/Cargo.toml" -p olu-codec --example gsm_file
OLU="$ROOT/target/release/examples/gsm_file"

# Test signals, 8 kHz s16le: silence, tones, sweep, noise at several levels, clipping square
# wave, speech-like bursts, DC offset, and random frames to stress the decoder.
python3 - "$OUT" <<'PY'
import math, random, struct, sys
out = sys.argv[1]; random.seed(5456); N = 8000 * 10
def w(name, xs):
    with open(f"{out}/{name}.pcm", "wb") as f:
        f.write(b"".join(struct.pack("<h", max(-32768, min(32767, int(x)))) for x in xs))
w("silence", [0] * 16000)
w("tone1k", [12000 * math.sin(2 * math.pi * 1000 * n / 8000) for n in range(N)])
w("tones", [6000 * math.sin(2 * math.pi * 440 * n / 8000) + 5000 * math.sin(2 * math.pi * 2200 * n / 8000) for n in range(N)])
w("sweep", [20000 * math.sin(2 * math.pi * (100 * n / 8000 + 3800 * (n / 8000) ** 2 / 20)) for n in range(N)])
for lvl in (30, 3000, 32767):
    w(f"noise{lvl}", [random.uniform(-lvl, lvl) for _ in range(N)])
w("square", [32767 if (n // 20) % 2 else -32768 for n in range(N)])
w("dc", [-9000 + 200 * math.sin(n / 50) for n in range(N)])
def speechy():
    xs = []
    while len(xs) < N:
        f0 = random.uniform(80, 300); amp = random.choice([0, 500, 8000, 25000]); L = random.randint(400, 3000)
        ph = 0.0
        for n in range(L):
            ph += 2 * math.pi * f0 / 8000
            xs.append(amp * (sum(math.sin(k * ph) / k for k in range(1, 15)) * 0.4 + random.uniform(-0.1, 0.1)))
    return xs[:N]
w("speechy", speechy())
# Random but well-formed frames: every field takes every value somewhere.
with open(f"{out}/random.gsm", "wb") as f:
    for _ in range(4000):
        b = bytearray(random.getrandbits(8) for _ in range(33)); b[0] = 0xD0 | (b[0] & 0x0F); f.write(b)
PY

pass=0; fail=0
check() { if cmp -s "$2" "$3"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1 ($(cmp "$2" "$3" | head -1))"; fail=$((fail+1)); fi; }
for f in "$OUT"/*.pcm; do
  n=$(basename "$f" .pcm)
  "$REF" enc < "$f" > "$OUT/$n.ref.gsm"; "$OLU" enc < "$f" > "$OUT/$n.olu.gsm"
  check "encode $n ($(( $(stat -c %s "$OUT/$n.ref.gsm") / 33 )) frames)" "$OUT/$n.ref.gsm" "$OUT/$n.olu.gsm"
  "$REF" dec < "$OUT/$n.ref.gsm" > "$OUT/$n.ref.out"; "$OLU" dec < "$OUT/$n.ref.gsm" > "$OUT/$n.olu.out"
  check "decode $n" "$OUT/$n.ref.out" "$OUT/$n.olu.out"
done
"$REF" dec < "$OUT/random.gsm" > "$OUT/random.ref.out"; "$OLU" dec < "$OUT/random.gsm" > "$OUT/random.olu.out"
check "decode 4000 random frames" "$OUT/random.ref.out" "$OUT/random.olu.out"
echo "$pass passed, $fail failed (files in $OUT)"
[ "$fail" -eq 0 ]
