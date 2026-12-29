# Integrations: Prometheus and Grafana, Home Assistant, Node-RED

Everything here goes through olud's management API (`[api]` in the configuration). The API is
described in `/api/v1/openapi.json`, and `SECURITY.md` covers roles, tokens and TLS.

## Tokens

Each integration should have its own API token with the lowest role it needs: `readonly` to read,
`operator` to enable or disable systems or reload the configuration. Create tokens in the web UI
(Users), in `olu-tui` (Users, `a` with API tokens selected), or from the shell:

```sh
olud user token grafana --role readonly --config olu.toml
olud user token homeassistant-control --role operator --config olu.toml
```

The token is printed once; olud keeps only its hash. Send it as `Authorization: Bearer olt_...`.
A token made with `olud user` is picked up when olud next starts. One made in the web UI or
`olu-tui` works at once. Revoke a token there or with `olud user revoke NAME`.

olud's API listens on `127.0.0.1:8080` by default. To reach it from another machine, set
`[api] listen`, and use TLS (`tls_cert`, `tls_key`) on any network you do not control.

## Prometheus and Grafana

olud serves Prometheus metrics at `/metrics`. Reading them needs a readonly token, unless
`[api] metrics_public = true`.

- `packaging/prometheus/olu.yml`: a scrape job that reads the token from a file.
- `packaging/grafana/olu-dashboard.json`: a Grafana dashboard. Import it (Dashboards → New → Import)
  and choose your Prometheus data source. `packaging/grafana/make_dashboard.py` regenerates it.

The dashboard has these sections:

- **Overview:** whether olud is up, its version and uptime, systems up of those running, streams
  on air, and the number of peers and clients.
- **Systems:** each system's state over time, peers and clients, packets per second each way, and
  dropped packets (malformed, or queue full).
- **Transcoders:** streams and frames per cross-mode bridge, the share of a CPU core spent on
  codecs, the longest time spent on one frame, refused streams (encrypted, data-only, or over
  `max_streams`) and codec errors.
- **Codec devices:** DVSI devices open, frames and errors. These panels are empty without one.
- **olud process:** CPU, memory, threads and open files.

Variables pick the olud instance (when Prometheus scrapes several) and the systems.

"Streams on air" counts each leg of a call. A D-STAR call carried by a cross-mode bridge to M17
and YSF counts as 3: the one received and the two sent.

The metrics:

| Metric | Labels | |
|---|---|---|
| `olu_up` | `version` | 1 while olud answers |
| `olu_system_up` | `system`, `mode` | 1 if linked, listening or serving |
| `olu_system_rx_packets_total`, `olu_system_tx_packets_total` | `system`, `mode` | packets |
| `olu_system_dropped_malformed_total`, `olu_system_dropped_queue_full_total` | `system`, `mode` | drops |
| `olu_system_dropped_filtered_total` | `system`, `mode` | OpenBridge frames refused by talkgroup, subscriber or slot rules |
| `olu_system_dropped_queue_closed_total` | `system`, `mode` | frames for a receiver that had stopped |
| `olu_system_dropped_late_total` | `system`, `mode` | cross bridges: audio skipped after waiting over 500 ms |
| `olu_system_dropped_denied_total`, `olu_system_dropped_rate_limited_total` | `system`, `mode` | packets refused by the allow/deny list or over the per-source rate |
| `olu_system_peers` | `system` | DMR peers or reflector clients |
| `olu_calls_active` | | streams in progress |
| `olu_xcode_streams_total`, `_frames_in_total`, `_frames_out_total`, `_codec_errors_total`, `_refused_total`, `_over_capacity_total`, `_busy_microseconds_total`, `olu_xcode_max_microseconds` | `bridge` | cross-mode bridges |
| `olu_codec_device_open`, `_frames_total`, `_errors_total` | `device` | hardware vocoders |
| `olu_process_uptime_seconds`, `_cpu_seconds_total`, `_resident_memory_bytes`, `_swap_bytes`, `_threads`, `_open_fds` | | olud itself (CPU, memory, threads and files on Linux only) |

## Home Assistant

`packaging/home-assistant/olu.yaml` is a Home Assistant package. To install it:

1. Copy it to `config/packages/`. Enable packages in `configuration.yaml` if they are not already:
   ```yaml
   homeassistant:
     packages: !include_dir_named packages
   ```
2. Replace `olu.example.net:8080` with olud's API address.
3. Put the tokens in `secrets.yaml`, including the word `Bearer`:
   ```yaml
   olu_auth: "Bearer olt_..."          # readonly
   olu_control_auth: "Bearer olt_..."  # operator: only rest_command needs it
   ```

It provides:

- Sensors:
  - **OLU systems up**: the number of enabled systems that are up.
  - **OLU systems not up**: their names, or `none`.
  - **OLU streams on air**: the number of streams.
  - **OLU talking**: the callsigns on air, or `nobody`.
  - **OLU last heard**: the newest call, such as `N0CALL on DSTAR-HUB`.
- A connectivity binary sensor for one system. Copy it for each system you want, changing the
  name in `selectattr('name', 'eq', 'M17-HUB')`.
- `rest_command.olu_system_enabled`, which takes `system` and `enabled`. Two example scripts use
  it to switch `LOCAL2` off and on.

The sensors poll every 5 to 15 seconds. Home Assistant has no WebSocket client for arbitrary
services, so for call-by-call events use Node-RED (below), which can pass them on to Home
Assistant.

An example automation, which notifies you when a system stays down:

```yaml
automation:
  - alias: "OLU system down"
    triggers:
      - trigger: state
        entity_id: binary_sensor.olu_m17_hub
        to: "off"
        for: "00:02:00"
    actions:
      - action: notify.notify
        data:
          message: "OpenLink: M17-HUB has been down for 2 minutes"
```

## Node-RED

Import `packaging/node-red/olu-flow.json` (Menu → Import). `packaging/node-red/make_flow.py`
regenerates it. The flow takes its settings from Node-RED's environment, so the flow file holds
no tokens or addresses. Set these, for example in `settings.js` (`process.env.X = ...`) or the
service's environment:

| Variable | Example |
|---|---|
| `OLU_URL` | `http://olu.example.net:8080` |
| `OLU_TOKEN` | a readonly token, also sent for the events |
| `OLU_CONTROL_TOKEN` | an operator token (only for the enable/disable injects) |
| `OLU_EVENTS_URL` | `ws://olu.example.net:8080/api/v1/events` (`wss://` with TLS) |

The flow has four parts:

1. **Systems** (every 15 s): `{ up, running, down: [names] }`, also kept in the flow context as
   `systems`.
2. **On air** (every 15 s): one entry per stream (`from`, `system`, `mode`, `where`), kept as
   `onair`.
3. **Events:** `/api/v1/events` over a WebSocket. Each call start and end gives
   `{ event, from, to, system, mode, where, seconds }`, kept as `lastcall`. The stream also
   carries `systems` (every 2 s, when something changed), `config` (after a change), `log`, and,
   for admin tokens, `audit` events.
4. **Control:** injects that disable and enable `LOCAL2`, through
   `PUT /api/v1/systems/{name}/enabled`. Change the name, or send
   `msg.payload = { system, enabled }` from your own nodes.

`/api/v1/events` takes the token in the header `Authorization: Bearer TOKEN`, as the rest of the API
does. The flow sends it that way, which needs a Node-RED whose WebSocket client node has headers. A
token in the address (`?token=`), as in the flow of 1.1.0-beta.1 and earlier, is refused with an
explanation: addresses end up in proxy logs. Import the new flow, take the token out of
`OLU_EVENTS_URL`, and replace a token that was used that way. olud closes the stream when the token is
revoked. It refuses a browser connection from another site (the `Origin` header must match), which
does not affect Node-RED.

## What has been tested

On 2026-12-09, against a running olud with D-STAR calls sent into it, on 127.0.0.1:

- **Prometheus** (latest image) scraped `/metrics` with a readonly token from a file.
- **Grafana 13.0.2** imported the dashboard. Every panel query ran through Grafana and returned
  data, including the transcoder panels during cross-mode calls. The codec-device panels were
  empty, as expected without a DVSI device. A unit test checks that the dashboard uses only
  metrics olud exports.
- **Node-RED** (latest image) ran the flow as shipped:
  - the polls stored the systems and on-air data;
  - the WebSocket delivered call start and end with the call's length;
  - the injects disabled and re-enabled a system, recorded in olud's audit log under the token's name;
  - on 2026-12-29, Node-RED 5.0.12 opened the event stream with the token in the header.
- **Home Assistant** itself was not run. The package's templates were rendered with Jinja2 (the
  engine Home Assistant uses) against olud's live answers, and the `rest_command` request was sent
  exactly as rendered. Both changed the system as intended, and a readonly token was refused.

## XLX directory (call home)

To list the reflector in the XLX directory, from which hotspots get their XLX host lists:

```toml
[global]
data_dir = "/var/lib/olu"

[xlx_callhome]
reflector = "XLX999"                  # XLX + three letters or digits, not already taken
dashboard_url = "https://dmr.example.org"
country = "USA"
comment = "Linked system"             # up to 100 characters
# override_ip = "203.0.113.7"         # only if the report leaves from another address
# push_secs = 600                     # 300 or more
```

olud reports at start and then every `push_secs`. The first report claims the name with a random
hash saved as `xlx-callhome.hash` in `data_dir`. Every later report must carry the same hash, so
back that file up: without it the name cannot be updated. Changes to this section apply with
the rest of the configuration (the next report uses them); removing it stops the reports.

Being listed only publishes the address. Hotspots that pick the reflector connect with the
protocols they use for XLX (D-STAR DCS/DExtra/DPlus, and DMR to port 62030 with the XLX
password); OLU answers those as its own D-STAR reflectors and DMR masters do.

