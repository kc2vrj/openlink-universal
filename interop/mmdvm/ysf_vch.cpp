// YSF voice tool for OLU's repeater test, built against a urfd checkout so that the V/D mode 2
// voice channel is read and written by urfd's conversion rather than OLU's:
//   ysf_vch decode FRAMES OUT    -> each V/D mode 2 frame's five voice frames as 72-bit DMR AMBE+2
//                                   frames (9 bytes each, for an on-air DMR decoder); JSON counts
//   ysf_vch build SRC AMBE OUT   -> a radio's V/D mode 2 call (header, voice, terminator) as
//                                   120-byte frames; AMBE holds 72-bit DMR frames (9 bytes each)
//   ysf_vch build1 SRC AMBE OUT  -> the same call in V/D mode 1: each sub-block 9 bytes of the
//                                   data channel (urfd's writer), then one 72-bit frame as is
// FRAMES and OUT hold 120-byte YSF frames (sync, FICH, payload). Compile: see ysf.sh.
#include "YSFDefines.h"
#include "YSFFich.h"
#include "YSFPayload.h"
#include "YSFUtils.h"
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

static const unsigned LEN = 120;

static int decode(const char* in, const char* outp) {
    FILE* f = fopen(in, "rb");
    FILE* o = fopen(outp, "wb");
    if (!f || !o) return 2;
    unsigned char r[LEN];
    unsigned frames = 0, vd2 = 0, fich_ok = 0;
    while (fread(r, 1, LEN, f) == LEN) {
        frames++;
        CYSFFICH fich;
        if (!fich.decode(r + YSF_SYNC_LENGTH_BYTES)) continue;
        fich_ok++;
        if (fich.getFI() != YSF_FI_COMMUNICATIONS || fich.getDT() != YSF_DT_VD_MODE2) continue;
        vd2++;
        unsigned char a[5][9];
        uint8_t* p[5] = {a[0], a[1], a[2], a[3], a[4]};
        CYsfUtils::DecodeVD2Vchs(r, p);
        fwrite(a, 1, sizeof a, o);
    }
    fclose(f); fclose(o);
    printf("{\"frames\":%u,\"fich_ok\":%u,\"vd2\":%u}\n", frames, fich_ok, vd2);
    return 0;
}

static unsigned char g_dt = YSF_DT_VD_MODE2;

static void start(unsigned char* d, unsigned fi, unsigned fn, unsigned ft) {
    memset(d, 0, LEN);
    memcpy(d, YSF_SYNC_BYTES, YSF_SYNC_LENGTH_BYTES);
    CYSFFICH fich;
    fich.setFI(fi);
    fich.setCS(2U);
    fich.setFN(fn);
    fich.setFT(ft);
    fich.setDev(false);
    fich.setMR(YSF_MR_BUSY);
    fich.setDT(g_dt);
    fich.setSQL(false);
    fich.setSQ(0U);
    fich.encode(d + YSF_SYNC_LENGTH_BYTES);
}

static void control(unsigned char* d, unsigned fi, const unsigned char* src) {
    start(d, fi, 0U, 7U);
    unsigned char csd1[20], csd2[20];
    memset(csd1, '*', 10);
    memcpy(csd1 + 10, src, 10);
    memset(csd2, ' ', 20);
    CYSFPayload p;
    p.writeHeader(d, csd1, csd2);
}

static int build(const char* srcs, const char* ambep, const char* outp) {
    FILE* a = fopen(ambep, "rb");
    FILE* o = fopen(outp, "wb");
    if (!a || !o) return 2;
    unsigned char src[10];
    memset(src, ' ', 10);
    memcpy(src, srcs, strlen(srcs) < 10 ? strlen(srcs) : 10);
    std::vector<unsigned char> in;
    unsigned char buf[4096];
    size_t n;
    while ((n = fread(buf, 1, sizeof buf, a)) > 0) in.insert(in.end(), buf, buf + n);
    unsigned char d[LEN];
    control(d, YSF_FI_HEADER, src);
    fwrite(d, 1, LEN, o);
    unsigned count = 0;
    for (size_t off = 0; off + 45 <= in.size(); off += 45, count++) {
        unsigned fn = count % 7;
        start(d, YSF_FI_COMMUNICATIONS, fn, 6U);
        unsigned char field[10];
        memset(field, ' ', 10);
        if (fn == 0) memset(field, '*', 10);
        if (fn == 1) memcpy(field, src, 10);
        CYSFPayload p;
        if (g_dt == YSF_DT_VD_MODE1) {
            // 20 bytes: destination and source in frame 0, downlink and uplink in 1, blank after.
            unsigned char dch[20];
            memset(dch, ' ', 20);
            if (fn == 0) { memset(dch, '*', 10); memcpy(dch + 10, src, 10); }
            p.writeDataFRModeData1(dch, d);
            for (unsigned i = 0; i < 5; i++) memcpy(d + 30 + 18 * i + 9, &in[off + 9 * i], 9);
        } else {
            p.writeVDMode2Data(d, field);
            for (unsigned i = 0; i < 5; i++) CYsfUtils::EncodeVD2Vch(&in[off + 9 * i], d + 35 + 18 * i);
        }
        fwrite(d, 1, LEN, o);
    }
    control(d, YSF_FI_TERMINATOR, src);
    fwrite(d, 1, LEN, o);
    fclose(a); fclose(o);
    return 0;
}

int main(int argc, char** argv) {
    if (argc == 4 && !strcmp(argv[1], "decode")) return decode(argv[2], argv[3]);
    if (argc == 5 && !strcmp(argv[1], "build")) return build(argv[2], argv[3], argv[4]);
    if (argc == 5 && !strcmp(argv[1], "build1")) { g_dt = YSF_DT_VD_MODE1; return build(argv[2], argv[3], argv[4]); }
    fprintf(stderr, "usage: ysf_vch decode FRAMES OUT | build|build1 SRC AMBE OUT\n");
    return 2;
}
