# HBLink3 parity checklist

Reference: HBLink-org/hblink3 @ 1db27305c290. Statuses: ✅ implemented and tested,
🟡 partial, ❌ not yet, ➖ intentionally different.

| Feature | HBLink3 | OLU | Notes |
|---|---|---|---|
| Homebrew master: RPTL/RPTK/RPTC login, SHA-256 challenge | ✅ | ✅ | sim + loopback tests |
| Master: RPTPING/MSTPONG, timeout after PING_TIME×MAX_MISSED | ✅ | ✅ | |
| Master: RPTCL, MSTCL on shutdown | ✅ | ✅ | |
| Master: RPTO options stored and ACKed | ✅ | ✅ | options not yet acted on (as HBLink3) |
| Master: REPEAT to other peers | ✅ | ✅ | OLU repeats only to fully connected peers |
| Master: MAX_PEERS, REG_ACL | ✅ | ✅ | |
| Master: source address pinned per peer | ✅ | ✅ | OLU also refuses re-login of a connected ID from a new address |
| Master: DMRA talker alias | 🟡 (crashes: undefined `_rf_src`) | 🟡 | parsed and ignored safely |
| Peer: login → auth → config → options → connected, LOOSE | ✅ | ✅ | |
| Peer: ping/pong, reconnect after MAX_MISSED | ✅ | ✅ | |
| XLXPEER module selection | ✅ | ❌ | imported as plain peer with a note |
| OpenBridge HMAC-SHA1, NETWORK_ID, TARGET_SOCK check | ✅ | ✅ | HMAC vector checked against Python stdlib; passphrase cut to 20 bytes as HBLink3 does |
| OpenBridge BOTH_SLOTS / slot-1 rule | ✅ | ✅ | |
| GLOBAL + system SUB/TG ACLs, log once per stream | ✅ | ✅ | |
| Conference bridges: TS/TGID match, ACTIVE | ✅ | ✅ | |
| TG and slot rewriting with full + embedded LC regeneration | ✅ | ✅ | byte-exact vs MMDVMHost; interop with HBLink3 both ways |
| Contention: 4 rules, GROUP_HANGTIME, STREAM_TO 360 ms | ✅ | ✅ | |
| ON/OFF/RESET triggers, TO_TYPE ON/OFF timers | ✅ | ✅ | timers in seconds (migration converts minutes) |
| Stale stream trimmer (5 s) | ✅ | ✅ | |
| Unit calls: UNIT list, UNIT_MAP | ✅ | ✅ | |
| Loop prevention across networks | ➖ none | ✅ | OLU stream-ID guard; first arrival wins (`DuplicateDropped`) — seen working against HBLink3 |
| Same system on two bridges gets a frame once | ➖ may duplicate | ✅ | |
| Reports socket (TCP, pickle) | ✅ | ➖ | replaced by the REST API, WebSocket events and Prometheus metrics |
| Alias download (RadioID) | ✅ | ✅ | `global.callsign_lookup`: callsigns and names for DMR IDs from RadioID.net, refreshed daily |
| Playback / parrot (separate `playback.py` master) | ✅ | ✅ | built in: `mode = "echo"`; the importer turns a peer to a local parrot into one |
| EXPORT_AMBE | ✅ | ❌ | dropped by the importer with a note |
| Weather alerts | ➖ none | ✅ | built in: `mode = "weather"` (NWS alerts read aloud on talkgroups) |
| hblink.cfg import | — | ✅ | `olud import-hblink`; `--secrets-dir` writes passphrases to 0600 files |
| rules.py import (BRIDGES, UNIT) without executing Python | — | ✅ | |
| Config reload | ❌ | ✅ | API, SIGHUP (only the systems a change touches restart) |

HBLink3 defects found and not copied: the `DMRA` handler references undefined `_rf_src`, and uses
`self._peers[_peer_id]` without a membership check. An empty ACL string makes `acl_build` return a set of two
ints instead of a range tuple.
