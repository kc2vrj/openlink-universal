//! Positions NXDN radios send as a short data call: a DCALL header, then 20-byte blocks
//! numbered down to 0. Icom radios send an NMEA `$GxRMC` sentence; Kenwood radios a binary
//! layout (full, short or very short). The layouts follow other gateways' code, not a
//! published specification.
//!
//! Frame bytes (the 33-byte frame of the reflector packet): 0 is 0x9n for data, 2 holds the
//! layer-3 message type, 3 the block number and 4-23 a data block.

pub const MSG_DCALL_HDR: u8 = 0x09;
pub const MSG_DCALL: u8 = 0x0B;
const BLOCK: usize = 20;
const MAX_BLOCKS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    /// Course in degrees and speed in km/h, when the radio sends them.
    pub velocity: Option<(u16, f64)>,
}

/// Collects one data call's blocks; a position comes out with the last block.
#[derive(Debug, Default)]
pub struct Decoder {
    data: Vec<u8>,
    open: bool,
}

impl Decoder {
    pub fn push(&mut self, frame: &[u8]) -> Option<Position> {
        if frame.len() < 4 + BLOCK || frame[0] & 0xF0 != 0x90 {
            return None;
        }
        match frame[2] & 0x3F {
            MSG_DCALL_HDR => {
                self.data.clear();
                self.open = true;
                None
            }
            MSG_DCALL if self.open => {
                self.data.extend_from_slice(&frame[4..4 + BLOCK]);
                if frame[3] != 0 && self.data.len() < BLOCK * MAX_BLOCKS {
                    return None;
                }
                self.open = false;
                let d = std::mem::take(&mut self.data);
                if frame[3] != 0 {
                    return None;
                }
                match icom(&d) {
                    Some(p) => p,
                    None => kenwood(&d),
                }
            }
            _ => {
                self.data.clear();
                self.open = false;
                None
            }
        }
    }
}

fn valid(latitude: f64, longitude: f64) -> Option<(f64, f64)> {
    (latitude.abs() <= 90.0 && longitude.abs() <= 180.0 && (latitude, longitude) != (0.0, 0.0)).then_some((latitude, longitude))
}

/// `ddmm.mmmm` (or `dddmm.mmmm`) to degrees.
fn nmea_degrees(value: &str, hemisphere: &str, negative: &str) -> Option<f64> {
    let v: f64 = value.parse().ok()?;
    let degrees = (v / 100.0).trunc();
    let minutes = v - degrees * 100.0;
    if !(0.0..60.0).contains(&minutes) {
        return None;
    }
    let d = degrees + minutes / 60.0;
    Some(if hemisphere == negative { -d } else { d })
}

/// None: not Icom's layout. Some(None): Icom's layout, but no usable position.
fn icom(d: &[u8]) -> Option<Option<Position>> {
    if d.first() != Some(&0x06) || d.get(1..3) != Some(b"$G") {
        return None;
    }
    let end = d.iter().skip(1).position(|&b| b == 0).map_or(d.len(), |n| n + 1);
    let text = std::str::from_utf8(&d[1..end]).ok()?;
    let (body, sum) = text.split_once('*')?;
    let body = body.strip_prefix('$')?;
    let x = body.bytes().fold(0u8, |a, b| a ^ b);
    if sum.get(..2).and_then(|s| u8::from_str_radix(s, 16).ok()) != Some(x) {
        return Some(None);
    }
    let f: Vec<&str> = body.split(',').collect();
    if f.first().map(|t| t.get(2..)) != Some(Some("RMC")) || f.len() < 7 || f[2] != "A" {
        return Some(None);
    }
    let Some((latitude, longitude)) = nmea_degrees(f[3], f[4], "S")
        .zip(nmea_degrees(f[5], f[6], "W"))
        .and_then(|(a, b)| valid(a, b))
    else {
        return Some(None);
    };
    let speed = f.get(7).and_then(|s| s.parse::<f64>().ok());
    let course = f.get(8).and_then(|s| s.parse::<f64>().ok());
    let velocity = speed.zip(course).filter(|(s, c)| *s >= 0.0 && (0.0..=360.0).contains(c)).map(|(s, c)| (c.round() as u16, s * 1.852));
    Some(Some(Position { latitude, longitude, velocity }))
}

fn kenwood(d: &[u8]) -> Option<Position> {
    // Offsets of latitude and longitude: four bytes each, hemisphere in the low bit.
    let (lat, lon, min_len) = match d.first()? {
        0x00 => (9, 13, 38),
        0x01 => (9, 13, 17),
        0x02 => (7, 11, 15),
        _ => return None,
    };
    if d.len() < min_len {
        return None;
    }
    let part = |i: usize, negative: bool| -> Option<f64> {
        let after = u32::from(d[i] >> 1) | (u32::from(d[i + 1]) << 7);
        let before = u32::from(d[i + 2]) | (u32::from(d[i + 3]) << 8);
        if after == 0x7FFF || before == 0xFFFF || after >= 10_000 || before % 100 >= 60 {
            return None;
        }
        let v = f64::from(before / 100) + (f64::from(before % 100) + f64::from(after) / 10_000.0) / 60.0;
        Some(if negative { -v } else { v })
    };
    let (latitude, longitude) = valid(part(lat, d[lat] & 1 != 0)?, part(lon, d[lon] & 1 != 0)?)?;
    Some(Position { latitude, longitude, velocity: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data call carrying `data`: header, then blocks numbered down to 0.
    fn call(data: &[u8]) -> Vec<[u8; 33]> {
        let mut v = vec![];
        let mut h = [0u8; 33];
        h[0] = 0x90;
        h[2] = MSG_DCALL_HDR;
        v.push(h);
        let blocks: Vec<&[u8]> = data.chunks(BLOCK).collect();
        for (i, b) in blocks.iter().enumerate() {
            let mut f = [0u8; 33];
            f[0] = 0x92;
            f[2] = MSG_DCALL;
            f[3] = (blocks.len() - 1 - i) as u8;
            f[4..4 + b.len()].copy_from_slice(b);
            v.push(f);
        }
        v
    }

    fn decode(data: &[u8]) -> Option<Position> {
        let mut d = Decoder::default();
        call(data).iter().filter_map(|f| d.push(f)).last()
    }

    fn icom_data(sentence: &str) -> Vec<u8> {
        let sum = sentence.bytes().fold(0u8, |a, b| a ^ b);
        let mut v = vec![0x06];
        v.extend_from_slice(format!("${sentence}*{sum:02X}\r\n").as_bytes());
        v
    }

    #[test]
    fn icom_rmc() {
        let p = decode(&icom_data("GPRMC,123519,A,4807.038,N,01131.000,W,022.4,084.4,230394,003.1,W")).unwrap();
        assert!((p.latitude - 48.1173).abs() < 1e-4 && (p.longitude + 11.516_667).abs() < 1e-4, "{p:?}");
        let (course, kmh) = p.velocity.unwrap();
        assert_eq!(course, 84);
        assert!((kmh - 41.48).abs() < 0.01);
        // No fix, a bad checksum, or a sentence cut short: nothing.
        assert_eq!(decode(&icom_data("GPRMC,123519,V,4807.038,N,01131.000,W,,,230394,,")), None);
        let mut bad = icom_data("GPRMC,123519,A,4807.038,N,01131.000,W,022.4,084.4,230394,003.1,W");
        bad[10] ^= 1;
        assert_eq!(decode(&bad), None);
        let mut d = Decoder::default();
        let frames = call(&icom_data("GPRMC,123519,A,4807.038,N,01131.000,W,022.4,084.4,230394,003.1,W"));
        assert!(frames[..frames.len() - 1].iter().all(|f| d.push(f).is_none()));
    }

    #[test]
    fn kenwood_short_and_very_short() {
        // 40 degrees 45.1234 minutes north, 74 degrees 2.5 minutes west.
        let put = |d: &mut [u8], i: usize, before: u16, after: u16, neg: bool| {
            d[i] = ((after << 1) as u8) | u8::from(neg);
            d[i + 1] = (after >> 7) as u8;
            d[i + 2..i + 4].copy_from_slice(&before.to_le_bytes());
        };
        let mut short = [0u8; 20];
        short[0] = 0x01;
        put(&mut short, 9, 4045, 1234, false);
        put(&mut short, 13, 7402, 5000, true);
        let p = decode(&short).unwrap();
        assert!((p.latitude - (40.0 + 45.1234 / 60.0)).abs() < 1e-6 && (p.longitude + (74.0 + 2.5 / 60.0)).abs() < 1e-6, "{p:?}");
        let mut very = [0u8; 20];
        very[0] = 0x02;
        put(&mut very, 7, 4045, 1234, false);
        put(&mut very, 11, 7402, 5000, true);
        assert_eq!(decode(&very), Some(p));
        // "Not known" values.
        put(&mut short, 9, 0xFFFF, 0x7FFF, false);
        assert_eq!(decode(&short), None);
    }

    #[test]
    fn voice_and_stray_blocks_are_ignored() {
        let mut d = Decoder::default();
        let mut f = [0u8; 33];
        f[0] = 0x92;
        f[2] = MSG_DCALL;
        f[4] = 0x06;
        assert_eq!(d.push(&f), None, "a block without a header");
        f[0] = 0x81;
        assert_eq!(d.push(&f), None);
        // Endless blocks are dropped.
        let mut h = [0u8; 33];
        h[0] = 0x90;
        h[2] = MSG_DCALL_HDR;
        d.push(&h);
        f[0] = 0x92;
        f[3] = 5;
        for _ in 0..40 {
            assert_eq!(d.push(&f), None);
        }
        assert!(d.data.len() <= BLOCK * MAX_BLOCKS);
    }
}
