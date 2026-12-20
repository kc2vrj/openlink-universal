# D-PRS with OpenLink Universal

OpenLink can send positions from a directly connected D-STAR or M17 RF gateway to APRS-IS.

- D-STAR: stations select GPS-A (also called D-PRS or DV-A) in their radio. This gate accepts
  uncompressed position reports.
- M17: stations send GNSS position data in the META field, in the layout of version 2 of the M17
  specification. OpenLink writes the APRS report, with course, speed and altitude when the
  station sends them.

Same-mode bridges still carry the original data. Other modes' positions are not sent.

## Configure a source

Set up a D-STAR or M17 reflector in OpenLink, then add a block like this to the configuration.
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

- `system` is the receiving OpenLink reflector. `address` is the UDP source IP of the
  direct RF gateway, and `peer` is the callsign it links with. Prefer a private or protected
  network for that link.
- `stations` lists the radio callsigns that have opted in, without an SSID or module letter.
  For D-STAR, OpenLink checks that the GPS-A sender matches the MY callsign. An M17 station
  appears on APRS under the callsign it transmits, with its SSID if it sends one. Add source tables
  for additional gateways or modules.
- A source should carry directly heard RF and have only one APRS-IS gate. Leave remote
  reflector links and gateways that already publish the same traffic out of the source list.
- APRS-IS publication makes the positions available to other APRS-IS users. OpenLink does
  not put coordinates in its dashboard, call history or event stream.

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
