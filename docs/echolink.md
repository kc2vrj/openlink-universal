# EchoLink node

An `echolink` system makes the server an EchoLink node. EchoLink stations connect in with their
own clients, and the node links out to other nodes and conferences. Everyone linked hears the
others, and the node joins one analog bridge, so the same conversation reaches the USRP and
AllStar systems in that bridge.

## Setting one up

1. Register the node's callsign with EchoLink and have it validated. The callsign ends in `-L`
   (a link) or `-R` (a repeater), or is a conference name between asterisks, `*NAME*`. The
   directory servers refuse a node that is not validated, and the node does not become reachable.
2. Give the node its EchoLink password. The simplest way: type it on the EchoLink page. The server
   keeps it in `echolink-<NAME>.<time>-<id>.pass` (mode 0600) in `global.data_dir` (or beside the
   configuration), never in `olu.toml`, and never shows it again. Or keep it in a file yourself
   and name it with `passphrase_file` (`passphrase` and `passphrase_env` also work).
3. Add the system, on the EchoLink page (**+ New EchoLink node**) or in `olu.toml`:

   ```toml
   [[system]]
   name = "ECHOLINK"
   mode = "echolink"
   callsign = "N0CALL-L"
   passphrase_file = "/etc/olu/secrets/echolink-ECHOLINK.pass"
   sysop_name = "Example Sysop"
   location = "Anytown, ST"
   email = "sysop@example.org"
   # max_stations = 20          # most stations at once
   # allow_calls = []           # only these callsigns may connect (empty: any)
   # deny_calls = ["W9XYZ-L"]   # these never may
   # links = ["123456", "N0CALL-R", "*CONF*"]   # keep these linked
   # welcome = "Welcome to the node"            # sent to a station when it connects
   # servers = ["naeast.echolink.org", "nasouth.echolink.org"]   # directory servers, tried in turn (omit: the standard four)
   # rtcp_timeout = 10          # drop a station after this many missed 10 s heartbeats
   ```

4. Put the node in **one** analog bridge, as a member of an `[[analog_bridge]]`. `olud check`
   refuses a node that is in two bridges.
5. Open the firewall (see Ports). The directory lists the node a few seconds after it logs in.

## Settings

| Key | Meaning |
|---|---|
| `callsign` | the node's registered callsign: 3 to 8 letters or digits, then `-L` (link) or `-R` (repeater), as a node is expected to have; a bare callsign is also accepted. A conference is `*NAME*` |
| `passphrase_file` | the EchoLink password (or `passphrase`, `passphrase_env`); required |
| `sysop_name`, `location`, `email` | shown to stations that connect, and listed in the directory; no control characters |
| `max_stations` | most stations connected at once (default 20) |
| `allow_calls` | only these callsigns may connect; empty means anyone the directory knows |
| `deny_calls` | these callsigns never may |
| `links` | nodes (callsign or node number) and conferences to keep a link to; redialled when they drop. Not the node itself; a link that turns out to be a personal station is not dialled |
| `welcome` | one line of text sent to a station when it connects; no control characters |
| `servers` | directory server names, tried in turn; omit it to use the standard four (it cannot be empty) |
| `rtcp_timeout` | a station is dropped after this many missed 10 s heartbeats (default 10) |
| `listen` | optional; defaults to `0.0.0.0:5198`, and the port must be 5198. The control port is the same address on 5199 |

`allow` and `deny` keep their usual meaning on every system (source addresses), so the callsign
lists are named `allow_calls` and `deny_calls` here.

Only stations the directory lists are accepted. A caller that is not listed yet (it may have
logged in seconds ago) is held for up to 30 seconds while the node asks the directory for changes:
it is let in as soon as it is listed, and refused if it is not. Each station is checked against `allow_calls` and `deny_calls` and against `max_stations`. A refused
caller is answered (and logged) at most once every 10 seconds per address.

Stations are told apart by their address, so there is one station per address. Phone apps often
connect through relays, where several users share one: the first to connect keeps its place, and
another caller from the same address waits until that one leaves or has been silent for 25 seconds.
## The web page

The **EchoLink** page shows the node's callsign and number, whether it is logged in to a
directory server (and since when), voice packet counts, who is talking and who was last heard,
its bridge, the kept links, and a table of connected stations (callsign, name, node, direction,
time connected, talking).

- *Connect* links out to a node number, a callsign or a conference. *Keep linked* also saves it
  in `links`, so it is redialled after restarts and drops. A pin on a station keeps or stops
  keeping a link; *Disconnect* drops a station (and stops keeping it).
- *Edit* changes the settings above. The password field is write-only: it shows only whether a
  password is set, and leaving it empty keeps the current one.
- Changing the settings restarts the node and stations reconnect; changing only the kept links
  does not.

Operators can start and stop the node; admins can connect, disconnect, keep, add, edit, rename and
remove it. The same actions are in the REST API under `/api/v1/echolink`.

## Loops

A station that reaches the server twice would hear itself. The node drops a station that is
already linked through another system here, for example one that is also a linked node of an
AllStar hub on this server (it looks for the EchoLink node number in the hub nodes' link lists),
and tells it where it is already linked. A kept link to such a station is not dialled while
that lasts.

## Ports

| Port | Direction | Use |
|---|---|---|
| 5198/udp | in and out | voice |
| 5199/udp | in and out | control: connect, heartbeat, disconnect |
| 5200/tcp | out | the directory servers |

The ports are fixed by the protocol, so a server runs **one** EchoLink system, and no other
system may use 5199. Both UDP ports must be reachable from the internet: stations connect from
any address. With `packaging/systemd/olu-ufw.py` installed (`packaging/systemd/README.ufw.md`),
an `echolink` system gets rules for both 5198/udp and 5199/udp.

## Limits

- One EchoLink system per server; the node carries one bridge.
- Voice is exchanged as GSM, the format EchoLink uses on the wire.
- The callsign must be registered and validated with EchoLink. A node without a valid
  registration is not listed and cannot be reached by name.
- A refused directory login (a wrong password) is retried after 20 s, then after twice as long
  each time, up to 15 minutes; a server that cannot be reached is retried every 20 s.
- Not included: a radio interface, DTMF commands from linked stations, and the EchoLink proxy.

## Testing

`interop/echolink/` runs the node against a reference EchoLink node in a network namespace with
only loopback (no real directory servers are contacted). It checks connections both ways, speech
both ways, a clean disconnect, a heartbeat timeout and the refusal of an unlisted caller. See its
README.
