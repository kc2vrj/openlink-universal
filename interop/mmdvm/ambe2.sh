#!/usr/bin/env bash
# AMBE+2 pass-through test: three repeaters (MMDVMHost on emulated modems), one each for DMR (via
# DMRGateway), NXDN (via NXDNGateway) and YSF (via YSFGateway), on one OLU cross bridge with a
# USRP member. A DMR radio call must come out of the NXDN and YSF transmitters, and YSF radio
# calls in V/D mode 2 and in V/D mode 1 out of the DMR and NXDN transmitters, with the vocoder's
# 49 parameter bits unchanged:
# every voice frame is compared bit for bit with tcd's own 49-bit encoding of the speech.
# The bits are read back with the hosts' classes (NXDN), urfd's conversion (YSF) and mbelib's
# FEC (DMR), not with OLU's code. Loopback only; nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host DMRGATEWAY_BIN=.../DMRGateway NXDNCLIENTS=... YSFCLIENTS=... \
#   MMDVMHOST=/path/MMDVMHost-checkout URFD_SRC=/path/urfd-checkout TCD_LIB=... MBE=... DSD=... \
#   [JSON_INC=...] [OUT=dir] interop/mmdvm/ambe2.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
: "${MMDVMHOST_BIN:?}" "${DMRGATEWAY_BIN:?}" "${NXDNCLIENTS:?}" "${YSFCLIENTS:?}" "${MMDVMHOST:?}" "${URFD_SRC:?}" "${TCD_LIB:?}" "${MBE:?}" "${DSD:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"/d "$OUT"/n "$OUT"/y
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
M=$MMDVMHOST
U=$URFD_SRC/reflector
J=${JSON_INC:+-I"$JSON_INC"}
g++ -std=c++17 -O1 -w -DUSE_DMR -I"$M" $J "$xc/dmr_check.cpp" "$M"/DMREMB.cpp "$M"/DMREmbeddedData.cpp "$M"/DMRFullLC.cpp \
  "$M"/DMRLC.cpp "$M"/DMRSlotType.cpp "$M"/DMRCSBK.cpp "$M"/Sync.cpp "$M"/BPTC19696.cpp "$M"/RS129.cpp "$M"/Golay2087.cpp "$M"/QR1676.cpp \
  "$M"/Hamming.cpp "$M"/CRC.cpp "$M"/Utils.cpp -o "$OUT/dmr_check" || exit 1
sed -n '/^const unsigned char SCRAMBLER\[\] = {/,/};/p' "$M/NXDNControl.cpp" > "$OUT/nxdn_scrambler.h"
[ -s "$OUT/nxdn_scrambler.h" ] || { echo "no NXDN scrambler table in $M/NXDNControl.cpp" >&2; exit 1; }
g++ -std=c++17 -O1 -w -DUSE_NXDN -I"$M" -I"$OUT" $J "$here/nxdn_check.cpp" "$M"/NXDNAudio.cpp "$M"/NXDNFACCH1.cpp \
  "$M"/NXDNSACCH.cpp "$M"/NXDNLICH.cpp "$M"/NXDNConvolution.cpp "$M"/NXDNCRC.cpp "$M"/AMBEFEC.cpp "$M"/Golay24128.cpp "$M"/Hamming.cpp \
  "$M"/Sync.cpp "$M"/Utils.cpp -o "$OUT/nxdn_check" || exit 1
g++ -std=c++17 -O1 -w -DUSE_YSF -I"$M" $J "$here/ysf_check.cpp" "$M"/YSFFICH.cpp "$M"/YSFPayload.cpp "$M"/YSFConvolution.cpp \
  "$M"/Golay24128.cpp "$M"/CRC.cpp "$M"/Sync.cpp "$M"/Utils.cpp "$M"/AMBEFEC.cpp "$M"/Hamming.cpp -o "$OUT/ysf_check" || exit 1
g++ -std=c++17 -O1 -w -I"$U" "$here/ysf_vch.cpp" "$U"/YSFFich.cpp "$U"/YSFPayload.cpp "$U"/YSFConvolution.cpp "$U"/YSFUtils.cpp \
  "$U"/Golay24128.cpp "$U"/CRC.cpp "$U"/Utils.cpp -o "$OUT/ysf_vch" || exit 1
cd "$OUT"
python3 "$xc/speech.py" speech.pcm 6 2000
# The reference: tcd's 49-bit frames. The radios' calls carry the same frames with the DMR FEC
# (OLU's, checked here first against mbelib's).
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2 < speech.pcm > ref.a49
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2-dmr < speech.pcm > talker.a72
./dmr_check build 3120999 9 talker.a72 talker.drec || exit 1
./dmr_check wakeup 3120999 wakeup.bin || exit 1
./ysf_vch build N0RADIO talker.a72 talker.yrec > /dev/null || exit 1
./ysf_vch build1 N0RADIO talker.a72 talker.y1rec > /dev/null || exit 1

# Stack ports: D 401xx, N 402xx, Y 403xx.
sub() {
  local b=$1 dmr=$2 nxdn=$3 ysf=$4 dir=$5
  sed -e "s|@RUN@|$OUT/$dir|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|${b}00|g; s|@HOST_MODEM_PORT@|${b}01|g; s|@DMR@|$dmr|g; s|@NXDN@|$nxdn|g; s|@YSF@|$ysf|g; s|@P25@|0|g; s|@HOST_DMR_PORT@|${b}02|g; s|@GW_PORT@|${b}03|g; s|@HOST_P25_PORT@|${b}04|g; s|@P25GW_PORT@|${b}05|g; s|@HOST_NXDN_PORT@|${b}06|g; s|@NXGW_PORT@|${b}07|g; s|@HOST_YSF_PORT@|${b}10|g; s|@YSFGW_PORT@|${b}11|g; s|@OLU_PORT@|62120|g; s|@OLU_PASS@|olurptr|g; s|@TCD@|$TCD_LIB|g" "$6"
}
sub 401 1 0 0 d "$here/mmdvm.ini" > d/mmdvm.ini; sub 401 1 0 0 d "$here/dmrgateway.ini" > d/dmrgateway.ini
sub 402 0 1 0 n "$here/mmdvm.ini" > n/mmdvm.ini; sub 402 0 1 0 n "$here/nxdngateway.ini" > n/nxdngateway.ini
sub 403 0 0 1 y "$here/mmdvm.ini" > y/mmdvm.ini; sub 403 0 0 1 y "$here/ysfgateway.ini" > y/ysfgateway.ini
sub 400 0 0 0 . "$here/olu-ambe2.toml" > olu.toml
touch {d,n,y}/DMRIds.dat {d,n,y}/NXDN.csv n/none.txt y/FCSRooms.txt
cp "$here/NXDNHosts.json" n/; cp "$here/YSFHosts.json" y/

RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 &
P=($!)
# The modems record their hosts' transmissions. At 30 s a DMR radio wakes repeater D and at 31 s
# talks on TS2; at 50 s a YSF radio talks on repeater Y in V/D mode 2, and at 70 s in V/D mode 1.
python3 "$here/modem_emu.py" 40100 40101 95 txdmr:d/tx.rec wakeup:wakeup.bin:30 rxdmr:talker.drec:2:31 > d/modem.json & P+=($!)
python3 "$here/modem_emu.py" 40200 40201 95 txnxdn:n/tx.rec > n/modem.json & P+=($!)
python3 "$here/modem_emu.py" 40300 40301 95 txysf:y/tx.rec rxysf:talker.yrec:50 rxysf2:talker.y1rec:70 > y/modem.json & P+=($!)
sleep 1
(cd d && exec "$DMRGATEWAY_BIN" dmrgateway.ini > dmrgateway.log 2>&1) & P+=($!)
(cd n && exec "$NXDNCLIENTS/NXDNGateway/NXDNGateway" nxdngateway.ini > nxdngateway.log 2>&1) & P+=($!)
for s in d n y; do (cd $s && exec "$MMDVMHOST_BIN" mmdvm.ini > mmdvmhost.log 2>&1) & P+=($!); done
sleep 1
(cd y && exec "$YSFCLIENTS/YSFGateway/YSFGateway" ysfgateway.ini > ysfgateway.log 2>&1) & P+=($!)
trap 'kill ${P[*]} 2>/dev/null; wait 2>/dev/null' EXIT

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
j() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }
dsd() { python3 "$xc/dsd_dec.py" "$DSD" "$MBE" dmr49 "$1" "$2"; }
# Voice frames of FILE (7 bytes each) equal to the reference, in order: "matched/frames".
same() { python3 -c "
import sys
a, r = open(sys.argv[1], 'rb').read(), open('ref.a49', 'rb').read()
fa, fr = [a[i:i+7] for i in range(0, len(a) - 6, 7)], [r[i:i+7] for i in range(0, len(r) - 6, 7)]
best = max((sum(x == y for x, y in zip(fa[o:], fr)) for o in range(max(1, len(fa) - len(fr) + 1))), default=0)
print(f'{best}/{len(fa)}')" "$1"; }
# split FILE REC N...: cuts a recording at the sizes it had between the calls, into FILE.1, FILE.2...
split() { python3 -c "
import sys
d, rec = open(sys.argv[1], 'rb').read(), int(sys.argv[2])
cuts = [0] + [n - n % rec for n in map(int, sys.argv[3:])] + [len(d)]
for i in range(len(cuts) - 1): open(sys.argv[1] + f'.{i + 1}', 'wb').write(d[cuts[i]:cuts[i + 1]])" "$@"; }
size() { stat -c %s "$1" 2>/dev/null || echo 0; }

r=$(dsd talker.a72 talker.back)
check "OLU's DMR FEC: mbelib recovers tcd's 49 bits from every frame, no FEC errors ($(same talker.back) frames)" "[ $(same talker.back) = 300/300 ] && [ $(j "$r" fec_errors) -eq 0 ]"
sleep 13
check "three MMDVMHosts run on emulated modems" "[ \$(grep -l 'description: OLU test modem emulator' d/mmdvmhost.log n/mmdvmhost.log y/mmdvmhost.log | wc -l) -eq 3 ]"
curl -s 127.0.0.1:18090/api/v1/systems > status0.json
check "DMRGateway, NXDNGateway and YSFGateway linked to OLU" "grep -q 'OLU, Logged into the master successfully' d/dmrgateway.log && grep -q '\"state\":\"TG 10200: 1 gateways\"' status0.json && grep -q '\"state\":\"1 gateways\"' status0.json"

# 1: the DMR radio's call (31-37 s) goes out on repeaters N and Y.
sleep 30
b=($(size d/tx.rec) $(size n/tx.rec) $(size y/tx.rec)); echo "between calls: ${b[*]} bytes recorded"
# 2: the YSF radio's V/D mode 2 call (50-56 s) goes out on repeaters D and N.
sleep 20
b2=($(size d/tx.rec) $(size n/tx.rec)); echo "between calls 2 and 3: ${b2[*]} bytes recorded"
# 3: its V/D mode 1 call (70-76 s), likewise.
sleep 18
split d/tx.rec 34 ${b[0]} ${b2[0]}; split n/tx.rec 48 ${b[1]} ${b2[1]}; split y/tx.rec 120 ${b[2]}

check "D took the radio's DMR call (RF, 3120999 to TG 9)" "grep -q 'DMR Slot 2, received RF voice header from 3120999 to TG 9' d/mmdvmhost.log"
c=$(./nxdn_check check n/tx.rec.1); m=$(same n/tx.rec.1.ambe); echo "N, call 1: $c"
check "DMR -> NXDN: N transmitted the call with every frame valid, from 4321 to TG 10200, and all $m voice frames bit-exact" "[ $(j "$c" lich_ok) -eq $(j "$c" frames) ] && [ $(j "$c" sacch_ok) -eq $(j "$c" frames) ] && [ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" trailers_ok) -ge 1 ] && [ $(j "$c" src) -eq 4321 ] && [ $(j "$c" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
c=$(./ysf_check y/tx.rec.1); x=$(./ysf_vch decode y/tx.rec.1 y1.a72); r=$(dsd y1.a72 y1.a49); m=$(same y1.a49); echo "Y, call 1: $c $x"
check "DMR -> YSF: Y transmitted the call with every frame valid, and all $m voice frames bit-exact" "[ $(j "$c" fich_ok) -eq $(j "$c" frames) ] && [ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" terminators_ok) -ge 1 ] && [ $(j "$c" vch_errors) -eq 0 ] && [ $(j "$r" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
check "Y took the radio's YSF call (RF, N0RADIO, BER 0)" "grep -Eq 'YSF, received RF end of transmission from N0RADIO +to DG-ID 0, [0-9.]+ seconds, BER: 0.0%' y/mmdvmhost.log"
c=$(./dmr_check check-air d/tx.rec.2); r=$(dsd d/tx.rec.2.ambe d2.a49); m=$(same d2.a49); echo "D, call 2: $c"
check "YSF -> DMR: D transmitted the call from 3100001 to TG 9, and all $m voice frames bit-exact, no FEC errors" "grep -q 'DMR Slot 2, received network voice header from 3100001 to TG 9' d/mmdvmhost.log && [ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" terminators_ok) -ge 1 ] && [ $(j "$c" src) -eq 3100001 ] && [ $(j "$r" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
c=$(./nxdn_check check n/tx.rec.2); m=$(same n/tx.rec.2.ambe); echo "N, call 2: $c"
check "YSF -> NXDN: N transmitted the call with every frame valid, and all $m voice frames bit-exact" "[ $(j "$c" lich_ok) -eq $(j "$c" frames) ] && [ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" trailers_ok) -ge 1 ] && [ $(j "$c" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
curl -s 127.0.0.1:18090/api/v1/systems > status.json
check "Y took the radio's V/D mode 1 call too (RF, N0RADIO, BER 0)" "[ \$(grep -Ec 'YSF, received RF end of transmission from N0RADIO +to DG-ID 0, [0-9.]+ seconds, BER: 0.0%' y/mmdvmhost.log) -eq 2 ]"
c=$(./dmr_check check-air d/tx.rec.3); r=$(dsd d/tx.rec.3.ambe d3.a49); m=$(same d3.a49); echo "D, call 3: $c"
check "YSF V/D mode 1 -> DMR: D transmitted the call from 3100001 to TG 9, and all $m voice frames bit-exact, no FEC errors" "[ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" terminators_ok) -ge 1 ] && [ $(j "$c" src) -eq 3100001 ] && [ $(j "$r" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
c=$(./nxdn_check check n/tx.rec.3); m=$(same n/tx.rec.3.ambe); echo "N, call 3: $c"
check "YSF V/D mode 1 -> NXDN: N transmitted the call with every frame valid, and all $m voice frames bit-exact" "[ $(j "$c" lich_ok) -eq $(j "$c" frames) ] && [ $(j "$c" headers_ok) -ge 1 ] && [ $(j "$c" trailers_ok) -ge 1 ] && [ $(j "$c" fec_errors) -eq 0 ] && [ $m = 300/300 ]"
check "transcoder: 1800 frames passed without decoding, no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:A']['clients']; print('   ', c); sys.exit(not (c['passed']==1800 and c['codec_errors']==0 and c['refused']==0))\""
check "no errors in the hosts' or gateways' logs" "! grep -E '^E:' */mmdvmhost.log d/dmrgateway.log n/nxdngateway.log y/ysfgateway.log"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
