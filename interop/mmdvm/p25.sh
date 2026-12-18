#!/usr/bin/env bash
# P25 Phase 1 repeater test: OLU <-> P25Gateway <-> MMDVMHost <-> an emulated modem
# (modem_emu.py), so the frames MMDVMHost would put on the air are the ones checked. Speech from a
# USRP station is transcoded by OLU to P25 (IMBE) and must come out of MMDVMHost's transmitter
# intact; a call "received over the air" by the modem must reach the USRP station. Loopback only;
# nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host P25CLIENTS=/path/P25Clients MMDVMHOST=/path/MMDVMHost-checkout \
#   TCD_LIB=... MBE=... [JSON_INC=...] [OUT=dir] interop/mmdvm/p25.sh
# P25CLIENTS is a built checkout (P25Gateway/P25Gateway). Frames are read and the radio's call is
# built with MMDVMHost's P25 classes (p25_check); the voice is decoded by mbelib and compared bit
# for bit with tcd's own encoding of the speech.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
: "${MMDVMHOST_BIN:?}" "${P25CLIENTS:?}" "${MMDVMHOST:?}" "${TCD_LIB:?}" "${MBE:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
M=$MMDVMHOST
g++ -std=c++17 -O1 -w -DUSE_P25 -I"$M" ${JSON_INC:+-I"$JSON_INC"} "$here/p25_check.cpp" "$M"/P25Data.cpp "$M"/P25Audio.cpp "$M"/P25NID.cpp \
  "$M"/P25LowSpeedData.cpp "$M"/P25Utils.cpp "$M"/P25Trellis.cpp "$M"/RS634717.cpp "$M"/BCH.cpp "$M"/AMBEFEC.cpp "$M"/Golay24128.cpp \
  "$M"/Hamming.cpp "$M"/Sync.cpp "$M"/Utils.cpp "$M"/CRC.cpp -o "$OUT/p25_check" || exit 1
station=$root/target/release/examples/usrp_station
cd "$OUT"
touch DMRIds.dat NXDN.csv none.txt
python3 "$xc/speech.py" speech.pcm 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc imbe < speech.pcm > ref.imbe
./p25_check build 3120999 10200 ref.imbe talker.rec || exit 1
sub() { sed -e "s|@RUN@|$OUT|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|40100|g; s|@HOST_MODEM_PORT@|40101|g; s|@DMR@|0|g; s|@NXDN@|0|g; s|@YSF@|0|g; s|@P25@|1|g; s|@HOST_DMR_PORT@|40102|g; s|@GW_PORT@|40103|g; s|@HOST_P25_PORT@|40104|g; s|@P25GW_PORT@|40105|g; s|@HOST_NXDN_PORT@|40106|g; s|@NXGW_PORT@|40107|g; s|@TCD@|$TCD_LIB|g" "$1"; }
sub "$here/mmdvm.ini" > mmdvm.ini; sub "$here/p25gateway.ini" > p25gateway.ini; sub "$here/olu-p25.toml" > olu.toml
cp "$here/P25Hosts.json" P25Hosts.json

RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 &
O=$!
# The modem: records the host's transmissions; at 40 s a radio's call is received.
python3 "$here/modem_emu.py" 40100 40101 120 txp25:tx.rec rxp25:talker.rec:40 > modem.json &
E=$!
sleep 1
"$P25CLIENTS/P25Gateway/P25Gateway" p25gateway.ini > p25gateway.log 2>&1 &
G=$!
"$MMDVMHOST_BIN" mmdvm.ini > mmdvmhost.log 2>&1 &
H=$!
trap 'kill $O $G $H $E 2>/dev/null; wait 2>/dev/null' EXIT
sleep 16

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
score() { python3 "$xc/compare.py" speech.pcm "$1"; }
j() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }

check "MMDVMHost runs on the emulated modem" "grep -q 'MMDVM protocol version: 2, description: OLU test modem emulator' mmdvmhost.log"
check "P25Gateway linked to OLU's reflector (TG 10200)" "curl -s 127.0.0.1:18091/api/v1/systems | grep -q '\"state\":\"TG 10200: 1 gateways\"'"

# 1: network -> air. The USRP station speaks; OLU sends P25 to the repeater.
"$station" 32481 127.0.0.1:34481 9 play:speech.pcm > s1-usrp.json
# Listening for part 2 already, well before the radio call (40 s).
"$station" 32481 127.0.0.1:34481 22 rec:s2-usrp.pcm > s2-usrp.json &
L=$!
sleep 4
c=$(./p25_check check tx.rec); echo "transmitted by MMDVMHost: $c"
python3 "$xc/mbe_dec.py" "$MBE" imbe tx.rec.imbe tx.pcm > /dev/null; s=$(score tx.pcm)
m=$(python3 -c "
a, r = open('tx.rec.imbe', 'rb').read(), open('ref.imbe', 'rb').read()
fa, fr = [a[i:i+11] for i in range(0, len(a) - 10, 11)], [r[i:i+11] for i in range(0, len(r) - 10, 11)]
print(max((sum(x == y for x, y in zip(fa[o:], fr)) for o in range(max(1, len(fa) - len(fr) + 1))), default=0))")
echo "   voice (mbelib): $s; $m frames equal to tcd's encoding of the speech"
n=$(j "$c" frames); l=$(( $(j "$c" ldu1) + $(j "$c" ldu2) ))
check "MMDVMHost took OLU's call as network P25 from 3100001 to TG 10200, no packets lost" "grep -q 'P25, received network transmission from 3100001 to TG 10200' mmdvmhost.log && grep -Eq 'P25, network end of transmission from 3100001 to TG 10200, [0-9.]+ seconds, 0% packet loss' mmdvmhost.log"
check "transmitted: $n frames, sync and NID (NAC 293) valid under MMDVMHost's classes" "[ $n -gt 0 ] && [ $(j "$c" sync_ok) -eq $n ] && [ $(j "$c" nid_ok) -eq $n ] && [ $(j "$c" other) -eq 0 ]"
check "transmitted: header, LDU1 link control (group call 3100001 -> TG 10200), LDU2 and terminator valid, unencrypted" "[ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" headers_ok) -eq $(j "$c" headers) ] && [ $(j "$c" ldu1_ok) -eq $(j "$c" ldu1) ] && [ $(j "$c" ldu2_ok) -eq $(j "$c" ldu2) ] && [ $(j "$c" terminators) -ge 1 ] && [ $(j "$c" src) -eq 3100001 ] && [ $(j "$c" dst) -eq 10200 ] && [ $(j "$c" group) -eq 1 ] && [ $(j "$c" clear) -eq $(( $(j "$c" headers) + $(j "$c" ldu2) )) ]"
check "transmitted: $l LDUs (>= 32), IMBE FEC clean, speech kept under mbelib (corr >= 0.85)" "[ $l -ge 32 ] && [ $(j "$c" fec_errors) -eq 0 ] && python3 -c 'import sys; sys.exit(not $(j "$s" envelope_corr) >= 0.85)'"
check "transmitted voice: all 300 IMBE frames bit-exact to tcd's encoding of the speech ($m), the call completed to whole LDUs" "[ $m -eq 300 ] && [ $l -eq 34 ]"

# 2: air -> network. At 40 s the modem "receives" a call built with MMDVMHost's P25 classes.
wait $L
s=$(score s2-usrp.pcm); echo "air -> MMDVMHost -> P25Gateway -> OLU -> USRP: $s"
check "MMDVMHost took the radio's call as RF P25 from 3120999 to TG 10200, BER 0" "grep -q 'P25, received RF voice transmission from 3120999 to TG 10200' mmdvmhost.log && grep -Eq 'P25, received RF end of voice transmission from 3120999 to TG 10200, [0-9.]+ seconds, BER: 0.0%' mmdvmhost.log"
check "air->USRP: decoded by OLU, the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(j "$s" envelope_corr) >= 0.85 and abs($(j "$s" level_db)) <= 6))'"
check "air->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' s2-usrp.json"
curl -s 127.0.0.1:18091/api/v1/systems > status.json 2>/dev/null
check "no errors in MMDVMHost's or P25Gateway's log" "! grep -E '^E:' mmdvmhost.log p25gateway.log"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:P']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
