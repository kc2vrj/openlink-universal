# ADR-0002: Protocol-neutral stream events and a room router

Status: accepted (2026-12-03)

Every adapter converts its wire traffic into `StreamEvent`s and back. The events are typed `Start` / `Frame` /
`End` and carry the origin endpoint, protocol, source ID/callsign, destination (TG/module/room), slot, call type,
a `CodecProfile` with its encoded payload, sequence, timestamps and PTT.

The router maps *endpoint bindings* to *rooms*. A binding is an endpoint plus a destination selector plus a
direction plus policy. For each stream the router:
1. admits it (ACL, TX permission, half-duplex arbitration and collision check per room),
2. deduplicates and prevents loops with origin tracking plus a bounded seen-set keyed by
   (origin endpoint, stream id), plus a per-room "one active talker" lock,
3. fans out to every other binding of the room,
4. picks per destination either **passthrough** (an identical, verified-compatible `CodecProfile`) or a
   **transcode plan** (decode once to PCM, encode once per distinct destination profile, then fan out).
   If no codec path exists, the route is marked unavailable and nothing is fabricated.

Same-protocol fast paths, such as DMR TG-to-TG bridging with rewriting, use the same router so that ACLs, loops
and hang timers stay in one place.
