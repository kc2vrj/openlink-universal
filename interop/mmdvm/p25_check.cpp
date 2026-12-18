// P25 Phase 1 frame checker for OLU's repeater test, built against an MMDVMHost checkout so that
// every field is read (or written) by that implementation rather than OLU's:
//   p25_check check RECORDS            -> JSON summary of the frames a host transmitted; writes
//                                         RECORDS.imbe (11 bytes per voice frame, 88 bits)
//   p25_check build SRC TG IMBE OUT    -> a radio's group call (header, LDU1/LDU2 with 9 voice
//                                         frames each, terminator) as the frames a modem receives
// RECORDS and OUT hold modem_emu.py's P25 records: 1 byte length, 1 byte kind (0x30 header,
// 0x31 LDU or terminator), then the body: a control byte (0x00 sent by the host; 0x01, "sync
// found", from the modem), then the frame. IMBE holds 11-byte frames. Compile: see p25.sh.
#include "P25Audio.h"
#include "P25Data.h"
#include "P25Defines.h"
#include "P25LowSpeedData.h"
#include "P25NID.h"
#include "Sync.h"
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

void Log(unsigned int, const char*, ...) {}

static const unsigned NAC = 0x293U;

static std::vector<unsigned char> slurp(const char* p) {
    std::vector<unsigned char> v;
    FILE* f = fopen(p, "rb");
    if (!f) return v;
    unsigned char b[4096];
    size_t n;
    while ((n = fread(b, 1, sizeof b, f)) > 0) v.insert(v.end(), b, b + n);
    fclose(f);
    return v;
}

static int check(const char* path) {
    std::vector<unsigned char> d = slurp(path);
    std::string outp = std::string(path) + ".imbe";
    FILE* o = fopen(outp.c_str(), "wb");
    if (!o) return 2;
    unsigned frames = 0, sync = 0, nid_ok = 0, hdr = 0, hdr_ok = 0, ldu1 = 0, ldu1_ok = 0, ldu2 = 0, ldu2_ok = 0, tdu = 0, other = 0, fec = 0, clear = 0;
    unsigned src = 0, dst = 0, group = 0;
    for (size_t off = 0; off + 2 <= d.size();) {
        unsigned n = d[off];
        if (off + 2 + n > d.size() || n < 2) break;
        std::vector<unsigned char> f(d.begin() + off + 3, d.begin() + off + 2 + n);
        off += 2 + n;
        frames++;
        f.resize(P25_LDU_FRAME_LENGTH_BYTES, 0);
        unsigned char s[P25_SYNC_LENGTH_BYTES];
        memcpy(s, f.data(), sizeof s);
        CSync::addP25Sync(s);
        if (!memcmp(s, f.data(), sizeof s)) sync++;
        CP25NID nid(NAC);
        if (!nid.decode(f.data())) continue;
        nid_ok++;
        CP25Data data;
        switch (nid.getDUID()) {
        case P25_DUID_HEADER:
            hdr++;
            if (data.decodeHeader(f.data())) { hdr_ok++; if (data.getAlgId() == P25_ALGO_UNENCRYPT) clear++; }
            break;
        case P25_DUID_LDU1:
        case P25_DUID_LDU2: {
            bool one = nid.getDUID() == P25_DUID_LDU1;
            if (one) {
                ldu1++;
                if (data.decodeLDU1(f.data())) {
                    ldu1_ok++;
                    src = data.getSrcId(); dst = data.getDstId(); group = data.getLCF() == P25_LCF_GROUP;
                }
            } else {
                ldu2++;
                if (data.decodeLDU2(f.data())) { ldu2_ok++; if (data.getAlgId() == P25_ALGO_UNENCRYPT) clear++; }
            }
            CP25Audio audio;
            std::vector<unsigned char> g(f);
            fec += audio.process(g.data());
            for (unsigned i = 0; i < 9; i++) {
                unsigned char imbe[11];
                audio.decode(f.data(), imbe, i);
                fwrite(imbe, 1, 11, o);
            }
            break;
        }
        case P25_DUID_TERM:
        case P25_DUID_TERM_LC:
            tdu++;
            break;
        default:
            other++;
        }
    }
    fclose(o);
    printf("{\"frames\":%u,\"sync_ok\":%u,\"nid_ok\":%u,\"headers\":%u,\"headers_ok\":%u,\"ldu1\":%u,\"ldu1_ok\":%u,\"ldu2\":%u,\"ldu2_ok\":%u,"
           "\"terminators\":%u,\"other\":%u,\"fec_errors\":%u,\"clear\":%u,\"src\":%u,\"dst\":%u,\"group\":%u}\n",
           frames, sync, nid_ok, hdr, hdr_ok, ldu1, ldu1_ok, ldu2, ldu2_ok, tdu, other, fec, clear, src, dst, group);
    return 0;
}

static void put(FILE* o, unsigned char kind, const unsigned char* frame, unsigned len) {
    unsigned char h[3] = {(unsigned char)(len + 1), kind, 0x01};
    fwrite(h, 1, 3, o);
    fwrite(frame, 1, len, o);
}

static int build(unsigned src, unsigned tg, const char* ip, const char* outp) {
    std::vector<unsigned char> imbe = slurp(ip);
    FILE* o = fopen(outp, "wb");
    if (!o) return 2;
    CP25NID nid(NAC);
    CP25Data data;
    data.setLCF(P25_LCF_GROUP);
    data.setMFId(0U);
    data.setSrcId(src);
    data.setDstId(tg);
    data.setAlgId(P25_ALGO_UNENCRYPT);
    data.setKId(0U);
    unsigned char f[P25_LDU_FRAME_LENGTH_BYTES];
    memset(f, 0, sizeof f);
    CSync::addP25Sync(f);
    nid.encode(f, P25_DUID_HEADER);
    data.encodeHeader(f);
    put(o, 0x30, f, P25_HDR_FRAME_LENGTH_BYTES);
    CP25Audio audio;
    CP25LowSpeedData lsd;
    unsigned ldu = 0;
    for (size_t off = 0; off + 99 <= imbe.size(); off += 99, ldu++) {
        memset(f, 0, sizeof f);
        CSync::addP25Sync(f);
        bool one = (ldu % 2) == 0;
        nid.encode(f, one ? P25_DUID_LDU1 : P25_DUID_LDU2);
        if (one) data.encodeLDU1(f); else data.encodeLDU2(f);
        for (unsigned i = 0; i < 9; i++) audio.encode(f, &imbe[off + 11 * i], i);
        lsd.encode(f);
        put(o, 0x31, f, P25_LDU_FRAME_LENGTH_BYTES);
    }
    memset(f, 0, sizeof f);
    CSync::addP25Sync(f);
    nid.encode(f, P25_DUID_TERM);
    put(o, 0x31, f, P25_TERM_FRAME_LENGTH_BYTES);
    fclose(o);
    return 0;
}

int main(int argc, char** argv) {
    if (argc == 3 && !strcmp(argv[1], "check")) return check(argv[2]);
    if (argc == 6 && !strcmp(argv[1], "build")) return build(atoi(argv[2]), atoi(argv[3]), argv[4], argv[5]);
    fprintf(stderr, "usage: p25_check check RECORDS | build SRC TG IMBE OUT\n");
    return 2;
}
