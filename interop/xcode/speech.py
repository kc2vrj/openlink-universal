#!/usr/bin/env python3
"""Synthetic speech for codec tests: vowels with moving formants, a varying pitch, fricatives and
pauses, as raw s16le 8 kHz PCM.  usage: speech.py OUT.pcm [SECONDS] [PEAK]
PEAK is the largest sample (default 16000); the mbelib checks use 2000, as mbelib's output runs
about 14 dB hotter than its input and clips loud speech.
Deterministic (fixed seed). Made for OLU's tests; no recorded voice is involved."""
import math, random, struct, sys

RATE = 8000
# Formants (F1, F2, F3) of five vowels, Hz.
VOWELS = {"a": (730, 1090, 2440), "e": (530, 1840, 2480), "i": (270, 2290, 3010), "o": (570, 840, 2410), "u": (300, 870, 2240)}


class Resonator:
    """Two-pole resonator, gain normalised at its centre frequency."""

    def __init__(self):
        self.y1 = self.y2 = 0.0

    def run(self, x, f, bw):
        r = math.exp(-math.pi * bw / RATE)
        a1, a2 = 2 * r * math.cos(2 * math.pi * f / RATE), -r * r
        y = (1 - r) * x + a1 * self.y1 + a2 * self.y2
        self.y2, self.y1 = self.y1, y
        return y


def main():
    out, secs = sys.argv[1], float(sys.argv[2]) if len(sys.argv) > 2 else 6.0
    level = int(sys.argv[3]) if len(sys.argv) > 3 else 16000
    rnd = random.Random(2026)
    res = [Resonator() for _ in range(3)]
    fric = Resonator()
    xs, phase = [], 0.0
    n_total = int(secs * RATE)
    prev = VOWELS["a"]
    while len(xs) < n_total:
        kind = rnd.choices(["vowel", "fric", "pause"], [6, 2, 1])[0]
        dur = int(RATE * rnd.uniform(0.12, 0.3))
        if kind == "pause":
            xs += [0.0] * dur
            continue
        if kind == "fric":
            fc = rnd.choice([2500, 3200])
            for i in range(dur):
                env = math.sin(math.pi * i / dur)
                xs.append(fric.run(rnd.uniform(-1, 1), fc, 600) * env * 6)
            continue
        target = VOWELS[rnd.choice(list(VOWELS))]
        f0a, f0b = rnd.uniform(90, 160), rnd.uniform(90, 200)
        for i in range(dur):
            t = i / dur
            f = [p + (q - p) * min(1, t * 3) for p, q in zip(prev, target)]  # glide in
            f0 = f0a + (f0b - f0a) * t
            phase += f0 / RATE
            pulse = 1.0 if phase >= 1.0 else 0.0
            phase -= int(phase)
            v = pulse * 40 + rnd.uniform(-0.02, 0.02)
            for r, fk, bw in zip(res, f, (90, 110, 160)):
                v = r.run(v, fk, bw) * 3 + v * 0.0
            env = min(1, i / 200, (dur - i) / 200)
            xs.append(v * env)
        prev = target
    xs = xs[:n_total]
    peak = max(abs(x) for x in xs) or 1
    with open(out, "wb") as fh:
        fh.write(b"".join(struct.pack("<h", int(x / peak * level)) for x in xs))


main()
