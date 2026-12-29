# IPSC links (c-Bridge, Motorola)

IP Site Connect (IPSC) is how Motorola MOTOTRBO repeaters link to each other, and how a c-Bridge
links to other equipment and software. OLU speaks IPSC in both roles:

- **`ipsc-peer`** joins an IPSC network run by someone else: a c-Bridge, a Motorola repeater set
  up as IPSC master, or other IPSC software. This is the usual way to link to a network that runs
  a c-Bridge.
- **`ipsc-master`** runs an IPSC network here; c-Bridges, repeaters and IPSC software join it.

Voice on an IPSC system becomes ordinary DMR inside OLU, so an IPSC talkgroup goes in
`[[bridge]]` rules like any master, peer or OpenBridge link, and through cross-mode bridges to
D-STAR, YSF, AllStar and the rest.

## How an IPSC network works

Each IPSC network has one master and up to about fifteen peers. The master admits peers and
gives each one the list of members. Every member then registers with every other member, keeps
each one alive, and sends its own voice straight to all of them. So an OLU master does not
relay one peer's voice to the others; each peer already sent it to everyone.

Because members talk to each other directly, each needs a UDP port the others can reach. Only the
master needs a fixed address. A member behind NAT that the others cannot reach still hears the
master and anyone who can reach it, and the Systems page shows the members it has not registered
with.

Most IPSC networks are authenticated: every packet carries a hash made with a key that all
members share. The key is up to 40 hex digits, as programmed in the repeaters or the c-Bridge.

## Joining a c-Bridge (peer)

Ask the c-Bridge operator for:

- the master's address and UDP port (often 50000);
- the peer ID to use for your end;
- the key, if the network is authenticated;
- which slots and talkgroups they carry.

Give them your server's address and the local UDP port you choose. Then:

```toml
[[system]]
name = "CBRIDGE-1"
mode = "ipsc-peer"
listen = "0.0.0.0:50001"
master = "cbridge.example.net:50000"
peer_id = 312999
slots = "both"                  # "1", "2" or "both"
passphrase_file = "/etc/olu/secrets/cbridge1.key"   # the key, hex; leave out for none
```

Put the talkgroups in bridges as for any DMR system:

```toml
[[bridge]]
name = "STATEWIDE"
[[bridge.rule]]
system = "CBRIDGE-1"
ts = 1
tgid = 3134
active = true
timeout_secs = 0
timer_type = "NONE"
```

Open the local UDP port in the firewall for the master and every member of the network.

## Running an IPSC network (master)

```toml
[[system]]
name = "IPSC-NET"
mode = "ipsc-master"
listen = "0.0.0.0:50000"
peer_id = 312998
passphrase_env = "OLU_IPSC_KEY"
max_peers = 15
allowed_peers = [310001, 310002]   # leave out to admit anyone with the key
```

Give each c-Bridge or repeater this server's address, the port, the key, and a peer ID of its
own.

## Settings

| Setting | Roles | Default | Meaning |
|---|---|---|---|
| `peer_id` | both | (required) | This end's IPSC peer ID |
| `master` | peer | (required) | The IPSC master, `host:port` |
| `slots` | both | `"both"` | Slots linked: `"1"`, `"2"` or `"both"`. Voice on other slots is neither sent nor taken |
| `keepalive_secs` | both | 5 | How often registrations and keepalives go out |
| `max_missed` | both | 20 | Keepalives in a row unanswered before the master or a member is dropped. A master drops a peer after `keepalive_secs` × `max_missed` seconds without one |
| `max_peers` | master | 15 | Peers admitted at once |
| `allowed_peers` | master | (any) | Peer IDs that may join |
| `passphrase`, `passphrase_file`, `passphrase_env` | both | (none) | The key: 1-40 hex digits. Without one the network is not authenticated |

The web UI's IPSC page adds, edits and removes IPSC systems; a key typed there is kept in a file
only olud can read (`ipsc-NAME.<time>-<id>.key` in `global.data_dir`).

## What is carried

- Group and private voice calls on the linked slots, with the talker's ID, the talkgroup and the
  slot.
- Not carried: data calls, CSBK, repeater call monitoring, XNL/XCMP control. They are dropped.
- OLU sends the voice header three times at the start of a call, as Motorola equipment does, and
  a terminator at the end; a call that stops without one is ended after a second.

## Compatibility

Tested against the open IPSC reference implementation in both roles, with authentication: a
network of OLU and two other members, and voice both ways bit-exact (see `TEST_RESULTS.md`).
Outgoing voice packets are built from a recording of Motorola equipment, so the bytes whose
meaning is not publicly documented are the ones real equipment sends.

**Not yet tested against a real c-Bridge or Motorola repeater.** If you link one, please report
how it went.
