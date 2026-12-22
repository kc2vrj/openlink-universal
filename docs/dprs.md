# D-PRS with OpenLink Universal

OpenLink can send positions from a directly connected D-STAR, M17, YSF, DMR or NXDN RF
gateway to APRS-IS, and show them on the map of its Weather page.

- D-STAR: stations select GPS-A (also called D-PRS or DV-A) in their radio. This gate accepts
  uncompressed position reports. Checked with one real radio.
- M17: stations send GNSS position data in the META field, in the layout of version 2 of the M17
  specification. OpenLink writes the APRS report, with course, speed and altitude when the
  station sends them.

- YSF: radios send their position in the data channel of V/D voice calls (GPS on, in the
  radio's settings). The layout is known from other programs, not from a published specification.
  It has been checked with one real radio, in V/D mode 1. VW (voice wide) calls carry no position.
- DMR: radios that send GPS in the embedded signalling of voice calls (GPS Info, ETSI TS 102
  361-2). Checked with one real radio, which sent its position once, about 7 s into the call:
  short calls may carry none. Positions off by more than 2 km are not used. Positions sent as data calls (LRRP and
  other makers' formats) are not read. They follow ordinary DMR rules, so give their talkgroup its
  own bridge to pass them on.
- NXDN: radios that send their position as a short data call (Icom's NMEA `$GxRMC` layout and
  Kenwood's binary layouts), from gateways linked to an NXDN reflector. The layouts follow other
  gateways' code; no real radio has been tried here. NXDN IDs are not DMR IDs: with an NXDN
  system, `global.callsign_lookup` also downloads RadioID.net's NXDN ID list (about 1 MB, daily)
  into `global.data_dir`, and a sender whose ID is not on it is not shown. P25 positions are not
  read: the P25 reflector link carries voice only.

Same-mode bridges still carry the original data.

## Configure a source

Set up a D-STAR, M17, YSF or NXDN reflector or a DMR master in OpenLink, then add a block like this to the configuration.
Use your own APRS-IS login and passcode, and make the passcode file readable by the daemon.
The file should contain the passcode on one line.

```toml
[global.dprs]
server = "rotate.aprs2.net:14580"
login = "N0CALL-10"
passcode_file = "/var/lib/olu/secrets/aprs-is.pass"

[[global.dprs.source]]
system = "DSTAR-LOCAL"
modules = "A"
address = "192.0.2.10"
peer = "N0RPT"
stations = ["N0CALL"]
```

A YSF reflector or DMR master has no modules: leave `modules` out. For DMR, also turn on
`callsign_lookup` under `[global]`, since a DMR radio sends only its ID. `stations` still lists
callsigns, and a radio ID missing from the user list is not reported.

- `system` is the receiving OpenLink reflector or master. `address` is the UDP source IP of the
  direct RF gateway, and `peer` is the callsign it links with. Prefer a private or protected
  network for that link.
- `stations` lists the radio callsigns that have opted in, without an SSID or module letter.
  For D-STAR, OpenLink checks that the GPS-A sender matches the MY callsign. An M17 station
  appears on APRS under the callsign it transmits, with its SSID if it sends one. Add source tables
  for additional gateways or modules.
- To report every station that sends a position, use `stations = ["*"]`. `address` and `peer` can
  be left out to take any gateway linked to the system. Radios still set to N0CALL are skipped.
  Tell your users, since their positions become public. Anyone can link to an open reflector, so a
  position there, and the callsign with it, may be made up; a DMR master at least needs its
  passphrase.
- A source should carry directly heard RF and have only one APRS-IS gate. Leave remote
  reflector links and gateways that already publish the same traffic out of the source list.
- APRS-IS publication makes the positions available to other APRS-IS users. OpenLink does
  not put coordinates in its call history, event stream or public pages, unless `public_map`
  (below) puts the map's stations on the public dashboard.

## Show stations on the map

With `show_on_map = true` under `[global.dprs]`, the Weather page's map also shows the listed
stations, each where it last reported, for an hour. Only logged-in users see them
(`GET /api/v1/positions`); without `api.users_file` nobody does. Add `public_map = true` to
show them to guests of the public dashboard (`api.public_dashboard`) as well: anyone who can
open the dashboard then sees where the stations are. Positions are kept in memory
and cleared when the D-PRS settings change. The map shows only positions from
the configured sources, and still shows them while APRS-IS cannot be reached.

To use the map without APRS-IS, leave out `server`, `login` and `passcode_file`. No account is
needed and nothing is sent anywhere.

## Applying it

Run `olud check --config /path/to/olu.toml` before applying the settings. Configuration without
`[global.dprs]` leaves the gate off. Applying global D-PRS changes restarts the engine. Restart
the service after replacing the passcode file. Remove a D-PRS source before deleting its
reflector or removing a module the source uses.

The gate connects when it has a position to send, waits for a verified APRS-IS login, and
adds the qAR path. It forwards at most one report per transmission, limits reports
from the same APRS sender to one per 30 seconds, and suppresses identical repeats for
60 seconds across all configured sources. It drops RF-only and already-gated packets.

[APRS-IS D-PRS guidance](https://www.aprs-is.net/dprs.aspx) ·
[JARL D-STAR technical standard, sections 6.1 and 6.8](https://www.jarl.org/English/7_dstar/STD7_0_E.pdf)
