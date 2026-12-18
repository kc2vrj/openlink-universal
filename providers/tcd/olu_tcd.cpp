// OpenLink Universal: a C interface to the software vocoders of a separately obtained tcd
// checkout (GPL-3.0), for OLU's `tcd` codec provider. Built by build.sh against that checkout;
// nothing of tcd is kept in OLU's repository.
//
// SPDX-License-Identifier: GPL-3.0-or-later

#include <cstdint>
#include <cstdlib> // the vocoder headers use malloc/free without including it
#include <cstring>
#include <new>

#include "imbe_vocoder/imbe_vocoder.h"
#include "mbe/ambe2.h"
#include "mbe/mbevocoder.h"

extern "C" {

// Profiles, and their frame sizes in bytes (160 samples per frame for all).
enum {
	OLU_TCD_IMBE = 1,       // P25 IMBE 4400, 11 bytes: u0..u7 MSB first, no FEC
	OLU_TCD_AMBE_DSTAR = 2, // D-STAR AMBE 2400x1200, 9 bytes as sent on the air (with FEC)
	OLU_TCD_AMBE2_DMR = 3,  // DMR AMBE+2 2450x1150, 9 bytes: one 72-bit voice frame (with FEC)
	OLU_TCD_AMBE2 = 4,      // AMBE+2 2450, 7 bytes: 49 bits MSB first, no FEC
};

// 2: the 49-bit encoder writes exactly 49 bits (see olu_tcd_encode).
int olu_tcd_abi(void) { return 2; }

int olu_tcd_frame_bytes(int profile)
{
	switch (profile) {
	case OLU_TCD_IMBE: return 11;
	case OLU_TCD_AMBE_DSTAR: return 9;
	case OLU_TCD_AMBE2_DMR: return 9;
	case OLU_TCD_AMBE2: return 7;
	default: return -1;
	}
}

struct olu_tcd {
	int profile;
	imbe_vocoder imbe;
	MBEVocoder mbe;
	ambe2_encoder *enc;
};

void *olu_tcd_new(int profile)
{
	if (olu_tcd_frame_bytes(profile) < 0)
		return nullptr;
	olu_tcd *h = new (std::nothrow) olu_tcd;
	if (!h)
		return nullptr;
	h->profile = profile;
	h->enc = profile == OLU_TCD_AMBE2 ? ambe2_encoder_new() : nullptr;
	if (profile == OLU_TCD_AMBE2 && !h->enc) {
		delete h;
		return nullptr;
	}
	return h;
}

void olu_tcd_free(void *p)
{
	olu_tcd *h = static_cast<olu_tcd *>(p);
	if (h && h->enc)
		ambe2_encoder_free(h->enc);
	delete h;
}

// 160 samples in; frame_bytes(profile) bytes out. Returns the byte count, or -1.
int olu_tcd_encode(void *p, const int16_t *pcm, uint8_t *out)
{
	olu_tcd *h = static_cast<olu_tcd *>(p);
	int16_t in[160];
	std::memcpy(in, pcm, sizeof in);
	// The vocoders clear up to 9 bytes of their output whatever the profile's size: encode into a
	// buffer of our own and copy out only the frame. The 49 AMBE+2 bits come straight from the
	// encoder: MBEVocoder::encode_2450 packs 56 entries of a 49-entry result, so stray values can
	// set the 49th bit (and with it the 72-bit DMR frame's last bit, which OLU now builds itself).
	uint8_t bits[AMBE2_BITS];
	uint8_t buf[16] = {0};
	switch (h->profile) {
	case OLU_TCD_IMBE: h->imbe.encode_4400(in, buf); break;
	case OLU_TCD_AMBE_DSTAR: h->mbe.encode_2400x1200(in, buf); break;
	case OLU_TCD_AMBE2_DMR: h->mbe.encode_2450x1150(in, buf); break;
	case OLU_TCD_AMBE2:
		ambe2_encode(h->enc, in, bits);
		for (int i = 0; i < AMBE2_BITS; i++)
			if (bits[i] & 1)
				buf[i / 8] |= 0x80 >> (i % 8);
		break;
	default: return -1;
	}
	int n = olu_tcd_frame_bytes(h->profile);
	std::memcpy(out, buf, n);
	return n;
}

// frame_bytes(profile) bytes in; 160 samples out. Returns 0, or -1.
int olu_tcd_decode(void *p, const uint8_t *frame, int16_t *pcm)
{
	olu_tcd *h = static_cast<olu_tcd *>(p);
	uint8_t in[16] = {0};
	std::memcpy(in, frame, olu_tcd_frame_bytes(h->profile));
	switch (h->profile) {
	case OLU_TCD_IMBE: h->imbe.decode_4400(pcm, in); break;
	case OLU_TCD_AMBE_DSTAR: h->mbe.decode_2400x1200(pcm, in); break;
	case OLU_TCD_AMBE2_DMR: h->mbe.decode_2450x1150(pcm, in); break;
	case OLU_TCD_AMBE2: h->mbe.decode_2450(pcm, in); break;
	default: return -1;
	}
	return 0;
}

} // extern "C"
