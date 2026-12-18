// YSF frame checker for OLU's repeater test, built against an MMDVMHost checkout so that every
// field is read by that implementation rather than OLU's:
//   ysf_check FRAMES -> JSON summary of 120-byte frames (sync, FICH, payload) a host transmitted:
//   sync and FICH validity, header/terminator CSD1 (and its source), V/D mode 2 DCH validity for
//   frame numbers 0 and 1, and the repeated-bit errors in the voice channels; for Voice FR
//   ("VW") frames, the bits MMDVMHost's IMBE FEC regeneration changes, and their DT in headers;
//   for V/D mode 1 frames, the data channel in frame 0 and the bits its AMBE FEC changes.
// Compile: see ysf.sh.
#include "Sync.h"
#include "YSFDefines.h"
#include "YSFFICH.h"
#include "YSFPayload.h"
#include <cstdio>
#include <cstring>
#include <string>

void Log(unsigned int, const char*, ...) {}

int main(int argc, char** argv) {
    if (argc != 2) { fprintf(stderr, "usage: ysf_check FRAMES\n"); return 2; }
    FILE* f = fopen(argv[1], "rb");
    if (!f) return 2;
    unsigned char r[120];
    unsigned frames = 0, sync = 0, fich_ok = 0, hdr = 0, hdr_ok = 0, term = 0, term_ok = 0, vd2 = 0, other = 0, dch01 = 0, dch01_ok = 0, vch_err = 0, vw = 0, vw_err = 0, hdr_vw = 0, vd1 = 0, vd1_dch0 = 0, vd1_err = 0;
    std::string src;
    while (fread(r, 1, 120, f) == 120) {
        frames++;
        unsigned char s[120];
        memcpy(s, r, 120);
        CSync::addYSFSync(s);
        if (!memcmp(s, r, 120)) sync++;
        CYSFFICH fich;
        if (!fich.decode(r)) continue;
        fich_ok++;
        unsigned fi = fich.getFI(), dt = fich.getDT(), fn = fich.getFN();
        CYSFPayload p;
        if (fi == YSF_FI_HEADER || fi == YSF_FI_TERMINATOR) {
            bool ok = p.processHeaderData(r);
            if (fi == YSF_FI_HEADER) { hdr++; if (ok) hdr_ok++; if (dt == YSF_DT_VOICE_FR_MODE) hdr_vw++; } else { term++; if (ok) term_ok++; }
            if (ok && fi == YSF_FI_HEADER && p.getSource()) src.assign((const char*)p.getSource(), YSF_CALLSIGN_LENGTH);
        } else if (fi == YSF_FI_COMMUNICATIONS && dt == YSF_DT_VD_MODE2) {
            vd2++;
            if (fn <= 1) { dch01++; if (p.processVDMode2Data(r, fn)) dch01_ok++; }
            vch_err += p.processVDMode2Audio(r);
        } else if (fi == YSF_FI_COMMUNICATIONS && dt == YSF_DT_VD_MODE1) {
            vd1++;
            if (fn == 0 && p.processVDMode1Data(r, fn)) vd1_dch0++;
            vd1_err += p.processVDMode1Audio(r);
        } else if (fi == YSF_FI_COMMUNICATIONS && dt == YSF_DT_VOICE_FR_MODE) {
            vw++;
            if (fn == 0U && fich.getFT() == 1U) {
                p.processVoiceFRModeData(r);
                vw_err += p.processVoiceFRModeAudio2(r);
            } else {
                vw_err += p.processVoiceFRModeAudio5(r);
            }
        } else {
            other++;
        }
    }
    fclose(f);
    while (!src.empty() && src.back() == ' ') src.pop_back();
    printf("{\"frames\":%u,\"sync_ok\":%u,\"fich_ok\":%u,\"headers\":%u,\"headers_ok\":%u,\"terminators\":%u,\"terminators_ok\":%u,"
           "\"vd2\":%u,\"other\":%u,\"dch01\":%u,\"dch01_ok\":%u,\"vch_errors\":%u,\"vw\":%u,\"vw_fec_errors\":%u,\"headers_vw\":%u,\"vd1\":%u,\"vd1_dch0_ok\":%u,\"vd1_fec_errors\":%u,\"src\":\"%s\"}\n",
           frames, sync, fich_ok, hdr, hdr_ok, term, term_ok, vd2, other, dch01, dch01_ok, vch_err, vw, vw_err, hdr_vw, vd1, vd1_dch0, vd1_err, src.c_str());
    return 0;
}
