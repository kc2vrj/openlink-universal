#!/usr/bin/env python3
"""DVSI AMBE-3000/3003 chip emulator for OLU's DVSI provider tests, on a pseudo-terminal (as a
ThumbDV or DV3000 would appear) or on UDP (as an AMBEserver). The vocoding is done by a tcd
library built with providers/tcd/build.sh, so frames can be compared with tcd's own output.

This is a test tool written from the packet format other DVSI software uses; it is not DVSI's
firmware, and passing against it says nothing about a real chip beyond that format.

  dvsi_emu.py --tcd libolu_tcd.so (--pty LINK | --udp HOST:PORT) [--channels 1|3] [--baud N]
              [--log FILE]

--pty makes a pseudo-terminal and links LINK to it; --baud adds the time the bytes would take
on a serial line of that speed. The emulator runs until killed.
"""
import argparse
import ctypes
import os
import select
import signal
import socket
import sys
import time

START = 0x61
CONTROL, CHANNEL, SPEECH = 0, 1, 2

# Rates the emulator knows, by their RATEP words: tcd profile and bits per frame.
RATES = {
    bytes([0x01, 0x30, 0x07, 0x63, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x48]): (2, 72),  # D-STAR
    bytes([0x04, 0x31, 0x07, 0x54, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x70, 0x31]): (4, 49),  # AMBE+2 2450
}
# Field sizes in control packets (after the field byte).
CONTROL_FIELDS = {0x05: 2, 0x06: 2, 0x32: 1, 0x0A: 12, 0x09: 1, 0x15: 2, 0x16: 2, 0x4B: 2, 0x0B: 1, 0x3F: 1}


def xor(b):
    x = 0
    for v in b:
        x ^= v
    return x


def build(kind, body, parity):
    n = len(body) + (2 if parity else 0)
    p = bytearray([START, n >> 8, n & 0xFF, kind]) + bytes(body)
    if parity:
        p.append(0x2F)
        p.append(xor(p[1:]))
    return bytes(p)


class Tcd:
    def __init__(self, path):
        lib = ctypes.CDLL(path)
        lib.olu_tcd_new.restype = ctypes.c_void_p
        lib.olu_tcd_new.argtypes = [ctypes.c_int]
        lib.olu_tcd_free.argtypes = [ctypes.c_void_p]
        lib.olu_tcd_encode.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
        lib.olu_tcd_decode.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
        self.lib = lib

    def new(self, profile):
        return self.lib.olu_tcd_new(profile)


class Channel:
    def __init__(self, tcd):
        self.tcd = tcd
        self.rate = None
        self.enc = self.dec = None

    def init(self, mask):
        """Reset the encoder (bit 0) and/or decoder (bit 1) at the channel's rate."""
        if mask & 1:
            if self.enc:
                self.tcd.lib.olu_tcd_free(self.enc)
            self.enc = self.tcd.new(self.rate[0]) if self.rate else None
        if mask & 2:
            if self.dec:
                self.tcd.lib.olu_tcd_free(self.dec)
            self.dec = self.tcd.new(self.rate[0]) if self.rate else None

    def encode(self, pcm):
        out = (ctypes.c_uint8 * 16)()
        inp = (ctypes.c_int16 * 160)(*pcm)
        n = self.tcd.lib.olu_tcd_encode(self.enc, inp, out)
        return bytes(out[:n])

    def decode(self, frame):
        inp = (ctypes.c_uint8 * 16)(*frame)
        out = (ctypes.c_int16 * 160)()
        self.tcd.lib.olu_tcd_decode(self.dec, inp, out)
        return list(out)


class Chip:
    def __init__(self, tcd, channels, log):
        self.tcd = tcd
        self.n = channels
        self.log = log
        self.reset()
        self.stats = {"rx": 0, "tx": 0, "bad": 0, "encoded": 0, "decoded": 0}

    def reset(self):
        self.parity = True
        self.chans = [Channel(self.tcd) for _ in range(self.n)]

    def note(self, *a):
        if self.log:
            print(*a, file=self.log, flush=True)

    def body(self, p):
        """The fields of a packet, its parity field checked and removed; None if refused."""
        b = p[4:]
        has = len(b) >= 2 and b[-2] == 0x2F and xor(p[1:-1]) == p[-1]
        if self.parity and not has:
            return None
        return b[:-2] if has else b

    def handle(self, p):
        """Replies to one packet."""
        self.stats["rx"] += 1
        b = self.body(p)
        if b is None:
            self.stats["bad"] += 1
            self.note("refused (parity)", p.hex())
            return []
        kind = p[3]
        multi = self.n > 1
        ch = 0
        if b and 0x40 <= b[0] < 0x40 + self.n:
            ch, b = b[0] - 0x40, b[1:]
        if kind == CONTROL:
            return self.control(b, ch)
        c = self.chans[ch]
        prefix = bytes([0x40 + ch]) if multi else b""
        if kind == SPEECH:
            if len(b) < 2 or b[0] != 0x00 or len(b) != 2 + 2 * b[1] or b[1] != 160 or not c.enc:
                self.stats["bad"] += 1
                return []
            pcm = [int.from_bytes(b[2 + 2 * i:4 + 2 * i], "big", signed=True) for i in range(160)]
            data = c.encode(pcm)
            self.stats["encoded"] += 1
            return [build(CHANNEL, prefix + bytes([0x01, c.rate[1]]) + data, self.parity)]
        if kind == CHANNEL:
            if len(b) < 2 or b[0] != 0x01 or not c.dec or b[1] != c.rate[1] or len(b) != 2 + (b[1] + 7) // 8:
                self.stats["bad"] += 1
                return []
            pcm = c.decode(b[2:])
            self.stats["decoded"] += 1
            out = bytearray(prefix + bytes([0x00, 160]))
            for s in pcm:
                out += int(s).to_bytes(2, "big", signed=True)
            return [build(SPEECH, out, self.parity)]
        self.stats["bad"] += 1
        return []

    def control(self, b, ch):
        if b == bytes([0x33]):
            self.reset()
            self.note("reset")
            return [build(CONTROL, bytes([0x39]), False)]
        if b == bytes([0x30]):
            return [build(CONTROL, b"\x30" + (b"AMBE3003" if self.n > 1 else b"AMBE3000R") + b"\0", self.parity)]
        if b == bytes([0x31]):
            return [build(CONTROL, b"\x31V120.E100.XXXX.C106.G514.R009.B0010411.C0020208\0", self.parity)]
        out = bytearray()
        i = 0
        while i < len(b):
            f = b[i]
            if 0x40 <= f < 0x40 + self.n:
                ch = f - 0x40
                out += bytes([f, 0])
                i += 1
                continue
            size = CONTROL_FIELDS.get(f)
            if size is None or i + 1 + size > len(b):
                self.note("unknown control field", hex(f))
                out += bytes([f, 1])
                break
            v = b[i + 1:i + 1 + size]
            status = 0
            c = self.chans[ch]
            if f == 0x0A:
                if bytes(v) in RATES:
                    c.rate = RATES[bytes(v)]
                else:
                    status = 1
            elif f == 0x09:
                status = 1  # rate table indexes are not emulated
            elif f == 0x0B:
                c.init(v[0])
                self.note("channel", ch, "init", v[0], "rate", c.rate)
            elif f == 0x3F:
                self.parity = v[0] != 0
                self.note("parity", self.parity)
                return [build(CONTROL, bytes([0x3F, 0]), False)]
            out += bytes([f, status])
            i += 1 + size
        return [build(CONTROL, bytes(out), self.parity)]


def frames(buf):
    """Whole packets from the front of a byte buffer; the rest stays."""
    out = []
    while True:
        i = buf.find(bytes([START]))
        if i < 0:
            buf.clear()
            return out
        del buf[:i]
        if len(buf) < 4:
            return out
        n = 4 + (buf[1] << 8 | buf[2])
        if buf[3] > 2 or n > 1024:
            del buf[:1]
            continue
        if len(buf) < n:
            return out
        out.append(bytes(buf[:n]))
        del buf[:n]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tcd", required=True)
    ap.add_argument("--pty")
    ap.add_argument("--udp")
    ap.add_argument("--channels", type=int, default=1, choices=(1, 3))
    ap.add_argument("--baud", type=int, default=0)
    ap.add_argument("--log")
    a = ap.parse_args()
    log = open(a.log, "a") if a.log else None
    chip = Chip(Tcd(a.tcd), a.channels, log)

    def stop(*_):
        chip.note("stats", chip.stats)
        sys.exit(0)
    signal.signal(signal.SIGTERM, stop)
    wire = (lambda n: time.sleep(n * 10 / a.baud)) if a.baud else (lambda n: None)
    if a.pty:
        master, slave = os.openpty()
        name = os.ttyname(slave)
        try:
            os.unlink(a.pty)
        except FileNotFoundError:
            pass
        os.symlink(name, a.pty)
        print("ready", a.pty, "->", name, flush=True)
        buf = bytearray()
        while True:
            r, _, _ = select.select([master], [], [], 1.0)
            if not r:
                continue
            try:
                d = os.read(master, 4096)
            except OSError:
                time.sleep(0.05)  # no reader on the other side yet
                continue
            buf += d
            for p in frames(buf):
                wire(len(p))
                for reply in chip.handle(p):
                    wire(len(reply))
                    os.write(master, reply)
                    chip.stats["tx"] += 1
    else:
        host, port = a.udp.rsplit(":", 1)
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind((host, int(port)))
        print("ready udp", a.udp, flush=True)
        while True:
            p, peer = s.recvfrom(2048)
            if len(p) < 4 or p[0] != START:
                continue
            for reply in chip.handle(p):
                s.sendto(reply, peer)
                chip.stats["tx"] += 1


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(0)
