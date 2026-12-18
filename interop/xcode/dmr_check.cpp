// DMR burst checker for OLU's cross-mode tests, built against an MMDVMHost checkout so that every
// field is read (or written) by that implementation rather than OLU's:
//   dmr_check check RECORDS          -> JSON summary; writes RECORDS.ambe (27 bytes per voice burst)
//   dmr_check build SRC DST AMBE OUT -> a group call (header, voice A-F..., terminator) as records
//   dmr_check check-air RECORDS     -> as check, for bursts taken off the air: each burst's kind
//                                      comes from its own sync and slot type, not the flags byte
//   dmr_check wakeup SRC OUT        -> a radio's Downlink Activate CSBK, as the 34 bytes a modem
//                                      passes on (control byte 0xC3, then the burst)
// A record is 34 bytes: the DMRD flags byte (slot, call type, frame type, data type / voice
// sequence), then the 33-byte burst. Compile: see dmr.sh.
#include "DMRDefines.h"
#include "DMREMB.h"
#include "DMREmbeddedData.h"
#include "DMRFullLC.h"
#include "DMRLC.h"
#include "DMRCSBK.h"
#include "DMRSlotType.h"
#include "Sync.h"
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

// The library logs through this; the checker reports for itself.
void Log(unsigned int, const char*, ...) {}

static const unsigned CC = 1U;

static void put_ambe(unsigned char* p, const unsigned char* f27) {
    // Voice bits 0..107 -> burst bits 0..107, 108..215 -> 156..263.
    for (unsigned n = 0; n < 216; n++) {
        bool v = f27[n / 8] & (0x80 >> (n % 8));
        unsigned at = n < 108 ? n : n + 48;
        if (v) p[at / 8] |= 0x80 >> (at % 8); else p[at / 8] &= ~(0x80 >> (at % 8));
    }
}

static void get_ambe(const unsigned char* p, unsigned char* f27) {
    memset(f27, 0, 27);
    for (unsigned n = 0; n < 216; n++) {
        unsigned at = n < 108 ? n : n + 48;
        if (p[at / 8] & (0x80 >> (at % 8))) f27[n / 8] |= 0x80 >> (n % 8);
    }
}

static bool sync_is(const unsigned char* p, bool audio) {
    unsigned char a[33], b[33];
    memcpy(a, p, 33); memcpy(b, p, 33);
    if (audio) CSync::addDMRAudioSync(b, true); else CSync::addDMRDataSync(b, true);
    return memcmp(a, b, 33) == 0;
}

static int check(const char* path, bool air) {
    FILE* f = fopen(path, "rb");
    if (!f) return 2;
    std::string out = std::string(path) + ".ambe";
    FILE* o = fopen(out.c_str(), "wb");
    unsigned char r[34];
    unsigned hdr = 0, hdr_ok = 0, term = 0, term_ok = 0, voice = 0, sync_ok = 0, emb_ok = 0, lcss_ok = 0, emb_lc = 0, pi = 0, seq_ok = 0;
    unsigned lc_src = 0, lc_dst = 0, flco = 99, last_n = 5;
    CDMREmbeddedData emb;
    CDMRFullLC full;
    while (fread(r, 1, 34, f) == 34) {
        unsigned ft = (r[0] >> 4) & 3, dt = r[0] & 0x0F;
        unsigned char* p = r + 1;
        if (air) {
            if (sync_is(p, false)) { CDMRSlotType st; st.putData(p); ft = 2; dt = st.getDataType(); }
            else if (sync_is(p, true)) { ft = 1; dt = 0; }
            else { ft = 0; dt = (last_n + 1) % 6; if (dt == 0) dt = 6; }  // 6: not after an A
        }
        if (ft == 2 && (dt == DT_VOICE_LC_HEADER || dt == DT_TERMINATOR_WITH_LC)) {
            CDMRSlotType st; st.putData(p);
            CDMRLC* lc = full.decode(p, dt);
            bool ok = st.getColorCode() == CC && st.getDataType() == dt && sync_is(p, false) && lc != nullptr;
            if (lc) { lc_src = lc->getSrcId(); lc_dst = lc->getDstId(); flco = (unsigned)lc->getFLCO(); delete lc; }
            if (dt == DT_VOICE_LC_HEADER) { hdr++; hdr_ok += ok; } else { term++; term_ok += ok; }
            continue;
        }
        if (ft == 2 || ft == 3) continue;
        voice++;
        unsigned n = ft == 1 ? 0 : dt;
        seq_ok += n == (last_n + 1) % 6;
        last_n = n;
        unsigned char a[27]; get_ambe(p, a); fwrite(a, 1, 27, o);
        if (n == 0) { sync_ok += sync_is(p, true); continue; }
        CDMREMB e; e.putData(p);
        static const unsigned want[6] = {0, 1, 3, 3, 2, 0};
        emb_ok += e.getColorCode() == CC;
        lcss_ok += e.getLCSS() == want[n];
        pi += e.getPI();
        if (emb.addData(p, e.getLCSS())) {
            CDMRLC* lc = emb.getLC();
            if (lc) { emb_lc++; if (lc->getDstId() != lc_dst || lc->getSrcId() != lc_src) emb_lc--; delete lc; }
        }
    }
    fclose(f); fclose(o);
    printf("{\"headers\":%u,\"headers_ok\":%u,\"terminators\":%u,\"terminators_ok\":%u,\"voice\":%u,\"sequence_ok\":%u,"
           "\"sync_ok\":%u,\"emb_ok\":%u,\"lcss_ok\":%u,\"pi\":%u,\"embedded_lc_ok\":%u,\"src\":%u,\"dst\":%u,\"flco\":%u}\n",
           hdr, hdr_ok, term, term_ok, voice, seq_ok, sync_ok, emb_ok, lcss_ok, pi, emb_lc, lc_src, lc_dst, flco);
    return 0;
}

static int build(unsigned src, unsigned dst, const char* in, const char* outp) {
    FILE* f = fopen(in, "rb");
    FILE* o = fopen(outp, "wb");
    if (!f || !o) return 2;
    CDMRLC lc(FLCO::GROUP, src, dst);
    CDMRFullLC full;
    CDMREmbeddedData emb; emb.setLC(lc);
    auto data = [&](unsigned dt) {
        unsigned char r[34] = {0};
        r[0] = (2 << 4) | dt;
        full.encode(lc, r + 1, dt);
        CDMRSlotType st; st.setColorCode(CC); st.setDataType(dt); st.getData(r + 1);
        CSync::addDMRDataSync(r + 1, true);
        fwrite(r, 1, 34, o);
    };
    data(DT_VOICE_LC_HEADER);
    unsigned char a[27];
    for (unsigned k = 0; fread(a, 1, 27, f) == 27; k++) {
        unsigned n = k % 6;
        unsigned char r[34] = {0};
        put_ambe(r + 1, a);
        if (n == 0) {
            r[0] = 1 << 4;
            CSync::addDMRAudioSync(r + 1, true);
        } else {
            r[0] = n;
            static const unsigned lcss[6] = {0, 1, 3, 3, 2, 0};
            emb.getData(r + 1, n);  // 1..4: the LC fragment; 5: nothing (null)
            CDMREMB e; e.setColorCode(CC); e.setPI(false); e.setLCSS(lcss[n]); e.getData(r + 1);
        }
        fwrite(r, 1, 34, o);
    }
    data(DT_TERMINATOR_WITH_LC);
    fclose(f); fclose(o);
    return 0;
}

static int wakeup(unsigned src, const char* outp) {
    unsigned char d[12] = {0xB8, 0x00};  // last block, CSBKO Downlink Activate; FID 0; BS ID 0
    d[7] = src >> 16; d[8] = src >> 8; d[9] = src;
    CDMRCSBK c;
    c.setCSBKData(d);
    unsigned char r[34] = {0};
    r[0] = DMR_IDLE_RX | DMR_SYNC_DATA | DT_CSBK;
    c.get(r + 1);
    CDMRSlotType st; st.setColorCode(CC); st.setDataType(DT_CSBK); st.getData(r + 1);
    CSync::addDMRDataSync(r + 1, false);
    FILE* o = fopen(outp, "wb");
    if (!o) return 2;
    fwrite(r, 1, 34, o);
    fclose(o);
    return 0;
}

int main(int argc, char** argv) {
    if (argc == 3 && !strcmp(argv[1], "check")) return check(argv[2], false);
    if (argc == 3 && !strcmp(argv[1], "check-air")) return check(argv[2], true);
    if (argc == 4 && !strcmp(argv[1], "wakeup")) return wakeup(atoi(argv[2]), argv[3]);
    if (argc == 6 && !strcmp(argv[1], "build")) return build(atoi(argv[2]), atoi(argv[3]), argv[4], argv[5]);
    fprintf(stderr, "usage: dmr_check check|check-air RECORDS | build SRC DST AMBE OUT | wakeup SRC OUT\n");
    return 2;
}
