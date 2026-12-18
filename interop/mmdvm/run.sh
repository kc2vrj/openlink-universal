#!/usr/bin/env bash
# Repeater test: OLU <-> DMRGateway <-> MMDVMHost <-> an emulated modem (modem_emu.py), so the
# frames MMDVMHost would put on the air are the ones checked. Speech from a USRP station is
# transcoded by OLU to DMR and must come out of MMDVMHost's transmitter intact; a call "received
# over the air" by the modem must reach the USRP station. Loopback only; nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host DMRGATEWAY_BIN=.../DMRGateway MMDVMHOST=/path/MMDVMHost-checkout \
#   TCD_LIB=... MBE=... DSD=... [JSON_INC=...] [OUT=dir] interop/mmdvm/run.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
: "${MMDVMHOST_BIN:?}" "${DMRGATEWAY_BIN:?}" "${MMDVMHOST:?}" "${TCD_LIB:?}" "${MBE:?}" "${DSD:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
M=$MMDVMHOST
g++ -std=c++17 -O1 -w -DUSE_DMR -I"$M" ${JSON_INC:+-I"$JSON_INC"} "$xc/dmr_check.cpp" "$M"/DMREMB.cpp "$M"/DMREmbeddedData.cpp "$M"/DMRFullLC.cpp \
  "$M"/DMRLC.cpp "$M"/DMRSlotType.cpp "$M"/DMRCSBK.cpp "$M"/Sync.cpp "$M"/BPTC19696.cpp "$M"/RS129.cpp "$M"/Golay2087.cpp "$M"/QR1676.cpp \
  "$M"/Hamming.cpp "$M"/CRC.cpp "$M"/Utils.cpp -o "$OUT/dmr_check" || exit 1
station=$root/target/release/examples/usrp_station
cd "$OUT"
touch DMRIds.dat NXDN.csv
python3 "$xc/speech.py" speech.pcm 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2-dmr < speech.pcm > talker.ambe
./dmr_check build 3120999 9 talker.ambe talker.rec || exit 1
./dmr_check wakeup 3120999 wakeup.bin || exit 1
sub() { sed -e "s|@RUN@|$OUT|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|40100|g; s|@HOST_MODEM_PORT@|40101|g; s|@HOST_DMR_PORT@|40102|g; s|@GW_PORT@|40103|g; s|@DMR@|1|g; s|@NXDN@|0|g; s|@YSF@|0|g; s|@P25@|0|g; s|@HOST_P25_PORT@|40104|g; s|@P25GW_PORT@|40105|g; s|@OLU_PORT@|62120|g; s|@OLU_PASS@|olurptr|g; s|@TCD@|$TCD_LIB|g" "$1"; }
sub "$here/mmdvm.ini" > mmdvm.ini; sub "$here/dmrgateway.ini" > dmrgateway.ini; sub "$here/olu.toml" > olu.toml

RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 &
O=$!
# The modem: records the host's transmissions; at 40 s a radio wakes the repeater and at 41 s
# its call is received on TS2.
python3 "$here/modem_emu.py" 40100 40101 120 txdmr:tx.rec wakeup:wakeup.bin:40 rxdmr:talker.rec:2:41 > modem.json &
E=$!
sleep 1
"$DMRGATEWAY_BIN" dmrgateway.ini > dmrgateway.log 2>&1 &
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
check "DMRGateway logged in to OLU's master" "grep -q 'OLU, Logged into the master successfully' dmrgateway.log && curl -s 127.0.0.1:18087/api/v1/systems | python3 -c \"import json,sys; p=json.load(sys.stdin)['HB']['peers']; sys.exit(not any(x['peer_id']==3120050 and x['state']=='connected' for x in p))\" < <(curl -s 127.0.0.1:18087/api/v1/systems)"

# 1: network -> air. The USRP station speaks; OLU sends DMR to the repeater.
"$station" 32441 127.0.0.1:34441 9 play:speech.pcm > s1-usrp.json
# Listening for part 2 already, well before the radio call (40 s).
"$station" 32441 127.0.0.1:34441 22 rec:s2-usrp.pcm > s2-usrp.json &
L=$!
sleep 4
c=$(./dmr_check check-air tx.rec); echo "transmitted by MMDVMHost: $c"
d=$(python3 "$xc/dsd_dec.py" "$DSD" "$MBE" dmr tx.rec.ambe tx.pcm); s=$(score tx.pcm); echo "   voice: $d $s"
v=$(j "$c" voice)
check "MMDVMHost took OLU's call as network voice from 3100001 to TG 9 on slot 2" "grep -q 'DMR Slot 2, received network voice header from 3100001 to TG 9' mmdvmhost.log && grep -q 'DMR Slot 2, received network end of voice transmission from 3100001 to TG 9' mmdvmhost.log"
check "transmitted: header and terminator LC TG9 from 3100001, all on slot 2 (read by MMDVMHost's classes)" "[ $(j "$c" headers) -ge 1 ] && [ $(j "$c" headers_ok) -eq $(j "$c" headers) ] && [ $(j "$c" terminators_ok) -ge 1 ] && [ $(j "$c" src) -eq 3100001 ] && [ $(j "$c" dst) -eq 9 ] && python3 -c \"import sys; d=open('tx.rec','rb').read(); sys.exit(not all(d[i]&0x80 for i in range(0,len(d),34)))\""
check "transmitted: $v voice bursts (>= 95), A-F in order, embedded LC in each superframe" "[ $v -ge 95 ] && [ $(j "$c" sequence_ok) -ge $((v - 1)) ] && [ $(j "$c" embedded_lc_ok) -ge $((v / 6 - 1)) ]"
check "transmitted voice: FEC clean under the on-air decoder, speech kept (corr >= 0.85)" "[ $(j "$d" fec_errors) -eq 0 ] && python3 -c 'import sys; sys.exit(not $(j "$s" envelope_corr) >= 0.85)'"

# 2: air -> network. At 30 s the modem "receives" an MMDVMHost-built call on TS2.
wait $L
s=$(score s2-usrp.pcm); echo "air -> MMDVMHost -> DMRGateway -> OLU -> USRP: $s"
check "MMDVMHost woke on the radio's Downlink Activate and took its call as RF voice from 3120999 to TG 9" "grep -q 'Downlink Activate received from 3120999' mmdvmhost.log && grep -q 'DMR Slot 2, received RF voice header from 3120999 to TG 9' mmdvmhost.log"
check "air->USRP: decoded by OLU, the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(j "$s" envelope_corr) >= 0.85 and abs($(j "$s" level_db)) <= 6))'"
check "air->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' s2-usrp.json"
curl -s 127.0.0.1:18087/api/v1/systems > status.json 2>/dev/null
check "no errors in MMDVMHost's or DMRGateway's log" "! grep -E '^E:' mmdvmhost.log dmrgateway.log"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:R']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
