#!/usr/bin/env bash
# NXDN repeater test: OLU <-> NXDNGateway <-> MMDVMHost <-> an emulated modem (modem_emu.py), so
# the frames MMDVMHost would put on the air are the ones checked. Speech from a USRP station is
# transcoded by OLU to NXDN and must come out of MMDVMHost's transmitter intact; a call "received
# over the air" by the modem must reach the USRP station. Loopback only; nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host NXDNCLIENTS=/path/NXDNClients MMDVMHOST=/path/MMDVMHost-checkout \
#   TCD_LIB=... MBE=... [JSON_INC=...] [OUT=dir] interop/mmdvm/nxdn.sh
# NXDNCLIENTS is a built checkout (NXDNGateway/NXDNGateway).
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
: "${MMDVMHOST_BIN:?}" "${NXDNCLIENTS:?}" "${MMDVMHOST:?}" "${TCD_LIB:?}" "${MBE:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
M=$MMDVMHOST
# The checker reads and writes frames with MMDVMHost's NXDN classes; the scrambling sequence is
# taken from the same checkout.
sed -n '/^const unsigned char SCRAMBLER\[\] = {/,/};/p' "$M/NXDNControl.cpp" > "$OUT/nxdn_scrambler.h"
[ -s "$OUT/nxdn_scrambler.h" ] || { echo "no NXDN scrambler table in $M/NXDNControl.cpp" >&2; exit 1; }
g++ -std=c++17 -O1 -w -DUSE_NXDN -I"$M" -I"$OUT" ${JSON_INC:+-I"$JSON_INC"} "$here/nxdn_check.cpp" "$M"/NXDNAudio.cpp "$M"/NXDNFACCH1.cpp \
  "$M"/NXDNSACCH.cpp "$M"/NXDNLICH.cpp "$M"/NXDNConvolution.cpp "$M"/NXDNCRC.cpp "$M"/AMBEFEC.cpp "$M"/Golay24128.cpp "$M"/Hamming.cpp \
  "$M"/Sync.cpp "$M"/Utils.cpp -o "$OUT/nxdn_check" || exit 1
station=$root/target/release/examples/usrp_station
cd "$OUT"
touch DMRIds.dat NXDN.csv none.txt
python3 "$xc/speech.py" speech.pcm 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2 < speech.pcm > talker.a49
./nxdn_check build 4001 10200 talker.a49 talker.rec || exit 1
sub() { sed -e "s|@RUN@|$OUT|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|40100|g; s|@HOST_MODEM_PORT@|40101|g; s|@DMR@|0|g; s|@NXDN@|1|g; s|@YSF@|0|g; s|@P25@|0|g; s|@HOST_DMR_PORT@|40102|g; s|@GW_PORT@|40103|g; s|@HOST_P25_PORT@|40104|g; s|@P25GW_PORT@|40105|g; s|@HOST_NXDN_PORT@|40106|g; s|@NXGW_PORT@|40107|g; s|@TCD@|$TCD_LIB|g" "$1"; }
sub "$here/mmdvm.ini" > mmdvm.ini; sub "$here/nxdngateway.ini" > nxdngateway.ini; sub "$here/olu-nxdn.toml" > olu.toml
cp "$here/NXDNHosts.json" NXDNHosts.json

RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 &
O=$!
# The modem: records the host's transmissions; at 40 s a radio's call is received.
python3 "$here/modem_emu.py" 40100 40101 120 txnxdn:tx.rec rxnxdn:talker.rec:40 > modem.json &
E=$!
sleep 1
"$NXDNCLIENTS/NXDNGateway/NXDNGateway" nxdngateway.ini > nxdngateway.log 2>&1 &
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
check "NXDNGateway linked to OLU's reflector (TG 10200)" "curl -s 127.0.0.1:18088/api/v1/systems | grep -q '\"state\":\"TG 10200: 1 gateways\"'"

# 1: network -> air. The USRP station speaks; OLU sends NXDN to the repeater.
"$station" 32451 127.0.0.1:34451 9 play:speech.pcm > s1-usrp.json
# Listening for part 2 already, well before the radio call (40 s).
"$station" 32451 127.0.0.1:34451 22 rec:s2-usrp.pcm > s2-usrp.json &
L=$!
sleep 4
c=$(./nxdn_check check tx.rec); echo "transmitted by MMDVMHost: $c"
d=$(python3 "$xc/dsd_dec.py" - "$MBE" ambe49 tx.rec.ambe tx.pcm); s=$(score tx.pcm); echo "   voice: $d $s"
v=$(j "$c" voice); n=$(j "$c" frames)
check "MMDVMHost took OLU's call as network NXDN from 4321 to TG 10200" "grep -Eq 'NXDN, received network transmission from [^ ]*4321 to TG 10200' mmdvmhost.log && grep -Eq 'NXDN, received network end of transmission from [^ ]*4321 to TG 10200' mmdvmhost.log"
check "transmitted: $n frames, sync, LICH, SACCH (RAN 1) all valid under MMDVMHost's classes" "[ $n -gt 0 ] && [ $(j "$c" sync_ok) -eq $n ] && [ $(j "$c" lich_ok) -eq $n ] && [ $(j "$c" sacch_ok) -eq $n ] && [ $(j "$c" ran_ok) -eq $n ]"
check "transmitted: header VCALL and trailer TX_REL, group call 4321 -> TG 10200" "[ $(j "$c" headers) -ge 1 ] && [ $(j "$c" headers_ok) -eq $(j "$c" headers) ] && [ $(j "$c" trailers_ok) -ge 1 ] && [ $(j "$c" src) -eq 4321 ] && [ $(j "$c" dst) -eq 10200 ] && [ $(j "$c" group) -eq 1 ]"
check "transmitted: $v voice frames (>= 70), VCALL in the SACCH superframes" "[ $v -ge 70 ] && [ $(j "$c" sacch_vcall_ok) -ge $((v - 8)) ]"
check "transmitted voice: FEC clean, speech kept under an independent decoder (corr >= 0.85)" "[ $(j "$c" fec_errors) -eq 0 ] && python3 -c 'import sys; sys.exit(not $(j "$s" envelope_corr) >= 0.85)'"

# 2: air -> network. At 40 s the modem "receives" a call built with MMDVMHost's classes.
wait $L
s=$(score s2-usrp.pcm); echo "air -> MMDVMHost -> NXDNGateway -> OLU -> USRP: $s"
check "MMDVMHost took the radio's call as RF NXDN from 4001 to TG 10200, BER 0" "grep -Eq 'NXDN, received RF header from [^ ]*4001 to TG 10200' mmdvmhost.log && grep -Eq 'NXDN, received RF end of transmission from [^ ]*4001 to TG 10200, [0-9.]+ seconds, BER: 0.0%' mmdvmhost.log"
check "air->USRP: decoded by OLU, the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(j "$s" envelope_corr) >= 0.85 and abs($(j "$s" level_db)) <= 6))'"
check "air->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' s2-usrp.json"
curl -s 127.0.0.1:18088/api/v1/systems > status.json 2>/dev/null
check "no errors in MMDVMHost's or NXDNGateway's log" "! grep -E '^E:' mmdvmhost.log nxdngateway.log"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:N']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
