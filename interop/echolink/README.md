# EchoLink interop test

OLU's EchoLink node against a reference EchoLink node: Asterisk's chan_echolink with an app_rpt
node behind it, built outside the repository.

```sh
AST=/path/to/asterisk/install [OUT=/tmp/el-run] interop/echolink/run.sh
```

`AST` is an Asterisk prefix built with app_rpt and chan_echolink (`sbin/asterisk`,
`lib/asterisk/modules`). The script builds `olud` and the `usrp_station` example (release, in
`$CARGO_TARGET_DIR` or `target/`), then runs everything else in a network namespace of its own
(`unshare -n`; root, or unprivileged user namespaces) that has only loopback. Nothing reaches the
real EchoLink directory servers or APRS server: both sides use `fakedir.py` on 127.0.0.1:5200 as
their directory, and there is no route anywhere else.

| | Address | Callsign, node |
|---|---|---|
| OLU (`olu.toml`) | 127.0.0.1:5198/5199 | N0CALL-R, 900001 |
| Far side (`asterisk/`) | 127.0.0.2:5198/5199 | N0CALL-L, 900002; app_rpt node 1999 |
| Capture peer (`elpeer.py`) | 127.0.0.3 | N0CALL, 900003 |
| Stranger (`elpeer.py`) | 127.0.0.4 | N0STRAY, not listed |

Audio goes from a USRP test station on OLU's bridge (S2) through both EchoLink nodes to a USRP
test station that is node 1999's radio (S1), and back. The speech is `interop/xcode/speech.py`'s;
`compare.py` scores what arrives.

Checks (each prints PASS or FAIL; the script exits non-zero on any FAIL):

1. The far side connects to OLU (its `o.conip 127.0.0.1` command); OLU lists it.
2. OLU connects to the far side (`POST /api/v1/echolink/ECHOLINK/connect`).
3. Speech from OLU's bridge reaches the far side (correlation at least 0.8).
4. Speech from the far side reaches OLU's bridge (correlation at least 0.8).
5. The far side's disconnect (BYE) drops it within 2 s.
6. Killing the far side drops it after the heartbeat timeout (`rtcp_timeout = 2`).
7. A caller not in the directory is refused with a BYE (after the 30 s it is held).

Between checks 2 and 7 the capture peer has the far side connect to it and then disconnect, and
keeps the two packets as `$OUT/far-sdes.bin` and `$OUT/far-bye.bin` (the packet tests' fixtures
in `crates/olu-echolink/tests/fixtures/` came from such a run). The captured connect packet's
name field (its tool item) is rewritten to neutral text of the same length. Logs are in `$OUT`.
