#!/usr/bin/env python3
"""Directory stand-in for the EchoLink interop kit (TCP, loopback only).

usage: fakedir.py BIND_IP PORT LOG CALL,NODE,IP [CALL,NODE,IP ...]

A connection starting with `l` is a login: it is answered `OK` once its four CR-terminated
lines are in, if its status line is `ONLINE1.00R(H:D)` (`1.00B` for a `*NAME*` callsign), as the
reference node sends. One starting with `F` is a list request: it must be `F<snapshot>\r` with a
numeric snapshot (`F0` when the client has none), and is answered with a full, uncompressed list
(`@@@`) naming the given stations, whatever snapshot it asked for. A request in any other form
is logged as bad and gets no answer. Each request is logged (callsign only for logins: never the
password) to LOG, one line each."""
import re
import socket
import socketserver
import sys
import threading
import time

BIND, PORT, LOG = sys.argv[1], int(sys.argv[2]), sys.argv[3]
STATIONS = [s.split(",") for s in sys.argv[4:]]
lock = threading.Lock()
LIST_REQUEST = re.compile(rb"F[0-9]+\r")
STATUS = re.compile(r"ONLINE1\.00([RB])\([0-9]{1,2}: ?[0-9]{1,2}\)")


def log(line):
    with lock, open(LOG, "a") as f:
        f.write(f"{time.strftime('%H:%M:%S')} {line}\n")


def full_list():
    out = ["@@@", f"{len(STATIONS)}:1"]
    for call, node, ip in STATIONS:
        out += [call, f".Interop kit [ON {time.strftime('%H:%M')}]", node, ip]
    out.append("+++")
    # LF only: a CR would end a line early for a reader that splits on any control character.
    return ("\n".join(out) + "\n").encode()


class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        s = self.request
        s.settimeout(3)
        data = b""
        try:
            while True:
                if data[:1] == b"l" and data.count(b"\r") >= 4:
                    break
                if data[:1] == b"F" and b"\r" in data:
                    break
                if data and data[:1] not in (b"l", b"F"):
                    break
                chunk = s.recv(1024)
                if not chunk:
                    break
                data += chunk
        except socket.timeout:
            pass
        peer = self.client_address[0]
        if data[:1] == b"l":
            call = data[1:].split(b"\xac", 1)[0].decode(errors="replace")
            status = data.split(b"\r")[1].decode(errors="replace") if data.count(b"\r") >= 1 else ""
            m = STATUS.fullmatch(status)
            conference = len(call) > 2 and call.startswith("*") and call.endswith("*")
            if m and m.group(1) == ("B" if conference else "R"):
                log(f"login {call} from {peer} status {status!r}")
                s.sendall(b"OK")
            else:
                log(f"bad login {call} from {peer} status {status!r}")
        elif data[:1] == b"F":
            req = data.decode(errors="replace").rstrip("\r")
            if LIST_REQUEST.fullmatch(data):
                log(f"list {req!r} from {peer}")
                s.sendall(full_list())
            else:
                log(f"bad list request {req!r} from {peer}")
        else:
            log(f"unknown {data[:40]!r} from {peer}")


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


if __name__ == "__main__":
    with Server((BIND, PORT), Handler) as srv:
        log(f"listening on {BIND}:{PORT} with {len(STATIONS)} station(s)")
        srv.serve_forever()
