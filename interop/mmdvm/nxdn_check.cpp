// NXDN frame checker for OLU's repeater test, built against an MMDVMHost checkout so that every
// field is read (or written) by that implementation rather than OLU's:
//   nxdn_check check RECORDS          -> JSON summary of the frames a host transmitted; writes
//                                        RECORDS.ambe (7 bytes per voice frame: 49 bits)
//   nxdn_check build SRC DST AMBE OUT  -> a radio's group call (header, voice, trailer) as the
//                                        frames a modem receives
// A record is 48 bytes: one NXDN frame as on the air (sync, then scrambled LICH, SACCH and
// payload). AMBE holds 7-byte frames (49 bits MSB first). Compile: see nxdn.sh, which also
// generates nxdn_scrambler.h from the checkout.
#include "AMBEFEC.h"
#include "NXDNAudio.h"
#include "NXDNDefines.h"
#include "NXDNFACCH1.h"
#include "NXDNLICH.h"
#include "NXDNSACCH.h"
#include "Sync.h"
#include "nxdn_scrambler.h"
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

void Log(unsigned int, const char*, ...) {}

static const unsigned RAN = 1U;
static const unsigned LEN = NXDN_FRAME_LENGTH_BYTES;   // 48
static const unsigned PAY = NXDN_FSW_LICH_SACCH_LENGTH_BYTES;  // payload starts at byte 12
static const unsigned HALF1 = NXDN_FSW_LENGTH_BITS + NXDN_LICH_LENGTH_BITS + NXDN_SACCH_LENGTH_BITS;

static void scramble(unsigned char* d) {
    for (unsigned i = 0; i < LEN; i++) d[i] ^= SCRAMBLER[i];
}

static bool sync_ok(const unsigned char* d) {
    unsigned char b[LEN];
    memcpy(b, d, LEN);
    CSync::addNXDNSync(b);
    return memcmp(b, d, LEN) == 0;
}

// Two 49-bit frames (bits 0 and 49 of `in`) -> 7 bytes each.
static void split49(const unsigned char* in, FILE* o) {
    for (unsigned f = 0; f < 2; f++) {
        unsigned char a[7] = {0};
        for (unsigned k = 0; k < 49; k++)
            if (in[(f * 49 + k) / 8] & (0x80 >> ((f * 49 + k) % 8))) a[k / 8] |= 0x80 >> (k % 8);
        fwrite(a, 1, 7, o);
    }
}

static int check(const char* path) {
    FILE* f = fopen(path, "rb");
    if (!f) return 2;
    std::string out = std::string(path) + ".ambe";
    FILE* o = fopen(out.c_str(), "wb");
    unsigned frames = 0, sync = 0, lich_ok = 0, sacch_ok = 0, hdr = 0, hdr_ok = 0, trl = 0, trl_ok = 0, voice = 0, fec = 0, ran_ok = 0;
    unsigned src = 0, dst = 0, sf_parts = 0, sf_ok = 0, group = 0;
    unsigned char l3[9] = {0};
    unsigned char r[LEN];
    CAMBEFEC ambe;
    while (fread(r, 1, LEN, f) == LEN) {
        frames++;
        if (sync_ok(r)) sync++;
        scramble(r);
        CNXDNLICH lich;
        if (!lich.decode(r)) continue;
        lich_ok++;
        CNXDNSACCH sacch;
        bool s_ok = sacch.decode(r);
        if (s_ok) sacch_ok++;
        if (s_ok && sacch.getRAN() == RAN) ran_ok++;
        unsigned char opt = lich.getOption();
        if (lich.getFCT() == NXDN_LICH_USC_SACCH_NS && opt == NXDN_LICH_STEAL_FACCH) {
            // Header or trailer: the same message in both FACCH1s.
            CNXDNFACCH1 a, b;
            bool ok = a.decode(r, HALF1) && b.decode(r, HALF1 + NXDN_FACCH1_LENGTH_BITS);
            unsigned char m[10] = {0}, m2[10] = {0};
            a.getData(m); b.getData(m2);
            ok = ok && memcmp(m, m2, 10) == 0;
            unsigned type = m[0] & 0x3F;
            if (type == NXDN_MESSAGE_TYPE_VCALL) { hdr++; if (ok) hdr_ok++; }
            else if (type == NXDN_MESSAGE_TYPE_TX_REL) { trl++; if (ok) trl_ok++; }
            if (ok && type == NXDN_MESSAGE_TYPE_VCALL) {
                src = (m[3] << 8) | m[4]; dst = (m[5] << 8) | m[6];
                if ((m[2] & 0x80) == 0) group = 1;
            }
            continue;
        }
        if (opt != NXDN_LICH_STEAL_NONE) continue;
        voice++;
        // FEC of each 72-bit frame, as the host regenerates it on receive.
        unsigned char v[36];
        memcpy(v, r + PAY, 36);
        for (unsigned i = 0; i < 4; i++) fec += ambe.regenerateYSFDN(v + 9 * i);
        CNXDNAudio audio;
        unsigned char p[14];
        memset(p, 0, 14); audio.decode(r + PAY, p); split49(p, o);
        memset(p, 0, 14); audio.decode(r + PAY + 18, p); split49(p, o);
        // Late entry: the VCALL message in the SACCHs of four voice frames.
        if (s_ok) {
            unsigned char d[3];
            sacch.getData(d);
            unsigned st = sacch.getStructure(), at = (3 - st) * 18;
            for (unsigned k = 0; k < 18; k++) {
                bool bit = d[k / 8] & (0x80 >> (k % 8));
                if (bit) l3[(at + k) / 8] |= 0x80 >> ((at + k) % 8); else l3[(at + k) / 8] &= ~(0x80 >> ((at + k) % 8));
            }
            sf_parts |= 1 << st;
            if (sf_parts == 0x0F && (l3[0] & 0x3F) == NXDN_MESSAGE_TYPE_VCALL && ((l3[3] << 8) | l3[4]) == src && ((l3[5] << 8) | l3[6]) == dst) sf_ok++;
        }
    }
    fclose(f); fclose(o);
    printf("{\"frames\":%u,\"sync_ok\":%u,\"lich_ok\":%u,\"sacch_ok\":%u,\"ran_ok\":%u,\"headers\":%u,\"headers_ok\":%u,\"trailers\":%u,\"trailers_ok\":%u,"
           "\"voice\":%u,\"fec_errors\":%u,\"src\":%u,\"dst\":%u,\"group\":%u,\"sacch_vcall_ok\":%u}\n",
           frames, sync, lich_ok, sacch_ok, ran_ok, hdr, hdr_ok, trl, trl_ok, voice, fec, src, dst, group, sf_ok);
    return 0;
}

static void frame_start(unsigned char* d, unsigned fct, unsigned opt) {
    memset(d, 0, LEN);
    CSync::addNXDNSync(d);
    CNXDNLICH l;
    l.setRFCT(NXDN_LICH_RFCT_RDCH);
    l.setFCT(fct);
    l.setOption(opt);
    l.setDirection(NXDN_LICH_DIRECTION_INBOUND);
    l.encode(d);
}

static void control(unsigned char* d, unsigned char type, unsigned src, unsigned dst) {
    frame_start(d, NXDN_LICH_USC_SACCH_NS, NXDN_LICH_STEAL_FACCH);
    CNXDNSACCH s;
    s.setRAN(RAN);
    s.setStructure(NXDN_SR_SINGLE);
    unsigned char idle[3] = {NXDN_MESSAGE_TYPE_IDLE, 0, 0};
    s.setData(idle);
    s.encode(d);
    unsigned char m[10] = {type, 0x00, 0x20, (unsigned char)(src >> 8), (unsigned char)src, (unsigned char)(dst >> 8), (unsigned char)dst, 0, 0, 0};
    CNXDNFACCH1 f;
    f.setData(m);
    f.encode(d, HALF1);
    f.encode(d, HALF1 + NXDN_FACCH1_LENGTH_BITS);
    scramble(d);
}

static int build(unsigned src, unsigned dst, const char* ambep, const char* outp) {
    FILE* a = fopen(ambep, "rb");
    FILE* o = fopen(outp, "wb");
    if (!a || !o) return 2;
    std::vector<unsigned char> in;
    unsigned char buf[4096];
    size_t n;
    while ((n = fread(buf, 1, sizeof buf, a)) > 0) in.insert(in.end(), buf, buf + n);
    unsigned char d[LEN];
    control(d, NXDN_MESSAGE_TYPE_VCALL, src, dst);
    fwrite(d, 1, LEN, o);
    unsigned char vcall[10] = {NXDN_MESSAGE_TYPE_VCALL, 0x00, 0x20, (unsigned char)(src >> 8), (unsigned char)src, (unsigned char)(dst >> 8), (unsigned char)dst, 0, 0, 0};
    unsigned count = 0;
    for (size_t off = 0; off + 28 <= in.size(); off += 28, count++) {
        frame_start(d, NXDN_LICH_USC_SACCH_SS, NXDN_LICH_STEAL_NONE);
        CNXDNSACCH s;
        s.setRAN(RAN);
        unsigned part = count % 4;
        s.setStructure(3 - part);
        unsigned char p[3] = {0};
        for (unsigned k = 0; k < 18; k++)
            if (vcall[(part * 18 + k) / 8] & (0x80 >> ((part * 18 + k) % 8))) p[k / 8] |= 0x80 >> (k % 8);
        s.setData(p);
        s.encode(d);
        for (unsigned h = 0; h < 2; h++) {
            // Two 7-byte frames -> 49 + 49 bits -> two FEC'd 72-bit frames.
            unsigned char q[14] = {0};
            for (unsigned k = 0; k < 98; k++) {
                const unsigned char* src7 = &in[off + 14 * h + 7 * (k / 49)];
                unsigned b = k % 49;
                if (src7[b / 8] & (0x80 >> (b % 8))) q[k / 8] |= 0x80 >> (k % 8);
            }
            CNXDNAudio audio;
            audio.encode(q, d + PAY + 18 * h);
        }
        scramble(d);
        fwrite(d, 1, LEN, o);
    }
    control(d, NXDN_MESSAGE_TYPE_TX_REL, src, dst);
    fwrite(d, 1, LEN, o);
    fclose(a); fclose(o);
    return 0;
}

int main(int argc, char** argv) {
    if (argc == 3 && !strcmp(argv[1], "check")) return check(argv[2]);
    if (argc == 6 && !strcmp(argv[1], "build")) return build(atoi(argv[2]), atoi(argv[3]), argv[4], argv[5]);
    fprintf(stderr, "usage: nxdn_check check RECORDS | build SRC DST AMBE OUT\n");
    return 2;
}
