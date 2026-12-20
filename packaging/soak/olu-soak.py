#!/usr/bin/env python3
"""Soak test for a running olud: records its metrics now and then, and reports on them.

  olu-soak.py record [--url URL] [--token-file F] [--out CSV]   one sample (run from a timer)
  olu-soak.py report [--out CSV]                                what the samples show

A sample is one CSV row: the time, olud's uptime, memory, CPU, threads and open files, calls on
air, each system's state and peers, packets dropped and transcoder counters. The report gives
memory (resident and swap) growth per day (a fit over the samples after the first hour), restarts, CPU use, the
times each system was down, and dropped packets and codec errors over the run.
"""

import argparse
import csv
import json
import os
import re
import sys
import time
import urllib.request

URL = "http://127.0.0.1:8080/metrics"
OUT = "/var/log/olu-soak.csv"
FIELDS = ["time", "uptime_s", "rss_bytes", "swap_bytes", "cpu_s", "threads", "fds", "calls", "systems", "dropped", "xc_streams", "xc_frames_out", "xc_codec_errors", "xc_max_us"]
LINE = re.compile(r'^([a-z_]+)(?:\{(.*)\})?\s+(\S+)$')


def scrape(url, token):
    req = urllib.request.Request(url, headers={"Authorization": "Bearer " + token} if token else {})
    with urllib.request.urlopen(req, timeout=10) as r:
        text = r.read().decode()
    out = []
    for line in text.splitlines():
        m = LINE.match(line)
        if m:
            labels = dict(re.findall(r'(\w+)="([^"]*)"', m.group(2) or ""))
            out.append((m.group(1), labels, float(m.group(3))))
    return out


def total(ms, name):
    return sum(v for n, _, v in ms if n == name)


def record(a):
    token = open(a.token_file).read().strip() if a.token_file else ""
    row = {"time": int(time.time())}
    try:
        ms = scrape(a.url, token)
    except Exception as e:  # olud down: a row with only the time says so
        print(f"olu-soak: {a.url}: {e}", file=sys.stderr)
        ms = None
    if ms:
        systems = {}
        for n, l, v in ms:
            if n == "olu_system_up":
                systems.setdefault(l.get("system", "?"), [0, 0])[0] = int(v)
            if n == "olu_system_peers":
                systems.setdefault(l.get("system", "?"), [0, 0])[1] = int(v)
        dropped = sum(total(ms, n) for n in ("olu_system_dropped_malformed_total", "olu_system_dropped_filtered_total", "olu_system_dropped_queue_full_total", "olu_system_dropped_queue_closed_total", "olu_system_dropped_late_total", "olu_system_dropped_denied_total", "olu_system_dropped_rate_limited_total"))
        row.update(
            uptime_s=int(total(ms, "olu_process_uptime_seconds")),
            rss_bytes=int(total(ms, "olu_process_resident_memory_bytes")),
            swap_bytes=int(total(ms, "olu_process_swap_bytes")),
            cpu_s=round(total(ms, "olu_process_cpu_seconds_total"), 2),
            threads=int(total(ms, "olu_process_threads")),
            fds=int(total(ms, "olu_process_open_fds")),
            calls=int(total(ms, "olu_calls_active")),
            systems=json.dumps(systems, separators=(",", ":"), sort_keys=True),
            dropped=int(dropped),
            xc_streams=int(total(ms, "olu_xcode_streams_total")),
            xc_frames_out=int(total(ms, "olu_xcode_frames_out_total")),
            xc_codec_errors=int(total(ms, "olu_xcode_codec_errors_total")),
            xc_max_us=int(max([v for n, _, v in ms if n == "olu_xcode_max_microseconds"] or [0])),
        )
    new = not os.path.exists(a.out) or os.path.getsize(a.out) == 0
    with open(a.out, "a", newline="") as f:
        w = csv.DictWriter(f, FIELDS)
        if new:
            w.writeheader()
        w.writerow(row)
    return 0 if ms else 1


def slope(xs, ys):
    n = len(xs)
    if n < 2:
        return 0.0
    mx, my = sum(xs) / n, sum(ys) / n
    d = sum((x - mx) ** 2 for x in xs)
    return sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / d if d else 0.0


def report(a):
    rows = list(csv.DictReader(open(a.out)))
    if not rows:
        print("no samples yet")
        return 1
    up = [r for r in rows if r["uptime_s"]]
    t0, t1 = int(rows[0]["time"]), int(rows[-1]["time"])
    print(f"samples: {len(rows)} over {(t1 - t0) / 3600:.1f} h ({time.strftime('%Y-%m-%d %H:%M', time.localtime(t0))} to {time.strftime('%Y-%m-%d %H:%M', time.localtime(t1))})")
    print(f"olud not answering: {len(rows) - len(up)} samples")
    # Restarts: uptime went down. Each run is reported on separately.
    runs, cur = [], []
    for r in up:
        if cur and int(r["uptime_s"]) < int(cur[-1]["uptime_s"]):
            runs.append(cur)
            cur = []
        cur.append(r)
    if cur:
        runs.append(cur)
    print(f"restarts: {len(runs) - 1}")
    for i, run in enumerate(runs, 1):
        a0, a1 = run[0], run[-1]
        hrs = (int(a1["time"]) - int(a0["time"])) / 3600
        settled = [r for r in run if int(r["uptime_s"]) >= 3600] or run
        xs = [int(r["time"]) / 86400 for r in settled]
        # With swap: a leak pushed out to swap does not show in resident memory.
        swap = [int(r.get("swap_bytes") or 0) / 2**20 for r in settled]
        rss = [int(r["rss_bytes"]) / 2**20 + s for r, s in zip(settled, swap)]
        cpu = (float(a1["cpu_s"]) - float(a0["cpu_s"])) / max(1, int(a1["time"]) - int(a0["time"])) * 100
        print(f"\nrun {i}: {hrs:.1f} h")
        print(f"  memory: {min(rss):.0f}-{max(rss):.0f} MB, growth {slope(xs, rss):+.1f} MB/day, of it in swap at most {max(swap):.0f} MB (after the first hour)")
        print(f"  cpu: {cpu:.2f}% of a core on average")
        print(f"  threads: {min(int(r['threads']) for r in run)}-{max(int(r['threads']) for r in run)}, open files: {min(int(r['fds']) for r in run)}-{max(int(r['fds']) for r in run)}")
        print(f"  dropped packets: {int(a1['dropped']) - int(a0['dropped'])}; transcoded streams: {int(a1['xc_streams']) - int(a0['xc_streams'])}, codec errors: {int(a1['xc_codec_errors']) - int(a0['xc_codec_errors'])}, slowest frame: {max(int(r['xc_max_us']) for r in run)} us")
        down = {}
        for r in run:
            for s, (ok, _) in json.loads(r["systems"]).items():
                down.setdefault(s, 0)
                down[s] += 0 if ok else 1
        print("  samples with a system down: " + (", ".join(f"{s} {n}" for s, n in sorted(down.items())) or "none"))
    return 0


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("command", choices=["record", "report"])
    p.add_argument("--url", default=URL)
    p.add_argument("--token-file")
    p.add_argument("--out", default=OUT)
    a = p.parse_args()
    return record(a) if a.command == "record" else report(a)


if __name__ == "__main__":
    sys.exit(main())
