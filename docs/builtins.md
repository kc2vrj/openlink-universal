# Built-in services: echo, weather alerts and announcements

Three DMR services run inside olud. Echo and weather join bridges like any other system (announcements go into bridges without joining them); none has a socket or a passphrase. Each takes the slot that its bridge rules name.

## Echo (parrot)

```toml
[[system]]
name = "PARROT"
mode = "echo"
delay_ms = 1000      # pause before playback
max_secs = 60        # longest transmission recorded

[[bridge]]
name = "ECHO"
[[bridge.rule]]
system = "MY-MASTER"
ts = 2
tgid = 9999
active = true
timeout_secs = 0
timer_type = "NONE"
[[bridge.rule]]
system = "PARROT"
ts = 2
tgid = 9999
active = true
timeout_secs = 0
timer_type = "NONE"
```

Key up on TG 9999 and you hear yourself a second after you let go.
- The playback runs at the original 60 ms pace, from your own ID.
- The voice is unchanged: the AMBE frames are replayed as received, never re-encoded.
- If the end of a transmission is lost, or it runs past `max_secs`, the playback still ends
  with a proper terminator.
- Several stations can be recorded at once (up to 8); their playbacks take turns.

`olud import-hblink` turns HBLink3's usual setup into this. That setup is a `PEER` named
PARROT or ECHO (or with callsign ECHO), pointing at a `playback.py` master on this host.

## Weather alerts

```toml
[codecs]
tcd_library = "/opt/olu/libolu_tcd.so"   # an AMBE+2 encoder (or a DVSI device)

[[system]]
name = "WX"
mode = "weather"
radio_id = 9990                  # DMR ID the announcements come from
tts = ["/usr/local/bin/piper", "--model", "/usr/local/share/piper/en_US-lessac-medium.onnx", "--output_raw"]
tts_sample_rate = 22050          # for raw output; WAV output carries its own rate
min_severity = "moderate"        # "minor", "moderate", "severe" or "extreme"
repeat_mins = 0                  # re-read active alerts this often (0: never)
tone = true                      # two-tone attention signal first
on_request = true                # a short key-up on an area's talkgroup reads what is in effect
announce_on_start = false        # read alerts already active when olud starts

[[system.area]]
name = "Mason County"            # spoken
zones = ["WAC045"]     # NWS county and forecast zones
tg = 10
ts = 1
```

The talkgroup then needs a bridge between the weather system and the systems that should hear
it, like the echo above. `GET /api/v1/warnings` flags an area whose talkgroup no rule carries,
a missing text-to-speech command, and a missing AMBE+2 encoder.

**What it does.**
1. Every `poll_secs` (60 s by default, 30 s at least) it fetches the active alerts for all its
   zones from the National Weather Service (`api.weather.gov`).
2. Each new alert at `min_severity` or worse is read on the talkgroup of every area it covers:
   - which alert it is, and until when ("Flood Warning, in effect until Friday at 9 PM");
   - then the forecaster's text, cut at a sentence once the reading reaches about a minute;
   - updates are read as updates, and cancellations briefly.
3. A key-up on an area's talkgroup (any length, then 1.2 s of quiet) reads what is in effect
   there, or "There are no weather alerts in effect for Mason County". This happens at most once
   every 30 s per area.
4. It waits for a talkgroup to be quiet for 2 s before reading.
5. It leaves the group hangtime plus a second between calls, so a repeater that just carried
   one talkgroup accepts the next.

**Zones.**
- Most warnings (tornado, severe thunderstorm, flash flood) are issued by county. Many watches
  and advisories (winter weather, heat, wind) are issued by forecast zone, so list both.
- The web UI's **Weather** page finds them: an admin types "City, ST" or a ZIP code and adds
  the place's county and forecast zones as an area. The search goes to OpenStreetMap's
  Nominatim (`geocoder`, which can name a self-hosted one; it allows one search a second), then
  to the NWS for the zones of that spot. Only the typed text and the coordinates found are sent.
- By hand: `https://api.weather.gov/points/LAT,LON` gives a spot's `county` and `forecastZone`,
  which end in the codes.
- A county may span several forecast zones.

**Editing areas (Weather page, admins).** Add, rename or remove areas, and set each one's
talkgroup and slot. Saving changes the areas and the DMR bridges in one step:
- an area's talkgroup joins the bridge that already carries it;
- a talkgroup no bridge carries gets a new bridge ("NAME WX") with the systems ticked (the
  masters by default, on both slots), each on the slot or slots chosen;
- a removed area's talkgroup loses the weather system, and a bridge left with no members goes;
- two areas cannot share a talkgroup and slot (give one area several zones instead).
`PUT /api/v1/weather/SYSTEM` does the same over the API; `GET /api/v1/weather/lookup?q=` searches.

**Calls to a PBX (page groups and phones).** An area can call numbers on an Asterisk or FreePBX
system when a new alert meets the same `min_severity` threshold as the radio. Only new alerts
trigger calls. Set `announce_on_start` to include alerts already in effect when olud starts.

Configure the PBX login in `[[system.trunk]]` on a plain `iax2` system, with a secret referenced
by `passphrase_file` or `passphrase_env`. Each `[[system.area.call]]` identifies the system, trunk,
number, and destination kind.

- A `kind = "page"` destination auto-answers. Playback starts after half a second and plays once
  by default before olud hangs up.
- A `kind = "phone"` destination rings for up to `ring_secs` (45 seconds by default). After it
  answers, playback starts after 1.5 seconds. By default it plays twice (`plays`) with two seconds
  between plays, then olud hangs up.

OpenLink dials each number once per alert. Calls to different numbers can overlap. A newer alert
for a number already on a call waits until that call ends. PBX playback can start while the
talkgroup is busy and works without an AMBE+2 encoder.

Signed-in users can see the last alert-call outcome for each destination. Admins can edit the
numbers and place a **Test call** on the Weather page, or send
`POST /api/v1/weather/SYSTEM/test-call` with `{"area": 0, "call": 0}`. The public Weather page
shows alerts by area and omits the phone destinations.

To configure FreePBX, use the following steps.

1. In **Connectivity → Trunks**, add an IAX2 trunk. Set the PEER details to `type=friend`,
   `host=` the olud host's address, `username=olu`, `secret=` the trunk passphrase, `auth=md5`,
   `context=` the restricted context below, and `allow=ulaw`. Allow UDP 4569 from the olud host.
   If several destinations share the trunk, set the dedicated IAX2 user's `maxauthreq` to cover
   the number of calls that can authenticate at once. Asterisk defaults to three.
2. Add a context in `extensions_custom.conf` restricted to the intended destinations. For example,
   use `[olu-weather]` with `exten => 8000,1,Goto(from-internal,8000,1)` for the page group and
   `exten => 201,1,Goto(from-internal,201,1)` for a phone extension.
3. For paging, configure a **Paging and Intercom** group whose phones auto-answer.

**Text to speech.** Any command that reads text on stdin and writes speech on stdout works,
either as a WAV file or as raw 16-bit mono samples. Piper (`--output_raw`, 22050 Hz for
"medium" voices) sounds natural; espeak-ng (`["espeak-ng", "--stdout"]`, WAV) is smaller.
Speech is resampled to 8 kHz, levelled, and encoded to AMBE+2.

**Checked.**
- A real NWS Flood Warning was spoken by Piper and sent through OLU to a simulated repeater.
- That repeater's AMBE was decoded by an independent decoder (DSD's tables and mbelib, no FEC
  errors).
- faster-whisper transcribed the decoded audio. It matched the alert sentence for sentence;
  only river and road names were misheard.
- See `TEST_RESULTS.md`.

**Privacy.** Requests carry only the zone codes and a generic User-Agent.

## Announcements

A built-in system (`mode = "announce"`) reads text aloud into DMR bridges, now or on a
schedule: net reminders, station identification, club news.

```toml
[global]
data_dir = "/var/lib/olu"        # announcements are kept here (announcements.json)

[[system]]
name = "ANNOUNCE"
mode = "announce"
radio_id = 9991                  # DMR ID they come from
tts = ["/usr/local/bin/piper", "--model", "/usr/local/share/piper/en_US-lessac-medium.onnx", "--output_raw"]
tts_sample_rate = 22050
# tone = false                   # a short two-tone attention signal first
```

**Editing.** The web UI's **Announcements** page (operators and admins; read-only users see the
list). Each announcement has a name, the text, the bridges it goes into, and a schedule:
- **Play now only**;
- **once**, at a date and time (it turns itself off after playing);
- **daily**, at a time on the chosen days;
- **repeating**, every N minutes (5 at least) between two times on the chosen days.

Times are the server's local time (the page shows its time zone). **Preview** plays the speech in
the browser; **Play now** queues it. Changes are saved at once and need no restart (they are
not part of the configuration file, so configuration backups do not include them). API:
`GET/POST /api/v1/announcements`, `PUT/DELETE /api/v1/announcements/ID`,
`POST /api/v1/announcements/ID/play`, `POST /api/v1/announcements/preview` (a WAV file).

**How it is read.**
- Text to speech (as for weather alerts), levelled, encoded to AMBE+2: one DMR call.
- It goes into each chosen `[[bridge]]` as if a member had sent it: every active member hears it
  on that member's own talkgroup and slot. The announce system needs no bridge rules. A bridge
  that a cross bridge joins (`bridge:NAME:TG`) also carries it to D-STAR, AllStar and the rest.
- It waits until the bridges have been quiet for 3 s (at most two minutes; after that, members
  still in a call miss it, and the result says which bridges were busy).
- One announcement at a time; if several are due together they play one after another.
- Missed times (olud stopped) are not made up.

