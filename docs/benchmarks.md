# Benchmarks against the design targets

The initial design targets: 500 endpoints, 100 rooms, 50 concurrent passthrough streams, 10
concurrent transcoded streams, under 20 ms internal passthrough routing overhead under normal
load, bounded memory. `interop/load/run.sh` measures them on loopback; codec cost per provider is
in CODEC_SUPPORT.md (`interop/xcode/bench.sh`).

## How it runs

- `SYSTEMS` Homebrew masters (100), each with `PEERS` simulated repeaters (5): 500 endpoints,
  each its own UDP socket and HBP login (`olu-dmr` example `dmr_load`).
- One `[[bridge]]` per pair of neighbouring masters, on its own talkgroup: 100 rooms.
- `STREAMS` group calls (50) at once, in real time (a burst every 60 ms), in 30 s calls with a
  second between them. Each burst should reach the 4 other peers of its master and the 5 of the
  next one: 9 arrivals per burst. Voice bursts carry FEC-valid AMBE+2 frames.
- `XCODE=N` also joins the first N rooms to a module of a D-STAR reflector on the same olud
  through `[[cross_bridge]]`, so N calls are decoded and re-encoded as they run.
- Latency is timed per burst from just before the generator sends it to its arrival at each
  receiving peer: it includes the generator's own scheduling and the kernel's loopback, so it is
  an upper bound on olud's routing time.
- olud's RSS and CPU are sampled every 5 s.

```sh
interop/load/run.sh                                           # passthrough only
XCODE=10 OLU_TCD_LIB=/path/libolu_tcd.so interop/load/run.sh  # and 10 transcoded calls
```

## Results

Host: x86_64, Intel Core i5-6500, 4 cores, shared with the live olud and other services
(video analysis among them: load average 2-4 during the runs). 2026-12-10. ARM64 not measured.

| Run | Endpoints / rooms | Calls (transcoded) | Logins | Arrivals | Latency p50 / p99 / p99.9 / max | olud RSS idle → peak | olud CPU |
|---|---|---|---|---|---|---|---|
| passthrough, 60 s | 500 / 100 | 50 (0) | all in 0.5 s | 442,800 of 442,800 | 0.56 / 6.0 / 12.0 / 19.1 ms | 9.6 → 11.4 MB | 23 % of a core |
| combined, 120 s | 500 / 100 | 50 (10) | all in 0.5 s | 877,482 of 877,500 (0.002 % lost) | 0.27 / 7.0 / 17.7 / 71.7 ms | 44.6 → 94.5 MB | 104 % of a core |

Transcoding in the combined run: 40 calls through 10 cross bridges, 19,430 DMR bursts in (each
60 ms of audio: 3 AMBE+2 frames decoded, 3 D-STAR AMBE frames encoded), no codec errors, none
refused; 6.2 ms per burst on average, 75 ms at the longest.

Reading it:

- Logins, rooms and the 50 passthrough streams are met with no loss. Passthrough routing stays
  under 20 ms for 99.9 % of bursts even with 10 calls transcoding on the same 4 cores.
- The tail beyond that (the combined run's 72 ms maximum and its 18 lost bursts) came with the
  host at full load. More generator threads made the tail worse, not better (4 threads: 25 ms
  maximum against 19 ms with one), so it is CPU contention on the host, not olud's queueing.
- Each cross bridge runs on its own thread at nice +5 (since 2026-12-10), so codec work yields
  to routing. Before that, on the shared async workers, the same 10-call test reached 31-39 ms
  for passthrough at the maximum; after it, 22-23 ms. The cost is borne by the transcoded calls:
  their per-burst time stretches when the host is busy, still well inside the 60 ms a burst
  lasts on average.
- Memory is bounded: it rises with the transcoders' buffers and vocoder state, then stays flat.
  The live server has run at 74-82 MB with its real configuration since the soak recorder
  started.
