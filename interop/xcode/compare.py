#!/usr/bin/env python3
"""Compare decoded speech with what was sent: aligns the two (GOT up to 10 s behind SENT, or up to 2 s ahead: a recording that started late), then reports
the level difference of the speech frames and the correlation of their spectral envelopes
(per 20 ms frame, log energy in 8 bands from 200 to 3600 Hz).  usage: compare.py SENT.pcm GOT.pcm
Prints JSON: {"frames", "delay_ms", "level_db", "envelope_corr"}. An alignment must cover 80% of
what was sent; with none, envelope_corr is 0. GOT is also tried shifted by fractions of a frame
(2.5 ms steps): audio that went through a system framing it differently (Asterisk, say) can sit
part way into a 20 ms frame, and comparing frames that straddle different speech would score the
alignment, not the audio. Uses numpy when it is installed (faster, same result)."""
import json, math, struct, sys

N = 160
BANDS = [(200 + i * 425, 200 + (i + 1) * 425) for i in range(8)]


def load(p):
    d = open(p, "rb").read()
    return struct.unpack(f"<{len(d) // 2}h", d[: len(d) // 2 * 2])


try:
    import numpy as np
except ImportError:
    np = None


def frames(x):
    if np is not None:
        return frames_np(x)
    out = []
    for i in range(0, len(x) - N + 1, N):
        f = x[i : i + N]
        e = sum(v * v for v in f) / N
        # Band energies by DFT bins (bin spacing 50 Hz).
        bands = []
        for lo, hi in BANDS:
            s = 0.0
            for k in range(lo // 50, hi // 50):
                re = sum(f[n] * math.cos(2 * math.pi * k * n / N) for n in range(N))
                im = sum(f[n] * math.sin(2 * math.pi * k * n / N) for n in range(N))
                s += re * re + im * im
            bands.append(10 * math.log10(s + 1.0))
        out.append((10 * math.log10(e + 1.0), bands))
    return out


def frames_np(x):
    x = np.asarray(x, dtype=float)
    n = len(x) // N
    f = x[: n * N].reshape(n, N)
    e = (f * f).sum(axis=1) / N
    k = np.arange(BANDS[0][0] // 50, BANDS[-1][1] // 50)
    t = np.arange(N)
    ph = 2 * np.pi * np.outer(t, k) / N
    p = (f @ np.cos(ph)) ** 2 + (f @ np.sin(ph)) ** 2
    out = []
    for i in range(n):
        bands = [10 * math.log10(p[i, lo // 50 - k[0] : hi // 50 - k[0]].sum() + 1.0) for lo, hi in BANDS]
        out.append((10 * math.log10(e[i] + 1.0), bands))
    return out


def corr(a, b):
    n = len(a)
    ma, mb = sum(a) / n, sum(b) / n
    va = sum((x - ma) ** 2 for x in a)
    vb = sum((y - mb) ** 2 for y in b)
    return sum((x - ma) * (y - mb) for x, y in zip(a, b)) / math.sqrt(va * vb) if va and vb else 0.0


def main():
    sent, raw = frames(load(sys.argv[1])), load(sys.argv[2])
    best = None
    for off in range(0, N, 20):
        r = score(sent, frames(raw[off:]))
        if r.get("delay_ms") is not None:
            r["delay_ms"] = round(r["delay_ms"] - off / 8, 1)
        if best is None or r.get("envelope_corr", 0.0) > best.get("envelope_corr", 0.0):
            best = r
    print(json.dumps(best))


def score(sent, got):
    se, ge = [f[0] for f in sent], [f[0] for f in got]
    # Delay: the shift that best lines up the frame energies.
    best = (-2.0, 0)
    for d in range(-100, min(500, max(1, len(got) - 10))):
        a, b = (se, ge[d:]) if d >= 0 else (se[-d:], ge)
        m = min(len(a), len(b))
        # An alignment counts only if it covers most of what was sent: a short overlap can
        # correlate by chance.
        if m < max(25, int(0.8 * len(se))):
            continue
        best = max(best, (corr(a[:m], b[:m]), d))
    if best[0] == -2.0:
        return {"frames": 0, "envelope_corr": 0.0, "level_db": 99.0}
    d = best[1]
    s_al, g_al = (sent, got[d:]) if d >= 0 else (sent[-d:], got)
    pairs = [(s, g) for s, g in zip(s_al, g_al) if s[0] > max(se) - 30]  # speech frames
    if not pairs:
        return {"frames": 0, "envelope_corr": 0.0}
    level = sum(g[0] for _, g in pairs) / len(pairs) - sum(s[0] for s, _ in pairs) / len(pairs)
    a = [b for s, _ in pairs for b in s[1]]
    b = [b for _, g in pairs for b in g[1]]
    return {"frames": len(pairs), "delay_ms": d * 20, "level_db": round(level, 1), "envelope_corr": round(corr(a, b), 3)}


main()
