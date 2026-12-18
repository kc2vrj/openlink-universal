//! M17 CRC-16: polynomial 0x5935, initial value 0xFFFF, no reflection, no final XOR.

const POLY: u16 = 0x5935;

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ POLY } else { crc << 1 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::crc16;

    #[test]
    fn specification_test_vectors() {
        assert_eq!(crc16(b""), 0xFFFF);
        assert_eq!(crc16(b"A"), 0x206E);
        assert_eq!(crc16(b"123456789"), 0x772B);
        let all: Vec<u8> = (0..=255u8).collect();
        assert_eq!(crc16(&all), 0x1C31);
    }
}
