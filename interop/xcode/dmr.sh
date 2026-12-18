#!/usr/bin/env bash
# Cross-mode interop: analog (USRP) <-> DMR (AMBE+2) through OLU's transcoder and the tcd
# provider, with HBlink3 as the DMR network peer. Every burst OLU makes is read back by MMDVMHost's
# own DMR classes (dmr_check.cpp: sync, slot type, EMB, full and embedded LC), and its voice by an
# on-air decoder (DSD's DMR interleave tables + mbelib). The DMR talker's call is built by
# MMDVMHost's classes too. Loopback only.
#   HBLINK_DIR=... PYTHON=... MMDVMHOST=/path/MMDVMHost-checkout TCD_LIB=/path/libolu_tcd.so \
#   MBE=/path/libmbe.so DSD=/path/dsd-checkout [JSON_INC=dir-with-nlohmann] [OUT=dir] interop/xcode/dmr.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
: "${HBLINK_DIR:?}" "${PYTHON:?}" "${MMDVMHOST:?}" "${TCD_LIB:?}" "${MBE:?}" "${DSD:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-dmr --example fake_repeater || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
olud=$root/target/release/olud
station=$root/target/release/examples/usrp_station
fr=$root/target/release/examples/fake_repeater
M=$MMDVMHOST
g++ -std=c++17 -O1 -w -DUSE_DMR -I"$M" ${JSON_INC:+-I"$JSON_INC"} "$here/dmr_check.cpp" "$M"/DMREMB.cpp "$M"/DMREmbeddedData.cpp "$M"/DMRFullLC.cpp \
  "$M"/DMRLC.cpp "$M"/DMRSlotType.cpp "$M"/DMRCSBK.cpp "$M"/Sync.cpp "$M"/BPTC19696.cpp "$M"/RS129.cpp "$M"/Golay2087.cpp "$M"/QR1676.cpp \
  "$M"/Hamming.cpp "$M"/CRC.cpp "$M"/Utils.cpp -o "$OUT/dmr_check" || exit 1
# Quiet speech (peak 2000), so that mbelib, the independent decoder, does not clip.
python3 "$here/speech.py" "$OUT/speech.pcm" 6 2000
OLU_TCD_LIB=$TCD_LIB "$root/target/release/examples/codec_file" enc ambe2-dmr < "$OUT/speech.pcm" > "$OUT/talker.ambe"
"$OUT/dmr_check" build 3120999 9 "$OUT/talker.ambe" "$OUT/talker.rec" || exit 1
sed "s|@TCD@|$TCD_LIB|" "$here/dmr/olu.toml" > "$OUT/olu.toml"

cd "$OUT"
echo '{}' | tee peer_ids.json subscriber_ids.json talkgroup_ids.json >/dev/null
(cd "$HBLINK_DIR" && exec "$PYTHON" -u bridge.py -c "$here/dmr/hblink.cfg" -r "$here/dmr/rules.py") > hblink.log 2>&1 &
H=$!
sleep 2
RUST_LOG=info "$olud" run --config "$OUT/olu.toml" > olud.log 2>&1 &
O=$!
trap 'kill $H $O 2>/dev/null; wait $H $O 2>/dev/null' EXIT
sleep 6

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
score() { python3 "$here/compare.py" "$OUT/speech.pcm" "$1"; }
j() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }
dsd() { python3 "$here/dsd_dec.py" "$DSD" "$MBE" dmr "$1" "$2"; }

check "transcoder running with the tcd provider" "grep -q 'tcd provider loaded' olud.log && grep -q 'cross bridge started' olud.log"
check "OLU peer HBUP logged in to HBlink3 MASTER-X" "curl -s 127.0.0.1:18086/api/v1/systems | grep -q '\"HBUP\":{[^}]*\"state\":\"connected'"
t=$(dsd talker.ambe talker.pcm); echo "fixture as DMR AMBE+2, on-air decoder: $t $(score talker.pcm)"
check "the talker's call: MMDVMHost-built bursts read back clean" "$OUT/dmr_check check talker.rec | grep -q '\"headers_ok\":1,\"terminators\":1,\"terminators_ok\":1'"

# 1: the USRP station speaks for 6 s; a repeater on OLU's master and one on HBlink3 record.
$fr 127.0.0.1:62110 3120001 oluxcode 13 record:r1.rec > s1-r1.jsonl &
L1=$!
$fr 127.0.0.1:62210 3120002 hbxcode 13 record:r2.rec > s1-r2.jsonl &
L2=$!
sleep 3
"$station" 32431 127.0.0.1:34431 9 play:speech.pcm > s1-usrp.json
wait $L1 $L2
for r in r1 r2; do
  c=$("$OUT/dmr_check" check $r.rec); d=$(dsd $r.rec.ambe $r.pcm); s=$(score $r.pcm)
  echo "USRP->DMR at $r: $c"; echo "   voice: $d $s"
  v=$(j "$c" voice); a=$(( (v + 5) / 6 ))
  check "USRP->DMR ($r): one header and one terminator, LC group TG9 from 3100001 (MMDVMHost)" "[ $(j "$c" headers_ok) -eq 1 ] && [ $(j "$c" terminators_ok) -eq 1 ] && [ $(j "$c" src) -eq 3100001 ] && [ $(j "$c" dst) -eq 9 ] && [ $(j "$c" flco) -eq 0 ]"
  check "USRP->DMR ($r): $v bursts in A-F order, sync on every A, EMB and LCSS right on every B-F, embedded LC in every superframe" "[ $v -ge 100 ] && [ $(j "$c" sequence_ok) -eq $v ] && [ $(j "$c" sync_ok) -eq $a ] && [ $(j "$c" emb_ok) -eq $((v - a)) ] && [ $(j "$c" lcss_ok) -eq $((v - a)) ] && [ $(j "$c" pi) -eq 0 ] && [ $(j "$c" embedded_lc_ok) -ge $((v / 6)) ]"
  check "USRP->DMR ($r): voice FEC-clean under the on-air decoder, speech kept (corr >= 0.85)" "[ $(j "$d" fec_errors) -eq 0 ] && python3 -c 'import sys; sys.exit(not $(j "$s" envelope_corr) >= 0.85)'"
done

# 2: the repeater on HBlink3 talks (MMDVMHost-built call); OLU decodes it to the USRP station
# and passes it unchanged to the repeater on its own master.
"$station" 32431 127.0.0.1:34431 14 rec:s2-usrp.pcm > s2-usrp.json &
L=$!
$fr 127.0.0.1:62110 3120001 oluxcode 14 record:s2-r1.rec > s2-r1.jsonl &
L1=$!
sleep 1
$fr 127.0.0.1:62210 3120002 hbxcode 12 send:3120999:9:1:777 bursts:talker.rec > s2-r2.jsonl
wait $L $L1
s=$(score s2-usrp.pcm); echo "DMR(HBlink3)->USRP: $s"
check "DMR->USRP: HBlink3's call, decoded by OLU, is the speech sent (corr >= 0.85, level within 6 dB)" "python3 -c 'import sys; sys.exit(not ($(j "$s" envelope_corr) >= 0.85 and abs($(j "$s" level_db)) <= 6))'"
check "DMR->USRP: the call ends with an unkey" "grep -q '\"rx_unkey\":[1-9]' s2-usrp.json"
n=$(( $(stat -c %s talker.rec) / 34 ))
check "DMR->DMR on the same bridge: OLU's master repeater gets all $n frames with the voice untouched" "[ \$(( \$(stat -c %s s2-r1.rec) / 34 )) -eq $n ] && cmp -s <(python3 -c \"import sys; d=open('talker.rec','rb').read(); sys.stdout.buffer.write(b''.join(d[i+1:i+14]+d[i+20:i+35] for i in range(34,len(d)-34,34)))\") <(python3 -c \"import sys; d=open('s2-r1.rec','rb').read(); sys.stdout.buffer.write(b''.join(d[i+1:i+14]+d[i+20:i+35] for i in range(34,len(d)-34,34)))\")"
curl -s 127.0.0.1:18086/api/v1/systems > status.json
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:Q']['clients']; sys.exit(not (c['codec_errors']==0 and c['refused']==0 and c['frames_in']>0))\""

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
