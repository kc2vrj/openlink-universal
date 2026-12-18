#!/usr/bin/env bash
# Cross-mode matrix test: one OLU cross bridge joins DMR, NXDN, YSF and P25 repeaters (MMDVMHost on
# emulated modems, through DMRGateway, NXDNGateway, YSFGateway and P25Gateway), D-STAR and M17
# (urfd), and analog (a USRP station). Each mode talks in turn with the same speech; every other
# mode's output is decoded by an independent decoder and scored against the speech:
#   DMR   MMDVMHost's transmitted bursts (dmr_check, MMDVMHost's classes) -> DSD tables + mbelib
#   NXDN  MMDVMHost's transmitted frames (nxdn_check) -> mbelib
#   YSF   MMDVMHost's transmitted frames (ysf_check; voice taken out by urfd's classes) -> DSD + mbelib
#   P25   MMDVMHost's transmitted frames (p25_check) -> mbelib
#   D-STAR  what urfd sends a station on module C -> DSD tables + mbelib
#   M17   what urfd sends a station on module A -> the reference Codec2 decoder (c2dec)
#   USRP  the audio the station receives
#   IAX2  (with AST set) OLU's AllStar node 1998 links to an app_rpt node 1999 in Asterisk, whose
#         radio is a USRP station: what that station receives (interop/iax2's Asterisk setup)
# A direction passes with no FEC errors where the decoder counts them and an envelope correlation
# of at least 0.85 (compare.py). Loopback only; nothing radiates.
#   MMDVMHOST_BIN=.../MMDVM-Host DMRGATEWAY_BIN=.../DMRGateway NXDNCLIENTS=... YSFCLIENTS=... \
#   P25CLIENTS=... MMDVMHOST=/path/MMDVMHost-checkout URFD=/path/urfd URFD_SRC=/path/urfd-checkout \
#   C2=/path/codec2/build/src TCD_LIB=... MBE=... DSD=/path/dsd-checkout [AST=/asterisk/prefix] \
#   [JSON_INC=...] [OUT=dir] \
#   interop/matrix/matrix.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
xc=$root/interop/xcode
mm=$root/interop/mmdvm
: "${MMDVMHOST_BIN:?}" "${DMRGATEWAY_BIN:?}" "${NXDNCLIENTS:?}" "${YSFCLIENTS:?}" "${P25CLIENTS:?}" "${MMDVMHOST:?}" "${URFD:?}" "${URFD_SRC:?}" "${C2:?}" "${TCD_LIB:?}" "${MBE:?}" "${DSD:?}"
OUT=${OUT:-$(mktemp -d)}
mkdir -p "$OUT"/d "$OUT"/n "$OUT"/y "$OUT"/p "$OUT"/cells
cd "$root"
cargo build -q --release -p olud || exit 1
cargo build -q --release -p olu-codec --example codec_file || exit 1
cargo build -q --release -p olu-usrp --example usrp_station || exit 1
cargo build -q --release -p olu-dstar --example dstar_station || exit 1
cargo build -q --release -p olu-m17 --example m17_radio || exit 1
ex=$root/target/release/examples
M=$MMDVMHOST
U=$URFD_SRC/reflector
J=${JSON_INC:+-I"$JSON_INC"}
g++ -std=c++17 -O1 -w -DUSE_DMR -I"$M" $J "$xc/dmr_check.cpp" "$M"/DMREMB.cpp "$M"/DMREmbeddedData.cpp "$M"/DMRFullLC.cpp \
  "$M"/DMRLC.cpp "$M"/DMRSlotType.cpp "$M"/DMRCSBK.cpp "$M"/Sync.cpp "$M"/BPTC19696.cpp "$M"/RS129.cpp "$M"/Golay2087.cpp "$M"/QR1676.cpp \
  "$M"/Hamming.cpp "$M"/CRC.cpp "$M"/Utils.cpp -o "$OUT/dmr_check" || exit 1
sed -n '/^const unsigned char SCRAMBLER\[\] = {/,/};/p' "$M/NXDNControl.cpp" > "$OUT/nxdn_scrambler.h"
[ -s "$OUT/nxdn_scrambler.h" ] || { echo "no NXDN scrambler table in $M/NXDNControl.cpp" >&2; exit 1; }
g++ -std=c++17 -O1 -w -DUSE_NXDN -I"$M" -I"$OUT" $J "$mm/nxdn_check.cpp" "$M"/NXDNAudio.cpp "$M"/NXDNFACCH1.cpp \
  "$M"/NXDNSACCH.cpp "$M"/NXDNLICH.cpp "$M"/NXDNConvolution.cpp "$M"/NXDNCRC.cpp "$M"/AMBEFEC.cpp "$M"/Golay24128.cpp "$M"/Hamming.cpp \
  "$M"/Sync.cpp "$M"/Utils.cpp -o "$OUT/nxdn_check" || exit 1
g++ -std=c++17 -O1 -w -DUSE_YSF -I"$M" $J "$mm/ysf_check.cpp" "$M"/YSFFICH.cpp "$M"/YSFPayload.cpp "$M"/YSFConvolution.cpp \
  "$M"/Golay24128.cpp "$M"/CRC.cpp "$M"/Sync.cpp "$M"/Utils.cpp "$M"/AMBEFEC.cpp "$M"/Hamming.cpp -o "$OUT/ysf_check" || exit 1
g++ -std=c++17 -O1 -w -I"$U" "$mm/ysf_vch.cpp" "$U"/YSFFich.cpp "$U"/YSFPayload.cpp "$U"/YSFConvolution.cpp "$U"/YSFUtils.cpp \
  "$U"/Golay24128.cpp "$U"/CRC.cpp "$U"/Utils.cpp -o "$OUT/ysf_vch" || exit 1
g++ -std=c++17 -O1 -w -DUSE_P25 -I"$M" $J "$mm/p25_check.cpp" "$M"/P25Data.cpp "$M"/P25Audio.cpp "$M"/P25NID.cpp \
  "$M"/P25LowSpeedData.cpp "$M"/P25Utils.cpp "$M"/P25Trellis.cpp "$M"/RS634717.cpp "$M"/BCH.cpp "$M"/AMBEFEC.cpp "$M"/Golay24128.cpp \
  "$M"/Hamming.cpp "$M"/Sync.cpp "$M"/Utils.cpp "$M"/CRC.cpp -o "$OUT/p25_check" || exit 1
cd "$OUT"

# The talkers' voice: the speech encoded once per vocoder (tcd, Codec2's reference encoder), and
# built into each mode's radio call by the independent classes.
python3 "$xc/speech.py" speech.pcm 6 2000
enc() { OLU_TCD_LIB=$TCD_LIB "$ex/codec_file" enc "$1" < speech.pcm > "$2"; }
enc ambe2 talker.a49; enc ambe2-dmr talker.a72; enc imbe talker.imbe; enc ambe-dstar talker.dstar
# (Not named .c2: c2enc gives such a file a header.)
"$C2/c2enc" 3200 speech.pcm talker.bit 2>/dev/null
./dmr_check build 3120999 9 talker.a72 talker.drec || exit 1
./dmr_check wakeup 3120999 wakeup.bin || exit 1
./nxdn_check build 4001 10200 talker.a49 talker.nrec || exit 1
./ysf_vch build N0RADIO talker.a72 talker.yrec > /dev/null || exit 1
./p25_check build 3120999 10200 talker.imbe talker.prec || exit 1

# Repeater stacks: D 401xx, N 402xx, Y 403xx, P 404xx.
sub() {
  local b=$1 dmr=$2 nxdn=$3 ysf=$4 p25=$5 dir=$6
  sed -e "s|@RUN@|$OUT/$dir|g; s|@MQTT@|18839|g; s|@MODEM_PORT@|${b}00|g; s|@HOST_MODEM_PORT@|${b}01|g; s|@DMR@|$dmr|g; s|@NXDN@|$nxdn|g; s|@YSF@|$ysf|g; s|@P25@|$p25|g; s|@HOST_DMR_PORT@|${b}02|g; s|@GW_PORT@|${b}03|g; s|@HOST_P25_PORT@|${b}04|g; s|@P25GW_PORT@|${b}05|g; s|@HOST_NXDN_PORT@|${b}06|g; s|@NXGW_PORT@|${b}07|g; s|@HOST_YSF_PORT@|${b}10|g; s|@YSFGW_PORT@|${b}11|g; s|@OLU_PORT@|62120|g; s|@OLU_PASS@|olurptr|g; s|@TCD@|$TCD_LIB|g" "$7"
}
sub 401 1 0 0 0 d "$mm/mmdvm.ini" > d/mmdvm.ini; sub 401 1 0 0 0 d "$mm/dmrgateway.ini" > d/dmrgateway.ini
sub 402 0 1 0 0 n "$mm/mmdvm.ini" > n/mmdvm.ini; sub 402 0 1 0 0 n "$mm/nxdngateway.ini" > n/nxdngateway.ini
sub 403 0 0 1 0 y "$mm/mmdvm.ini" > y/mmdvm.ini; sub 403 0 0 1 0 y "$mm/ysfgateway.ini" > y/ysfgateway.ini
sub 404 0 0 0 1 p "$mm/mmdvm.ini" > p/mmdvm.ini; sub 404 0 0 0 1 p "$mm/p25gateway.ini" > p/p25gateway.ini
sub 400 0 0 0 0 . "$here/olu-matrix.toml" > olu.toml
touch {d,n,y,p}/DMRIds.dat {d,n,y,p}/NXDN.csv n/none.txt p/none.txt y/FCSRooms.txt
cp "$mm/NXDNHosts.json" n/; cp "$mm/YSFHosts.json" y/; cp "$mm/P25Hosts.json" p/

# DVSI=1: AMBE through OLU's DVSI provider and the chip emulator (an AMBEserver with an
# AMBE-3003, vocoding with tcd) instead of the tcd provider; IMBE stays on tcd.
if [ -n "${DVSI:-}" ]; then
  cat >> olu.toml <<'TOML'

[[codecs.dvsi]]
name = "ambeserver"
server = "127.0.0.1:22470"
channels = 3
TOML
fi

run=$OUT/urfd-run
mkdir -p "$run"
: > "$run/empty.dat"
for f in blacklist interlink terminal; do : > "$run/urfd.$f"; done
printf '*\n' > "$run/urfd.whitelist"
sed "s|@RUN@|$run|g" "$root/interop/urfd/urfd.ini" > "$run/urfd.ini"
if [ -n "${AST:-}" ]; then
  mkdir -p ast/{etc,var/lib,var/spool,run,log}
  for f in "$root"/interop/iax2/asterisk/*.conf; do sed "s|@RUN@|$OUT/ast|g; s|@AST@|$AST|g" "$f" > "ast/etc/$(basename "$f")"; done
  sed -i 's|"MUP:A"\]|"MUP:A", "ASL"]|' olu.toml
  cat >> olu.toml <<'TOML'

# IAX2: AllStar node 1998 links to app_rpt node 1999 (Asterisk on 4569).
[[system]]
name = "ASL"
mode = "iax2"
profile = "allstar"
node = "1998"
listen = "127.0.0.1:4570"

[[system.call]]
to = "127.0.0.1:4569"
exten = "1999"

[[system.accept]]
exten = "1998"
from = ["1999"]
TOML
fi

# Who talks when (seconds after the modems start), in this order.
SRC=(dmr nxdn ysf p25 dstar m17 usrp)
[ -n "${AST:-}" ] && SRC+=(iax2)
SINKS=("${SRC[@]}")
declare -A NAME=([dmr]=DMR [nxdn]=NXDN [ysf]=YSF [p25]=P25 [dstar]=D-STAR [m17]=M17 [usrp]=USRP [iax2]=IAX2)
at() { echo $((30 + 16 * $1)); }
END=$(( $(at ${#SRC[@]}) + 30 ))

"$URFD" "$run/urfd.ini" > urfd.log 2>&1 & P=($!)
[ -n "${DVSI:-}" ] && { python3 "$root/interop/dvsi/dvsi_emu.py" --tcd "$TCD_LIB" --udp 127.0.0.1:22470 --channels 3 --log dvsi.log > dvsi.out 2>&1 & P+=($!); }
[ -n "${AST:-}" ] && { "$AST/sbin/asterisk" -C "$OUT/ast/etc/asterisk.conf" -f > asterisk.log 2>&1 & P+=($!); sleep 6; }
sleep 2
RUST_LOG=info "$root/target/release/olud" run --config olu.toml > olud.log 2>&1 & P+=($!)
T0=$(date +%s.%N)
python3 "$mm/modem_emu.py" 40100 40101 $END txdmr:d/tx.rec wakeup:wakeup.bin:$(( $(at 0) - 1 )) rxdmr:talker.drec:2:$(at 0) > d/modem.json & P+=($!)
python3 "$mm/modem_emu.py" 40200 40201 $END txnxdn:n/tx.rec rxnxdn:talker.nrec:$(at 1) > n/modem.json & P+=($!)
python3 "$mm/modem_emu.py" 40300 40301 $END txysf:y/tx.rec rxysf:talker.yrec:$(at 2) > y/modem.json & P+=($!)
python3 "$mm/modem_emu.py" 40400 40401 $END txp25:p/tx.rec rxp25:talker.prec:$(at 3) > p/modem.json & P+=($!)
sleep 1
(cd d && exec "$DMRGATEWAY_BIN" dmrgateway.ini > dmrgateway.log 2>&1) & P+=($!)
(cd n && exec "$NXDNCLIENTS/NXDNGateway/NXDNGateway" nxdngateway.ini > nxdngateway.log 2>&1) & P+=($!)
(cd p && exec "$P25CLIENTS/P25Gateway/P25Gateway" p25gateway.ini > p25gateway.log 2>&1) & P+=($!)
for s in d n y p; do (cd $s && exec "$MMDVMHOST_BIN" mmdvm.ini > mmdvmhost.log 2>&1) & P+=($!); done
sleep 1
(cd y && exec "$YSFCLIENTS/YSFGateway/YSFGateway" ysfgateway.ini > ysfgateway.log 2>&1) & P+=($!)
trap 'kill ${P[*]} 2>/dev/null; wait 2>/dev/null' EXIT

pass=0; fail=0
check() { if eval "$2"; then echo "PASS $1"; pass=$((pass+1)); else echo "FAIL $1"; fail=$((fail+1)); fi; }
j() { python3 -c "import json,sys; print(json.loads(sys.argv[1]).get(sys.argv[2], 0))" "$1" "$2"; }
until_t() { python3 -c "import sys,time; time.sleep(max(0.0, float(sys.argv[1]) + float(sys.argv[2]) - time.time()))" "$T0" "$1"; }
size() { stat -c %s "$1" 2>/dev/null || echo 0; }
# split FILE REC N...: cuts a recording at the sizes it had between the calls, into FILE.1, FILE.2...
split() { python3 -c "
import sys
d, rec = open(sys.argv[1], 'rb').read(), int(sys.argv[2])
cuts = [0] + [n - n % rec for n in map(int, sys.argv[3:])] + [len(d)]
for i in range(len(cuts) - 1): open(sys.argv[1] + f'.{i + 1}', 'wb').write(d[cuts[i]:cuts[i + 1]])" "$@"; }

until_t 20
check "four MMDVMHosts run on emulated modems" "[ \$(grep -l 'description: OLU test modem emulator' */mmdvmhost.log | wc -l) -eq 4 ]"
curl -s 127.0.0.1:18092/api/v1/systems > status0.json
check "DMRGateway, NXDNGateway, YSFGateway and P25Gateway linked to OLU" "grep -q 'OLU, Logged into the master successfully' d/dmrgateway.log && [ \$(grep -o '\"state\":\"TG 10200: 1 gateways\"' status0.json | wc -l) -eq 2 ] && grep -q '\"state\":\"1 gateways\"' status0.json"
check "OLU linked to urfd (D-STAR module C, M17 module A)" "grep -q '\"XUP\":{[^}]*\"state\":\"linked' status0.json && grep -q '\"MUP\":{[^}]*\"state\":\"linked' status0.json"
[ -n "${AST:-}" ] && check "OLU's node 1998 linked to app_rpt node 1999" "python3 -c \"import json,sys; c=json.load(open('status0.json'))['ASL'].get('clients') or []; sys.exit(not any(x['remote'].startswith('1999') and x['state']=='up' for x in c))\""

ds="$ex/dstar_station dextra"
declare -A cut_d cut_n cut_y cut_p
for k in "${!SRC[@]}"; do
  src=${SRC[$k]}; t=$(at $k)
  until_t $((t - 2))
  echo "call $((k + 1)): ${NAME[$src]} talks at ${t} s"
  L=()
  [ "$src" != dstar ] && { $ds 127.0.0.1:31001 N0DSL B C 15 record:"cells/$src.dstar" > "cells/$src.dstar.jsonl" & L+=($!); }
  [ "$src" != m17 ] && { "$ex/m17_radio" 127.0.0.1:17100 N0MSL A 15 record:"cells/$src.m17" > "cells/$src.m17.jsonl" & L+=($!); }
  [ "$src" != usrp ] && { "$ex/usrp_station" 32491 127.0.0.1:34491 15 rec:"cells/$src.usrp.pcm" > "cells/$src.usrp.json" & L+=($!); }
  [ -n "${AST:-}" ] && [ "$src" != iax2 ] && { "$ex/usrp_station" 32301 127.0.0.1:34301 15 rec:"cells/$src.iax2.pcm" > "cells/$src.iax2.json" & L+=($!); }
  until_t $t
  case $src in
    dstar) $ds 127.0.0.1:31001 W1AW B C 12 send:W1AW:"XRF999 C":5e6f:300 ambe:talker.dstar > cells/talker.dstar.jsonl ;;
    m17) "$ex/m17_radio" 127.0.0.1:17100 K1ABC A 12 send:"URF999  A":5a5a:0 payload:talker.bit > cells/talker.m17.jsonl ;;
    usrp) "$ex/usrp_station" 32491 127.0.0.1:34491 12 play:speech.pcm > cells/talker.usrp.json ;;
    iax2) "$ex/usrp_station" 32301 127.0.0.1:34301 12 play:speech.pcm > cells/talker.iax2.json ;;
  esac
  wait "${L[@]}" 2>/dev/null
  until_t $((t + 14))
  cut_d[$k]=$(size d/tx.rec); cut_n[$k]=$(size n/tx.rec); cut_y[$k]=$(size y/tx.rec); cut_p[$k]=$(size p/tx.rec)
done
curl -s 127.0.0.1:18092/api/v1/systems > status.json
# Everything stops before the modems do, so the hosts' logs end clean.
kill "${P[@]}" 2>/dev/null; wait 2>/dev/null
cuts() { local -n c=$1; for ((k = 0; k < ${#SRC[@]} - 1; k++)); do printf '%s ' "${c[$k]}"; done; }
split d/tx.rec 34 $(cuts cut_d); split n/tx.rec 48 $(cuts cut_n); split y/tx.rec 120 $(cuts cut_y)
# P25 records vary in length: cut on record boundaries.
python3 - p/tx.rec $(cuts cut_p) <<'PY'
import sys
d = open(sys.argv[1], "rb").read(); want = list(map(int, sys.argv[2:])); starts = [0]; o = 0
while o + 2 <= len(d):
    o += 2 + d[o]; starts.append(min(o, len(d)))
cuts = [0] + [max(s for s in starts if s <= n) for n in want] + [len(d)]
for i in range(len(cuts) - 1): open(f"{sys.argv[1]}.{i + 1}", "wb").write(d[cuts[i]:cuts[i + 1]])
PY

# decode SINK CALL -> writes cells/SRC-SINK.pcm, prints "fec_errors detail".
decode() {
  local sink=$1 k=$2 src=${SRC[$2]} o="cells/${SRC[$2]}-$1.pcm" n=$(($2 + 1)) c r
  case $sink in
    dmr) c=$(./dmr_check check-air d/tx.rec.$n); r=$(python3 "$xc/dsd_dec.py" "$DSD" "$MBE" dmr d/tx.rec.$n.ambe "$o")
         echo "$(j "$r" fec_errors) bursts:$(j "$c" voice),headers_ok:$(j "$c" headers_ok),src:$(j "$c" src)" ;;
    nxdn) c=$(./nxdn_check check n/tx.rec.$n); r=$(python3 "$xc/dsd_dec.py" - "$MBE" ambe49 n/tx.rec.$n.ambe "$o")
         echo "$(( $(j "$c" fec_errors) + $(j "$c" frames) - $(j "$c" lich_ok) )) frames:$(j "$c" frames),lich_ok:$(j "$c" lich_ok)" ;;
    ysf) c=$(./ysf_check y/tx.rec.$n); ./ysf_vch decode y/tx.rec.$n cells/$src-ysf.a72 > /dev/null; r=$(python3 "$xc/dsd_dec.py" "$DSD" "$MBE" dmr cells/$src-ysf.a72 "$o")
         echo "$(( $(j "$c" vch_errors) + $(j "$r" fec_errors) + $(j "$c" frames) - $(j "$c" fich_ok) )) frames:$(j "$c" frames),vd2:$(j "$c" vd2)" ;;
    p25) c=$(./p25_check check p/tx.rec.$n); python3 "$xc/mbe_dec.py" "$MBE" imbe p/tx.rec.$n.imbe "$o" > /dev/null
         echo "$(( $(j "$c" fec_errors) + $(j "$c" frames) - $(j "$c" nid_ok) )) ldu:$(( $(j "$c" ldu1_ok) + $(j "$c" ldu2_ok) )),src:$(j "$c" src)" ;;
    dstar) r=$(python3 "$xc/dsd_dec.py" "$DSD" "$MBE" dstar cells/$src.dstar "$o")
         echo "$(( $(j "$r" fec_errors) + $(j "$r" fec_errors2) )) frames:$(j "$r" frames)" ;;
    m17) "$C2/c2dec" 3200 cells/$src.m17 "$o" 2>/dev/null
         echo "0 m17_frames:$(grep -c '"event":"frame"' cells/$src.m17.jsonl)" ;;
    usrp|iax2) cp cells/$src.$sink.pcm "$o" 2>/dev/null || : > "$o"
         echo "0 unkey:$(j "$(cat cells/$src.$sink.json)" rx_unkey)" ;;
  esac
}

{
  printf '| from \\ to |'; for s in "${SINKS[@]}"; do printf ' %s |' "${NAME[$s]}"; done; echo
  printf '|---|'; for s in "${SINKS[@]}"; do printf -- '---|'; done; echo
} > matrix.md
for k in "${!SRC[@]}"; do
  src=${SRC[$k]}
  row="| ${NAME[$src]} |"
  for sink in "${SINKS[@]}"; do
    if [ "$sink" = "$src" ]; then row="$row — |"; continue; fi
    d=$(decode "$sink" $k); fec=${d%% *}
    q=$(python3 "$xc/compare.py" speech.pcm "cells/$src-$sink.pcm"); corr=$(j "$q" envelope_corr)
    echo "   ${NAME[$src]} -> ${NAME[$sink]}: fec $fec (${d#* }) $q"
    check "${NAME[$src]} -> ${NAME[$sink]}: decoded independently, no FEC errors, corr $corr >= 0.85" "[ \"$fec\" -eq 0 ] && python3 -c 'import sys; sys.exit(not $corr >= 0.85)'"
    row="$row $corr |"
  done
  echo "$row" >> matrix.md
done
cat matrix.md
check "transcoder status: no codec errors, nothing refused" "python3 -c \"import json,sys; c=json.load(open('status.json'))['xc:M']['clients']; print('   ', c); sys.exit(not (c['codec_errors']==0 and c['refused']==0))\""
[ -n "${DVSI:-}" ] && check "DVSI: the chip emulator encoded and decoded the AMBE streams, no refused packets" "grep stats dvsi.log | tail -1 | python3 -c \"import ast,sys; s=ast.literal_eval(sys.stdin.read().split('stats',1)[1].strip()); print('   ', s); sys.exit(not (s['encoded'] > 3000 and s['decoded'] > 1000 and s['bad'] == 0))\""
check "no errors in the hosts' or gateways' logs" "! grep -E '^E:' */mmdvmhost.log d/dmrgateway.log n/nxdngateway.log y/ysfgateway.log p/p25gateway.log"

echo "passed $pass failed $fail (logs in $OUT)"
[ "$fail" -eq 0 ]
