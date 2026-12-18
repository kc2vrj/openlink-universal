#!/usr/bin/env python3
"""Decode IMBE (11-byte) or AMBE+2 (7-byte, 49 bits) frames with mbelib, an independent decoder.
usage: mbe_dec.py LIBMBE imbe|ambe2 IN OUT.pcm   (OUT: raw s16le 8 kHz)"""
import ctypes, sys

lib, kind, src, dst = sys.argv[1:5]
M = ctypes.CDLL(lib)
size, nbits, fn = {"imbe": (11, 88, M.mbe_processImbe4400Data), "ambe2": (7, 49, M.mbe_processAmbe2450Data)}[kind]
cur, prev, enh = (ctypes.create_string_buffer(4096) for _ in range(3))
M.mbe_initMbeParms(cur, prev, enh)
errs, errs2, es = ctypes.c_int(), ctypes.c_int(), ctypes.create_string_buffer(64)
data = open(src, "rb").read()
out = bytearray()
for i in range(0, len(data) - size + 1, size):
    fr = data[i : i + size]
    bits = (ctypes.c_char * nbits)(*[bytes([(fr[j // 8] >> (7 - j % 8)) & 1]) for j in range(nbits)])
    o = (ctypes.c_short * 160)()
    fn(o, ctypes.byref(errs), ctypes.byref(errs2), es, bits, cur, prev, enh, 3)
    out += bytes(o)
open(dst, "wb").write(out)
