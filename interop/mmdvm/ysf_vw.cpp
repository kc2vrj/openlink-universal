// YSF Voice FR ("VW") tool for OLU's tests, built from a DroidStar checkout so that full-rate IMBE
// frames are put into and taken out of YSF frames by DroidStar's code rather than OLU's:
//   ysf_vw decode FRAMES OUT           -> the IMBE frames (11 bytes each) of each VW frame; JSON counts
//   ysf_vw build TEMPLATE IMBE OUT     -> a radio's VW call: the header and terminator of TEMPLATE
//                                         (a V/D mode 2 call, e.g. from ysf_vch build) switched to
//                                         VW, and IMBE's frames, five per YSF frame
// FRAMES, TEMPLATE and OUT hold 120-byte YSF frames (sync, FICH, payload; DroidStar's FICH
// class takes the frame from its sync). The tool's build step
// (see ysf_vw_build.sh) extracts DroidStar's interleave table, encode_imbe and decode_vw into
// droidstar_vw.h.
#include "Golay24128.h"
#include "YSFFICH.h"
#include "chamming.h"
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <vector>

static const uint32_t YSF_SYNC_LENGTH_BYTES = 5U;
static const uint32_t YSF_FICH_LENGTH_BYTES = 25U;
static const uint8_t BIT_MASK_TABLE[] = {0x80U, 0x40U, 0x20U, 0x10U, 0x08U, 0x04U, 0x02U, 0x01U};
#define WRITE_BIT(p,i,b) p[(i)>>3] = (b) ? (p[(i)>>3] | BIT_MASK_TABLE[(i)&7]) : (p[(i)>>3] & ~BIT_MASK_TABLE[(i)&7])
#define READ_BIT(p,i)    (p[(i)>>3] & BIT_MASK_TABLE[(i)&7])
#include "droidstar_vw.h"

static const unsigned LEN = 120;

static std::vector<uint8_t> slurp(const char* p) {
    std::vector<uint8_t> v;
    FILE* f = fopen(p, "rb");
    if (!f) return v;
    uint8_t b[4096];
    size_t n;
    while ((n = fread(b, 1, sizeof b, f)) > 0) v.insert(v.end(), b, b + n);
    fclose(f);
    return v;
}

static int decode(const char* in, const char* outp) {
    std::vector<uint8_t> d = slurp(in), out;
    unsigned frames = 0, fich_ok = 0, vw = 0, first = 0;
    for (size_t off = 0; off + LEN <= d.size(); off += LEN) {
        frames++;
        CYSFFICH fich;
        if (!fich.decode(&d[off])) continue;
        fich_ok++;
        if (fich.getFI() != 1U || fich.getDT() != 3U) continue;
        vw++;
        if (fich.getFN() == 0U && fich.getFT() == 1U) first++;
        decode_vw(&d[off], out);
    }
    FILE* o = fopen(outp, "wb");
    if (!o) return 2;
    fwrite(out.data(), 1, out.size(), o);
    fclose(o);
    printf("{\"frames\":%u,\"fich_ok\":%u,\"vw\":%u,\"vw_first_with_data\":%u}\n", frames, fich_ok, vw, first);
    return 0;
}

static void set_dt(uint8_t* f, uint8_t dt) {
    CYSFFICH fich;
    fich.decode(f);
    fich.setDT(dt);
    fich.encode(f);
}

static int build(const char* tp, const char* ip, const char* outp) {
    std::vector<uint8_t> t = slurp(tp), imbe = slurp(ip);
    if (t.size() < 2 * LEN) return 2;
    FILE* o = fopen(outp, "wb");
    if (!o) return 2;
    uint8_t f[LEN];
    memcpy(f, &t[0], LEN);
    set_dt(f, 3U);
    fwrite(f, 1, LEN, o);
    CYSFFICH h;
    h.decode(&t[0]);
    unsigned n = 0;
    for (size_t off = 0; off + 55 <= imbe.size(); off += 55, n++) {
        memcpy(f, &t[0], YSF_SYNC_LENGTH_BYTES);
        CYSFFICH fich = h;
        fich.setFI(1U);
        fich.setFN(n % 7U);
        fich.setFT(6U);
        fich.setDT(3U);
        fich.encode(f);
        for (unsigned k = 0; k < 5; k++) encode_imbe(f + 30 + 18 * k, &imbe[off + 11 * k]);
        fwrite(f, 1, LEN, o);
    }
    memcpy(f, &t[t.size() - LEN], LEN);
    set_dt(f, 3U);
    fwrite(f, 1, LEN, o);
    fclose(o);
    return 0;
}

int main(int argc, char** argv) {
    if (argc == 4 && !strcmp(argv[1], "decode")) return decode(argv[2], argv[3]);
    if (argc == 5 && !strcmp(argv[1], "build")) return build(argv[2], argv[3], argv[4]);
    fprintf(stderr, "usage: ysf_vw decode FRAMES OUT | build TEMPLATE IMBE OUT\n");
    return 2;
}
