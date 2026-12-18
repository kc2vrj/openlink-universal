#!/usr/bin/env bash
# Load test against the design targets, on loopback: SYSTEMS Homebrew masters with PEERS
# repeaters each (500 endpoints by default), one bridge per pair of neighbouring systems (100
# rooms), and STREAMS group calls in real time at once (50), each heard by 2 * PEERS - 1 peers.
# Reports login time, loss, routing latency (send to arrival, so including the generator's own
# scheduling) and olud's CPU and memory before, during and after.
# XCODE=N (at most 26) also transcodes the first N calls: a cross bridge takes each call's
# talkgroup into a module of a D-STAR reflector on the same olud (AMBE+2 decoded, D-STAR AMBE
# encoded, 20 ms of audio at a time), and the transcoder's time per frame is reported.
#   [SYSTEMS=100] [PEERS=5] [STREAMS=50] [SECS=120] [XCODE=0] [BASE=42000] [OUT=dir] \
#   [OLU_TCD_LIB=/path/libolu_tcd.so] [OLUD=path/to/olud, default this build] interop/load/run.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
SYSTEMS=${SYSTEMS:-100} PEERS=${PEERS:-5} STREAMS=${STREAMS:-50} SECS=${SECS:-120} BASE=${BASE:-42000} XCODE=${XCODE:-0}
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud -p olu-dmr --example dmr_load --bin olud
cfg="$OUT/load.toml"
{
  echo 'version = 1'
  echo '[global]'
  echo 'max_pps_per_source = 0   # every generated peer shares 127.0.0.1'
  echo '[api]'
  echo "listen = \"127.0.0.1:$((BASE - 1))\""
  echo 'metrics_public = true'
  if [ -n "${OLU_TCD_LIB:-}" ]; then printf '[codecs]\ntcd_library = "%s"\n' "$OLU_TCD_LIB"; fi
  for s in $(seq 0 $((SYSTEMS - 1))); do
    printf '[[system]]\nname = "M%03d"\nmode = "master"\nlisten = "127.0.0.1:%d"\npassphrase = "load"\nmax_peers = %d\nrepeat = true\n' "$s" $((BASE + s)) $((PEERS + 2))
  done
  if [ "$XCODE" -gt 0 ]; then
    mods=$(echo ABCDEFGHIJKLMNOPQRSTUVWXYZ | cut -c1-"$XCODE")
    printf '[[system]]\nname = "XRF-LOAD"\nmode = "dstar-reflector"\nprotocol = "dextra"\nlisten = "127.0.0.1:%d"\ncallsign = "XRF999"\nmodules = "%s"\n' $((BASE - 2)) "$mods"
    for j in $(seq 0 $((XCODE - 1))); do
      printf '[[cross_bridge]]\nname = "X%02d"\nmembers = ["bridge:R%03d:%d", "XRF-LOAD:%s"]\n' "$j" $((2 * j)) $((1000 + 2 * j)) "$(echo "$mods" | cut -c$((j + 1)))"
    done
  fi
  for s in $(seq 0 $((SYSTEMS - 1))); do
    n=$(( (s + 1) % SYSTEMS ))
    printf '[[bridge]]\nname = "R%03d"\n' "$s"
    for m in "$s" "$n"; do
      printf '[[bridge.rule]]\nsystem = "M%03d"\nts = 2\ntgid = %d\nactive = true\ntimeout_secs = 0\ntimer_type = "NONE"\n' "$m" $((1000 + s))
    done
  done
} > "$cfg"
OLUD=${OLUD:-target/release/olud}
"$OLUD" check -c "$cfg" >&2
"$OLUD" run -c "$cfg" > "$OUT/olud.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
timeout 30 bash -c "until curl -sf http://127.0.0.1:$((BASE - 1))/api/v1/health >/dev/null; do sleep 0.2; done"
tick=$(getconf CLK_TCK)
sample() { # label: RSS in MB and CPU seconds so far
  read -r ut st < <(awk '{print $14, $15}' "/proc/$pid/stat")
  echo "$1 $(awk '/VmRSS/{printf "%.1f", $2/1024}' "/proc/$pid/status") $(awk -v t=$((ut + st)) -v k="$tick" 'BEGIN{printf "%.2f", t / k}')"
}
sample idle > "$OUT/samples"
( while kill -0 $pid 2>/dev/null; do sample run >> "$OUT/samples"; sleep 5; done ) &
sampler=$!
target/release/examples/dmr_load 127.0.0.1 "$BASE" "$SYSTEMS" "$PEERS" "$STREAMS" "$SECS" load > "$OUT/result.json"
kill $sampler 2>/dev/null || true
sleep 3
sample after >> "$OUT/samples"
curl -s "http://127.0.0.1:$((BASE - 1))/metrics" | grep '^olu_xcode_' > "$OUT/xcode.prom" || true
python3 - "$OUT" "$SECS" <<'PY'
import json, sys
out, secs = sys.argv[1], int(sys.argv[2])
r = json.load(open(f"{out}/result.json"))
s = [l.split() for l in open(f"{out}/samples")]
idle, after = s[0], s[-1]
run = [x for x in s if x[0] == "run"]
peak = max(float(x[1]) for x in s)
# CPU over the calls: the samples taken while the generator ran, first to last
cpu = (float(run[-1][2]) - float(run[0][2])) / max(1, 5 * (len(run) - 1)) * 100 if len(run) > 1 else 0
l = r["lat_us"]
print(f"endpoints {r['peers']} on {r['systems']} masters, {r['systems']} rooms, {r['streams']} calls at once for {secs} s")
print(f"logins: all {r['peers']} in {r['connect_s']:.1f} s (slowest {r['slowest_login_ms']} ms)")
print(f"bursts sent {r['sent']}, arrivals {r['arrived']} of {r['expected']} expected, loss {r['loss_pct']:.3f} %")
print(f"latency µs: p50 {l['p50']}, p90 {l['p90']}, p99 {l['p99']}, p99.9 {l['p999']}, max {l['max']}")
x = {}
for line in open(f"{out}/xcode.prom"):
    name, v = line.rsplit(" ", 1)
    x.setdefault(name.split("{")[0], []).append(float(v))
if x:
    fin, busy = sum(x["olu_xcode_frames_in_total"]), sum(x["olu_xcode_busy_microseconds_total"])
    print(f"transcoded: {len(x['olu_xcode_streams_total'])} bridges, {int(sum(x['olu_xcode_streams_total']))} calls, {int(fin)} frames in, "
          f"{int(sum(x['olu_xcode_codec_errors_total']))} codec errors, {int(sum(x['olu_xcode_refused_total']))} refused; "
          f"{busy / max(fin, 1):.0f} µs per frame on average, longest {max(x['olu_xcode_max_microseconds']):.0f} µs")
print(f"olud: RSS idle {idle[1]} MB, peak {peak:.1f} MB, after {after[1]} MB; CPU during calls {cpu:.1f} % of one core")
PY
