//! DMR forward error correction (ETSI TS 102 361-1 Annex B): Link Control, slot type and EMB.

pub mod bptc;
pub mod emb;
pub mod golay;
pub mod hamming;
pub mod qr;
pub mod rs129;

/// Big-endian bytes to bits (MSB first).
pub fn bytes_to_bits(bytes: &[u8], bits: &mut [bool]) {
    for (i, b) in bits.iter_mut().enumerate() {
        *b = bytes[i / 8] & (0x80 >> (i % 8)) != 0;
    }
}

/// Bits (MSB first) to big-endian bytes. `bits.len()` must be a multiple of 8.
pub fn bits_to_bytes(bits: &[bool], bytes: &mut [u8]) {
    for (i, chunk) in bits.chunks(8).enumerate() {
        bytes[i] = chunk.iter().fold(0u8, |acc, &b| (acc << 1) | b as u8);
    }
}

/// Read one bit of a byte buffer (MSB first).
pub fn get_bit(buf: &[u8], i: usize) -> bool {
    buf[i / 8] & (0x80 >> (i % 8)) != 0
}

/// Write one bit of a byte buffer (MSB first).
pub fn set_bit(buf: &mut [u8], i: usize, v: bool) {
    let m = 0x80 >> (i % 8);
    if v {
        buf[i / 8] |= m;
    } else {
        buf[i / 8] &= !m;
    }
}
