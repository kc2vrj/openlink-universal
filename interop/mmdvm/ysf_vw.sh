#!/usr/bin/env bash
# YSF Voice FR ("VW") repeater test: OLU <-> YSFGateway <-> MMDVMHost <-> an emulated modem
# (modem_emu.py). Speech from a USRP station is transcoded by OLU to VW (full-rate IMBE, the
# bridge's ysf_mode = "vw") and must come out of MMDVMHost's transmitter intact; a radio's VW call
# received by the modem must reach the USRP station. Loopback only; nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host YSFCLIENTS=/path/YSFClients MMDVMHOST=/path/MMDVMHost-checkout \
#   URFD_SRC=/path/urfd-checkout DROIDSTAR=/path/DroidStar-checkout TCD_LIB=... MBE=... \
#   [JSON_INC=...] [OUT=dir] interop/mmdvm/ysf_vw.sh
# Frames are checked with MMDVMHost's YSF classes and IMBE FEC (ysf_check); the IMBE frames are
# taken out with DroidStar's VW code (ysf_vw), compared bit for bit with tcd's own encoding of the
# speech and decoded by mbelib. The radio's call is built with urfd's header and DroidStar's VW
# code. No part of the check is OLU's code.
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
: "${MMDVMHOST_BIN:?}" "${YSFCLIENTS:?}" "${MMDVMHOST:?}" "${URFD_SRC:?}" "${DROIDSTAR:?}" "${TCD_LIB:?}" "${MBE:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
M=$MMDVMHOST
U=$URFD_SRC/reflector
g++ -std=c++17 -O1 -w -DUSE_YSF -I"$M" ${JSON_INC:+-I"$JSON_INC"} "$here/ysf_check.cpp" "$M"/YSFFICH.cpp "$M"/YSFPayload.cpp "$M"/YSFConvolution.cpp \
  "$M"/Golay24128.cpp "$M"/CRC.cpp "$M"/Sync.cpp "$M"/Utils.cpp "$M"/AMBEFEC.cpp "$M"/Hamming.cpp -o "$OUT/ysf_check" || exit 1
g++ -std=c++17 -O1 -w -I"$U" "$here/ysf_vch.cpp" "$U"/YSFFich.cpp "$U"/YSFPayload.cpp "$U"/YSFConvolution.cpp "$U"/YSFUtils.cpp \
  "$U"/Golay24128.cpp "$U"/CRC.cpp "$U"/Utils.cpp -o "$OUT/ysf_vch" || exit 1
DROIDSTAR=$DROIDSTAR OUT=$OUT "$here/ysf_vw_build.sh" || exit 1
station=$root/target/release/examples/usrp_station
cd "$OUT"
touch DMRIds.dat NXDN.csv FCSRooms.txt
python3 "$xc/speech.py" speech.pcm 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2-dmr < speech.pcm > talker.a72
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc imbe < speech.pcm > ref.imbe
./ysf_vch build N0RADIO talker.a72 template.rec > /dev/null || exit 1
./ysf_vw build template.rec ref.imbe talker.rec || exit 1
echo "the radio's call: $(./ysf_check talker.rec)"
sub() { sed -e "s|@RUN@|$OUT|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|40100|g; s|@HOST_MODEM_PORT@|40101|g; s|@DMR@|0|g; s|@NXDN@|0|g; s|@YSF@|1|g; s|@P25@|0|g; s|@HOST_DMR_PORT@|40102|g; s|@GW_PORT@|40103|g; s|@HOST_P25_PORT@|40104|g; s|@P25GW_PORT@|40105|g; s|@HOST_NXDN_PORT@|40106|g; s|@NXGW_PORT@|40107|g; s|@HOST_YSF_PORT@|40110|g; s|@YSFGW_PORT@|40111|g; s|@TCD@|$TCD_LIB|g" "$1"; }
sub "$here/mmdvm.ini" > mmdvm.ini; sub "$here/ysfgateway.ini" > ysfgateway.ini; sub "$here/olu-ysf.toml" | sed 's|^callsign = "N0OLU"$|callsign = "N0OLU"\nysf_mode = "vw"|' > olu.toml
grep -q '^ysf_mode = "vw"' olu.toml || { echo "could not set ysf_mode" >&2; exit 1; }
cp "$here/YSFHosts.json" YSFHosts.json

RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 &
O=$!
# The modem: records the host's transmissions; at 40 s a radio's call is received.
python3 "$here/modem_emu.py" 40100 40101 120 txysf:tx.rec rxysf:talker.rec:40 > modem.json &
E=$!
sleep 1
"$MMDVMHOST_BIN" mmdvm.ini > mmdvmhost.log 2>&1 &
H=$!
sleep 1
"$YSFCLIENTS/YSFGateway/YSFGateway" ysfgateway.ini > ysfgateway.log 2>&1 &
G=$!
trap 'kill $O $G $H $E 2>/dev/null; wait 2>/dev/null' EXIT
sleep 15

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
score() { python3 "$xc/compare.py" speech.pcm "$1"; }
j() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }

check "MMDVMHost runs on the emulated modem" "grep -q 'MMDVM protocol version: 2, description: OLU test modem emulator' mmdvmhost.log"
check "YSFGateway linked to OLU's reflector" "curl -s 127.0.0.1:18089/api/v1/systems | grep -q '\"state\":\"1 gateways\"'"

# 1: network -> air. The USRP station speaks; OLU sends YSF to the repeater.
"$station" 32461 127.0.0.1:34461 9 play:speech.pcm > s1-usrp.json
# Listening for part 2 already, well before the radio call (40 s).
"$station" 32461 127.0.0.1:34461 22 rec:s2-usrp.pcm > s2-usrp.json &
L=$!
sleep 4
c=$(./ysf_check tx.rec); echo "transmitted by MMDVMHost: $c"
x=$(./ysf_vw decode tx.rec tx.imbe)
python3 "$xc/mbe_dec.py" "$MBE" imbe tx.imbe tx.pcm > /dev/null; s=$(score tx.pcm)
m=$(python3 -c "
a, r = open('tx.imbe', 'rb').read(), open('ref.imbe', 'rb').read()
fa, fr = [a[i:i+11] for i in range(0, len(a) - 10, 11)], [r[i:i+11] for i in range(0, len(r) - 10, 11)]
print(max((sum(x == y for x, y in zip(fa[o:], fr)) for o in range(max(1, len(fa) - len(fr) + 1))), default=0))")
echo "   voice (DroidStar's VW code, mbelib): $x $s; $m frames equal to tcd's encoding of the speech"
n=$(j "$c" frames); v=$(j "$c" vw)
check "MMDVMHost took OLU's call as network YSF from N0OLU, no packets lost" "grep -Eq 'YSF, received network data from N0OLU +to DG-ID 0' mmdvmhost.log && grep -Eq 'YSF, received network end of transmission from N0OLU +to DG-ID 0 .*0% packet loss' mmdvmhost.log"
check "transmitted: $n frames, sync and FICH valid under MMDVMHost's classes" "[ $n -gt 0 ] && [ $(j "$c" sync_ok) -eq $n ] && [ $(j "$c" fich_ok) -eq $n ] && [ $(j "$c" other) -eq 0 ]"
check "transmitted: header (DT VW) and terminator CSD valid, source N0OLU" "[ $(j "$c" headers) -ge 1 ] && [ $(j "$c" headers_ok) -eq $(j "$c" headers) ] && [ $(j "$c" headers_vw) -eq $(j "$c" headers) ] && [ $(j "$c" terminators_ok) -ge 1 ] && [ \"$(j "$c" src)\" = N0OLU ]"
check "transmitted: $v Voice FR frames (>= 55), IMBE FEC clean under MMDVMHost's regeneration" "[ $v -ge 55 ] && [ $(j "$c" vd2) -eq 0 ] && [ $(j "$c" vw_fec_errors) -eq 0 ]"
check "transmitted voice: all 300 IMBE frames DroidStar takes out are bit-exact to tcd's encoding of the speech" "[ $m -eq 300 ]"
check "transmitted voice: DroidStar takes out $((v * 5)) IMBE frames, speech kept under mbelib (corr >= 0.85)" "[ $(j "$x" vw) -eq $v ] && [ \$(stat -c %s tx.imbe) -eq $((v * 55)) ] && python3 -c 'import sys; sys.exit(not $(j "$s" envelope_corr) >= 0.85)'"

# 2: air -> network. At 40 s the modem "receives" a VW call built with urfd's and DroidStar's code.
wait $L
s=$(score s2-usrp.pcm); echo "air -> MMDVMHost -> YSFGateway -> OLU -> USRP: $s"
check "MMDVMHost took the radio's call as RF YSF from N0RADIO, BER 0" "grep -Eq 'YSF, received RF header from N0RADIO +to DG-ID 0' mmdvmhost.log && grep -Eq 'YSF, received RF end of transmission from N0RADIO +to DG-ID 0, [0-9.]+ seconds, BER: 0.0%' mmdvmhost.log"
check "air->USRP: decoded by OLU, the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(j "$s" envelope_corr) >= 0.85 and abs($(j "$s" level_db)) <= 6))'"
check "air->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' s2-usrp.json"
curl -s 127.0.0.1:18089/api/v1/systems > status.json 2>/dev/null
check "no errors in MMDVMHost's or YSFGateway's log" "! grep -E '^E:' mmdvmhost.log ysfgateway.log"
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:Y']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
