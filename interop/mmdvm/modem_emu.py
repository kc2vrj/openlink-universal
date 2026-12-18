#!/usr/bin/env python3
"""An emulated MMDVM modem for OLU's tests, on MMDVMHost's UDP modem link ([Modem] Protocol=udp).
It answers the host's version, status and configuration commands, records what the host sends to
the air, and can play frames to the host as if received over the air. Nothing radiates.

usage: modem_emu.py LISTEN_PORT HOST_PORT SECS [txdmr:FILE] [wakeup:FILE:AT] [rxdmr:FILE:SLOT:AT] [txp25:FILE] [rxp25:FILE:AT] [txnxdn:FILE] [rxnxdn:FILE:AT] [txysf:FILE] [rxysf:FILE:AT] [rxysf2:FILE:AT]

txdmr: append each DMR burst the host transmits (both slots) to FILE as 34-byte records: 0x80
       for slot 2 (else 0), then the 33-byte burst. (The host leaves the burst's kind to its own
       sync and slot type.)
wakeup: at AT seconds, send FILE (control byte + 33-byte burst, as dmr_check wakeup makes it) on
       slot 1: a radio waking a duplex repeater, which then transmits (DMR_START).
rxdmr: from AT seconds, send FILE's records (same form) to the host on SLOT, one every 60 ms.
txp25: append each P25 frame the host transmits to FILE as records: 1 byte length, 1 byte kind
       (0x30 header, 0x31 LDU), then the frame.
rxp25: from AT seconds, send FILE's records (same form) to the host, one every 180 ms.
txnxdn: append each NXDN frame the host transmits to FILE (48 bytes each: sync, then the
       scrambled frame).
rxnxdn: from AT seconds, send FILE's 48-byte frames to the host, one every 80 ms.
txysf: append each YSF frame the host transmits to FILE (120 bytes each: sync, FICH, payload).
rxysf, rxysf2: from AT seconds, send FILE's 120-byte frames to the host, one every 100 ms.
Prints a JSON summary at the end."""
import json, socket, sys, time

START = 0xE0
GET_VERSION, GET_STATUS, SET_CONFIG, SET_MODE, SET_FREQ = 0x00, 0x01, 0x02, 0x03, 0x04
DMR_DATA1, DMR_DATA2, DMR_SHORTLC, DMR_START, DMR_ABORT = 0x18, 0x1A, 0x1C, 0x1D, 0x1E
P25_HDR, P25_LDU = 0x30, 0x31
NXDN_DATA = 0x40
YSF_DATA = 0x20
ACK = 0x70
ACKED = {SET_CONFIG, SET_MODE, SET_FREQ, 0x0E, 0x0F, 0x60, 0x61, 0x62, 0x63}
SYNC_DATA, SYNC_AUDIO = 0x40, 0x20


def frame(cmd, body=b""):
    return bytes([START, 3 + len(body), cmd]) + body


def to_ctrl(flags):
    ft, dt = (flags >> 4) & 3, flags & 0x0F
    return SYNC_DATA | dt if ft == 2 else SYNC_AUDIO if ft == 1 else dt


def main():
    port, host_port, secs = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3])
    opts = {}
    for a in sys.argv[4:]:
        k, v = a.split(":", 1)
        opts[k] = v
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", port))
    sock.settimeout(0.005)
    host = ("127.0.0.1", host_port)
    txdmr = open(opts["txdmr"], "wb", buffering=0) if "txdmr" in opts else None
    txp25 = open(opts["txp25"], "wb", buffering=0) if "txp25" in opts else None
    txnxdn = open(opts["txnxdn"], "wb", buffering=0) if "txnxdn" in opts else None
    txysf = open(opts["txysf"], "wb", buffering=0) if "txysf" in opts else None
    rx = []  # (due, bytes)
    t0 = time.monotonic()
    if "rxdmr" in opts:
        f, slot, at = opts["rxdmr"].rsplit(":", 2)
        d = open(f, "rb").read()
        cmd = DMR_DATA2 if slot == "2" else DMR_DATA1
        rx += [(t0 + float(at) + 0.06 * i, frame(cmd, bytes([to_ctrl(d[o])]) + d[o + 1 : o + 34])) for i, o in enumerate(range(0, len(d) - 33, 34))]
    if "wakeup" in opts:
        f, at = opts["wakeup"].rsplit(":", 1)
        rx.append((t0 + float(at), frame(DMR_DATA1, open(f, "rb").read()[:34])))
    if "rxp25" in opts:
        f, at = opts["rxp25"].rsplit(":", 1)
        d, o, i = open(f, "rb").read(), 0, 0
        while o < len(d):
            n, kind = d[o], d[o + 1]
            rx.append((t0 + float(at) + 0.18 * i, frame(kind, d[o + 2 : o + 2 + n])))
            o, i = o + 2 + n, i + 1
    if "rxnxdn" in opts:
        f, at = opts["rxnxdn"].rsplit(":", 1)
        d = open(f, "rb").read()
        # A control byte (unused by the host), then the frame.
        rx += [(t0 + float(at) + 0.08 * i, frame(NXDN_DATA, b"\x00" + d[o : o + 48])) for i, o in enumerate(range(0, len(d) - 47, 48))]
    for spec in [opts[k] for k in ("rxysf", "rxysf2") if k in opts]:
        f, at = spec.rsplit(":", 1)
        d = open(f, "rb").read()
        rx += [(t0 + float(at) + 0.1 * i, frame(YSF_DATA, b"\x00" + d[o : o + 120])) for i, o in enumerate(range(0, len(d) - 119, 120))]
    rx.sort(key=lambda r: r[0])
    mode, tx, counts = 0, False, {"commands": 0, "dmr_tx": 0, "p25_tx": 0, "nxdn_tx": 0, "ysf_tx": 0, "rx_sent": 0, "modes": []}
    while time.monotonic() - t0 < secs:
        while rx and time.monotonic() >= rx[0][0]:
            sock.sendto(rx.pop(0)[1], host)
            counts["rx_sent"] += 1
        try:
            data, _ = sock.recvfrom(1024)
        except socket.timeout:
            continue
        # One UDP datagram may hold several modem frames.
        while len(data) >= 3 and data[0] == START:
            n, cmd, body = data[1], data[2], data[3 : data[1]]
            data = data[n:]
            counts["commands"] += 1
            if cmd == GET_VERSION:
                desc = b"OLU test modem emulator"
                sock.sendto(frame(GET_VERSION, bytes([2, 0xFF, 0xFF, 2]) + bytes(16) + desc), host)
            elif cmd == GET_STATUS:
                # Protocol 2: mode, flags, reserved, then free space per mode (D-STAR, DMR 1,
                # DMR 2, YSF, P25, NXDN, reserved, FM, POCSAG).
                sock.sendto(frame(GET_STATUS, bytes([mode, 1 if tx else 0, 0, 20, 20, 20, 20, 20, 20, 0, 20, 20, 0, 0, 0, 0, 0])), host)
            elif cmd in ACKED:
                if cmd == SET_MODE and body:
                    mode = body[0]
                    counts["modes"].append(mode)
                sock.sendto(frame(ACK, bytes([cmd])), host)
            elif cmd in (DMR_DATA1, DMR_DATA2) and len(body) == 34:
                counts["dmr_tx"] += 1
                if txdmr:
                    txdmr.write(bytes([0x80 if cmd == DMR_DATA2 else 0]) + body[1:])
            elif cmd == DMR_START and body:
                tx = body[0] == 1
                counts["dmr_start"] = counts.get("dmr_start", 0) + 1
            elif cmd == YSF_DATA and len(body) == 121:
                counts["ysf_tx"] += 1
                if txysf:
                    txysf.write(body[1:])
            elif cmd == NXDN_DATA and len(body) == 49:
                counts["nxdn_tx"] += 1
                if txnxdn:
                    txnxdn.write(body[1:])
            elif cmd in (P25_HDR, P25_LDU):
                counts["p25_tx"] += 1
                if txp25:
                    txp25.write(bytes([len(body), cmd]) + body)
    print(json.dumps(counts))


main()
