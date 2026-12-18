#!/usr/bin/env python3
"""Writes olu-dashboard.json, the Grafana dashboard for olud's Prometheus metrics.

Run after changing a panel: python3 packaging/grafana/make_dashboard.py
"""
import json
import os

DS = {"type": "prometheus", "uid": "${datasource}"}
SEL = 'instance=~"$instance"'
SYS = 'instance=~"$instance",system=~"$system"'
panels = []
y = 0


def target(expr, legend="", instant=False):
    t = {"datasource": DS, "expr": expr, "legendFormat": legend, "refId": chr(65 + target.n % 26)}
    target.n += 1
    if instant:
        t["instant"] = True
        t["range"] = False
    return t


target.n = 0


def row(title):
    global y
    panels.append({"type": "row", "title": title, "collapsed": False, "gridPos": {"h": 1, "w": 24, "x": 0, "y": y}, "panels": []})
    y += 1


def place(items, h):
    """Lays panels out left to right on one row; items are (width, panel)."""
    global y
    x = 0
    for w, p in items:
        p["gridPos"] = {"h": h, "w": w, "x": x, "y": y}
        p["id"] = len(panels) + 1
        p["datasource"] = DS
        panels.append(p)
        x += w
    y += h


def stat(title, targets, unit="none", mappings=None, thresholds=None, text_mode="auto", desc=""):
    return {
        "type": "stat",
        "title": title,
        "description": desc,
        "targets": targets,
        "fieldConfig": {
            "defaults": {
                "unit": unit,
                "mappings": mappings or [],
                "thresholds": thresholds or {"mode": "absolute", "steps": [{"color": "text", "value": None}]},
                "color": {"mode": "thresholds"},
            },
            "overrides": [],
        },
        "options": {"reduceOptions": {"calcs": ["lastNotNull"], "fields": "", "values": False}, "textMode": text_mode, "colorMode": "value", "graphMode": "none", "justifyMode": "auto", "orientation": "auto"},
    }


def ts(title, targets, unit="none", desc="", stack=False, minv=0):
    return {
        "type": "timeseries",
        "title": title,
        "description": desc,
        "targets": targets,
        "fieldConfig": {
            "defaults": {
                "unit": unit,
                "min": minv,
                "custom": {"drawStyle": "line", "lineWidth": 1, "fillOpacity": 10, "showPoints": "never", "stacking": {"mode": "normal" if stack else "none", "group": "A"}},
                "color": {"mode": "palette-classic"},
            },
            "overrides": [],
        },
        "options": {"legend": {"displayMode": "table", "placement": "right", "calcs": ["lastNotNull", "max"]}, "tooltip": {"mode": "multi", "sort": "desc"}},
    }


UPDOWN = [{"type": "value", "options": {"0": {"text": "down", "color": "red"}, "1": {"text": "up", "color": "green"}}}]
GREEN_RED = {"mode": "absolute", "steps": [{"color": "red", "value": None}, {"color": "green", "value": 1}]}
RATE = "[$__rate_interval]"

row("Overview")
place(
    [
        (3, stat("olud", [target(f"max(olu_up{{{SEL}}})")], mappings=UPDOWN, thresholds=GREEN_RED, desc="1 while olud answers the scrape.")),
        (3, stat("Version", [target(f"max by (version) (olu_up{{{SEL}}})", "{{version}}", instant=True)], text_mode="name")),
        (3, stat("Uptime", [target(f"max(olu_process_uptime_seconds{{{SEL}}})")], unit="s")),
        (5, stat("Systems up", [target(f"sum(olu_system_up{{{SEL}}})", "up"), target(f"count(olu_system_up{{{SEL}}})", "running")], text_mode="value_and_name", desc="Systems linked, listening or serving, of those running (disabled systems are not running).")),
        (5, stat("Streams on air", [target(f"sum(olu_calls_active{{{SEL}}})")], thresholds={"mode": "absolute", "steps": [{"color": "text", "value": None}, {"color": "green", "value": 1}]}, desc="Streams in progress. A call carried by a cross-mode bridge counts once as received and once per mode it is sent to (a D-STAR call bridged to M17 and YSF counts 3).")),
        (5, stat("Peers and clients", [target(f"sum(olu_system_peers{{{SEL}}})")], desc="DMR peers plus reflector clients, over all systems.")),
    ],
    4,
)

row("Systems")
st = {
    "type": "state-timeline",
    "title": "System state",
    "targets": [target(f"olu_system_up{{{SYS}}}", "{{system}}")],
    "fieldConfig": {"defaults": {"mappings": UPDOWN, "thresholds": GREEN_RED, "color": {"mode": "thresholds"}, "custom": {"fillOpacity": 80, "lineWidth": 0}}, "overrides": []},
    "options": {"showValue": "never", "mergeValues": True, "rowHeight": 0.8, "legend": {"showLegend": False}},
}
place([(12, st), (12, ts("Peers and clients", [target(f"olu_system_peers{{{SYS}}}", "{{system}}")]))], 8)
place(
    [
        (12, ts("Packets received", [target(f"rate(olu_system_rx_packets_total{{{SYS}}}{RATE})", "{{system}}")], unit="pps")),
        (12, ts("Packets sent", [target(f"rate(olu_system_tx_packets_total{{{SYS}}}{RATE})", "{{system}}")], unit="pps")),
    ],
    8,
)
place(
    [
        (12, ts("Packets dropped at the door", [target(f"rate(olu_system_dropped_denied_total{{{SYS}}}{RATE})", "{{system}} denied"), target(f"rate(olu_system_dropped_rate_limited_total{{{SYS}}}{RATE})", "{{system}} rate-limited"), target(f"rate(olu_system_dropped_malformed_total{{{SYS}}}{RATE})", "{{system}} malformed")], unit="pps", desc="Denied by a system's allow/deny list, over the per-source packet rate, or not parseable. A rise usually means a scan or a flood.")),
        (12, ts("Frames dropped, queue full", [target(f"rate(olu_system_dropped_queue_full_total{{{SYS}}}{RATE})", "{{system}}")], unit="pps", desc="A system could not keep up: should stay at zero.")),
    ],
    7,
)

row("Transcoders (cross-mode bridges)")
place(
    [
        (8, ts("Streams started", [target(f"increase(olu_xcode_streams_total{{{SEL}}}{RATE})", "{{bridge}}")])),
        (8, ts("Frames", [target(f"rate(olu_xcode_frames_in_total{{{SEL}}}{RATE})", "{{bridge}} in"), target(f"rate(olu_xcode_frames_out_total{{{SEL}}}{RATE})", "{{bridge}} out")], unit="short")),
        (8, ts("Codec time", [target(f"rate(olu_xcode_busy_microseconds_total{{{SEL}}}{RATE}) / 10000", "{{bridge}}")], unit="percent", desc="Share of one CPU core spent decoding and encoding.")),
    ],
    8,
)
place(
    [
        (8, ts("Longest frame", [target(f"olu_xcode_max_microseconds{{{SEL}}}", "{{bridge}}")], unit="µs", desc="Longest time spent on one input frame. A frame lasts 20 000 µs.")),
        (8, ts("Refused streams", [target(f"increase(olu_xcode_refused_total{{{SEL}}}{RATE})", "{{bridge}} refused"), target(f"increase(olu_xcode_over_capacity_total{{{SEL}}}{RATE})", "{{bridge}} over capacity")], desc="Refused: encrypted or data-only. Over capacity: max_streams reached.")),
        (8, ts("Codec errors", [target(f"rate(olu_xcode_codec_errors_total{{{SEL}}}{RATE})", "{{bridge}}")], unit="short")),
    ],
    7,
)

row("Codec devices")
place(
    [
        (6, stat("Device open", [target(f"olu_codec_device_open{{{SEL}}}", "{{device}}")], mappings=[{"type": "value", "options": {"0": {"text": "closed", "color": "red"}, "1": {"text": "open", "color": "green"}}}], thresholds=GREEN_RED, text_mode="value_and_name", desc="Hardware vocoders (DVSI). Empty without one.")),
        (9, ts("Device frames", [target(f"rate(olu_codec_device_frames_total{{{SEL}}}{RATE})", "{{device}}")], unit="short")),
        (9, ts("Device errors", [target(f"rate(olu_codec_device_errors_total{{{SEL}}}{RATE})", "{{device}}")], unit="short")),
    ],
    6,
)

row("olud process")
place(
    [
        (6, ts("CPU", [target(f"rate(olu_process_cpu_seconds_total{{{SEL}}}{RATE}) * 100", "{{instance}}")], unit="percent", desc="100 % is one core.")),
        (6, ts("Resident memory", [target(f"olu_process_resident_memory_bytes{{{SEL}}}", "{{instance}}")], unit="bytes")),
        (6, ts("Threads", [target(f"olu_process_threads{{{SEL}}}", "{{instance}}")])),
        (6, ts("Open files", [target(f"olu_process_open_fds{{{SEL}}}", "{{instance}}")])),
    ],
    7,
)

dash = {
    "__inputs": [{"name": "DS_PROMETHEUS", "label": "Prometheus", "type": "datasource", "pluginId": "prometheus", "pluginName": "Prometheus"}],
    "title": "OpenLink Universal",
    "uid": "openlink-universal",
    "description": "olud: systems, traffic, transcoders, codec devices and the process. Needs Prometheus scraping olud's /metrics.",
    "tags": ["openlink", "ham-radio"],
    "editable": True,
    "graphTooltip": 1,
    "refresh": "30s",
    "time": {"from": "now-6h", "to": "now"},
    "schemaVersion": 39,
    "version": 1,
    "templating": {
        "list": [
            {"name": "datasource", "label": "Prometheus", "type": "datasource", "query": "prometheus", "current": {}, "hide": 0},
            {"name": "instance", "label": "olud", "type": "query", "datasource": DS, "query": {"query": "label_values(olu_up, instance)", "refId": "I"}, "definition": "label_values(olu_up, instance)", "refresh": 2, "includeAll": True, "multi": True, "current": {"text": "All", "value": "$__all"}, "allValue": ".*"},
            {"name": "system", "label": "System", "type": "query", "datasource": DS, "query": {"query": 'label_values(olu_system_up{instance=~"$instance"}, system)', "refId": "S"}, "definition": 'label_values(olu_system_up{instance=~"$instance"}, system)', "refresh": 2, "includeAll": True, "multi": True, "current": {"text": "All", "value": "$__all"}, "allValue": ".*"},
        ]
    },
    "panels": panels,
}
out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "olu-dashboard.json")
with open(out, "w") as f:
    json.dump(dash, f, indent=2, ensure_ascii=False)
    f.write("\n")
print(f"wrote {out}: {len([p for p in panels if p['type'] != 'row'])} panels")
