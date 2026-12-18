#!/usr/bin/env python3
"""Decode 72-bit D-STAR AMBE or DMR AMBE+2 frames (9 bytes each) the way an on-air receiver does:
the bits are placed with the interleave tables of DSD (read from a DSD checkout at run time) and
decoded, FEC included, by mbelib. Independent of the encoder under test.
usage: dsd_dec.py DSD_DIR LIBMBE dstar|dmr|dmr49|ambe49 IN OUT.pcm [lsb|msb]
dmr49: as dmr, but OUT gets the 49 parameter bits mbelib's FEC recovers from each frame (7 bytes,
MSB first) instead of audio.
ambe49: AMBE+2 parameter frames without FEC (7 bytes each: 49 bits MSB first, as mbelib orders
them), decoded by mbelib; DSD_DIR is not read and the FEC counts are 0.
Prints JSON: frames, and the FEC error counts mbelib reports (0 for clean frames laid out right).
Bit order: the order the 72 bits leave each byte (D-STAR sends bytes LSB first; DMR MSB first)."""
import ctypes, json, re, sys

dsd, lib, kind, src, dst = sys.argv[1:6]
order = sys.argv[6] if len(sys.argv) > 6 else ("lsb" if kind == "dstar" else "msb")


def table(header, name):
    text = open(f"{dsd}/include/{header}").read()
    body = re.search(r"const int %s\[\d+\]\s*=\s*\{(.*?)\};" % name, text, re.S).group(1)
    body = re.sub(r"//[^\n]*", "", body)
    return [int(v) for v in re.findall(r"-?\d+", body)]


M = ctypes.CDLL(lib)
cur, prev, enh = (ctypes.create_string_buffer(4096) for _ in range(3))
M.mbe_initMbeParms(cur, prev, enh)
errs, errs2, es = ctypes.c_int(), ctypes.c_int(), ctypes.create_string_buffer(64)
to_bits = kind == "dmr49"
if to_bits:
    kind = "dmr"
if kind == "ambe49":
    fn = None
elif kind == "dstar":
    W, X = table("dstar_const.h", "dW"), table("dstar_const.h", "dX")
    fn = M.mbe_processAmbe3600x2400Frame
else:
    W, X, Y, Z = (table("dmr_const.h", n) for n in ("rW", "rX", "rY", "rZ"))
    fn = M.mbe_processAmbe3600x2450Frame
data = open(src, "rb").read()
out, e1, e2, n = bytearray(), 0, 0, 0
if fn is None:
    for i in range(0, len(data) - 6, 7):
        d = (ctypes.c_char * 49)(*[bytes([(data[i + j // 8] >> (7 - j % 8)) & 1]) for j in range(49)])
        o = (ctypes.c_short * 160)()
        M.mbe_processAmbe2450Data(o, ctypes.byref(errs), ctypes.byref(errs2), es, d, cur, prev, enh, 3)
        out += bytes(o)
        n += 1
    data = b""
for i in range(0, len(data) - 8, 9):
    fr = data[i : i + 9]
    bits = [(fr[j // 8] >> (j % 8 if order == "lsb" else 7 - j % 8)) & 1 for j in range(72)]
    amb = ((ctypes.c_char * 24) * 4)()
    if kind == "dstar":
        for j in range(72):
            amb[W[j]][X[j]] = bytes([bits[j]])
    else:
        for j in range(36):  # one dibit: bit 1 then bit 0
            amb[W[j]][X[j]] = bytes([bits[2 * j]])
            amb[Y[j]][Z[j]] = bytes([bits[2 * j + 1]])
    d = (ctypes.c_char * 49)()
    o = (ctypes.c_short * 160)()
    fn(o, ctypes.byref(errs), ctypes.byref(errs2), es, amb, d, cur, prev, enh, 3)
    if to_bits:
        p = bytearray(7)
        for j in range(49):
            if d[j][0] & 1:
                p[j // 8] |= 0x80 >> (j % 8)
        out += p
    else:
        out += bytes(o)
    e1, e2, n = e1 + errs.value, e2 + errs2.value, n + 1
open(dst, "wb").write(out)
print(json.dumps({"frames": n, "fec_errors": e1, "fec_errors2": e2}))
