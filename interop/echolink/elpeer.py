#!/usr/bin/env python3
"""A minimal EchoLink peer for the interop kit (UDP, loopback only).

usage:
  elpeer.py cmd TARGET_IP TEXT
      Send TEXT (a far-side command such as "o.conip 127.0.0.1") to TARGET_IP's voice port, from
      127.0.0.1. The far side takes commands only from that address.
  elpeer.py refused BIND_IP CALL TARGET_IP SECS
      From BIND_IP, ask TARGET_IP to connect as CALL; wait up to SECS for its answer.
  elpeer.py capture BIND_IP CALL TARGET_IP OUTDIR
      Have TARGET_IP connect to BIND_IP (o.conip), keep its connect packet, answer it as CALL,
      then have it disconnect (o.dconip) and keep its goodbye: OUTDIR/far-sdes.bin, far-bye.bin.

Prints a JSON summary. Packets follow the layout in the EchoLink design notes: an empty receiver
report, then SDES (202) or BYE (203), padded to 4 bytes."""
import json
import socket
import struct
import sys
import time

VOICE, CONTROL = 5198, 5199


def sdes(call, name):
    items = b""
    for kind, data in ((1, b"CALLSIGN"), (2, f"{call} {name}".encode()), (8, b"\x01D1")):
        items += bytes([kind, len(data)]) + data
    body = bytes([0xC1, 202, 0, 0]) + b"\0\0\0\0" + items + b"\0\0"
    pad = (4 - len(body) % 4) % 4
    if pad:
        body = bytearray(body + b"\0" * pad)
        body[-1] = pad
        body[0] |= 0x20
    body = bytearray(body)
    body[2:4] = struct.pack(">H", len(body) // 4 - 1)
    return bytes([0xC0, 201, 0, 1, 0, 0, 0, 0]) + bytes(body)


def kind(pkt):
    """'sdes', 'bye' or None: the first SDES or BYE in an RTCP compound."""
    off = 0
    while off + 4 <= len(pkt):
        pt = pkt[off + 1]
        if pt == 202:
            return "sdes"
        if pt == 203:
            return "bye"
        off += 4 + 4 * struct.unpack(">H", pkt[off + 2 : off + 4])[0]
    return None


def bye_reason(pkt):
    off = 0
    while off + 4 <= len(pkt):
        if pkt[off + 1] == 203:
            r = pkt[off + 8 :]
            return r[1 : 1 + r[0]].decode(errors="replace") if r else ""
        off += 4 + 4 * struct.unpack(">H", pkt[off + 2 : off + 4])[0]
    return ""


def wait_for(sock, want, secs):
    end = time.time() + secs
    while time.time() < end:
        sock.settimeout(max(0.01, end - time.time()))
        try:
            pkt, _ = sock.recvfrom(2048)
        except socket.timeout:
            break
        if kind(pkt) == want:
            return pkt
    return None


def command(target, text):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("127.0.0.1", 0))
    s.sendto(text.encode() + b"\r", (target, VOICE))
    s.close()


def bound(ip):
    socks = []
    for port in (CONTROL, VOICE):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.bind((ip, port))
        socks.append(s)
    return socks


def main():
    mode = sys.argv[1]
    if mode == "cmd":
        command(sys.argv[2], sys.argv[3])
        print(json.dumps({"sent": sys.argv[3]}))
    elif mode == "refused":
        ip, call, target, secs = sys.argv[2], sys.argv[3], sys.argv[4], float(sys.argv[5])
        ctl, _ = bound(ip)
        ctl.sendto(sdes(call, "Kit Stranger"), (target, CONTROL))
        end = time.time() + secs
        got = {"bye": False, "sdes": False, "reason": None}
        while time.time() < end:
            ctl.settimeout(max(0.01, end - time.time()))
            try:
                pkt, _ = ctl.recvfrom(2048)
            except socket.timeout:
                break
            k = kind(pkt)
            if k == "sdes":
                got["sdes"] = True
            elif k == "bye":
                got["bye"], got["reason"] = True, bye_reason(pkt)
                break
        print(json.dumps(got))
    elif mode == "capture":
        ip, call, target, out = sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
        ctl, _ = bound(ip)
        got = {"sdes": False, "bye": False}
        command(target, f"o.conip {ip}")
        pkt = wait_for(ctl, "sdes", 5)
        if pkt:
            got["sdes"] = True
            open(f"{out}/far-sdes.bin", "wb").write(pkt)
            # Answer, so the far side holds a connection it can then end.
            ctl.sendto(sdes(call, "Kit Peer"), (target, CONTROL))
            time.sleep(2)
            command(target, f"o.dconip {ip}")
            pkt = wait_for(ctl, "bye", 5)
            if pkt:
                got["bye"], got["reason"] = True, bye_reason(pkt)
                open(f"{out}/far-bye.bin", "wb").write(pkt)
        print(json.dumps(got))
    else:
        sys.exit(f"unknown mode {mode}")


if __name__ == "__main__":
    main()
