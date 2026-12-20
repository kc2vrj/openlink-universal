//! The position a station sends in the LSF META field (M17 specification 2.x, "GNSS Data").
//!
//! 14 bytes: data source and station type (4 bits each) | validity (4), radius (3), bearing (9) |
//! latitude (24) | longitude (24) | altitude (16) | speed (12) | reserved (12).

use crate::frame::Lsf;

const FULL_SCALE: i32 = 0x7F_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Station {
    Fixed,
    Mobile,
    Handheld,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub station: Station,
    /// Degrees, north positive.
    pub latitude: f64,
    /// Degrees, east positive.
    pub longitude: f64,
    pub altitude_m: Option<f64>,
    /// Bearing in degrees (0 is north) and speed in km/h.
    pub velocity: Option<(u16, f64)>,
}

impl Position {
    /// The position in an unencrypted stream's META field, if it holds a valid one.
    ///
    /// Version 1 of the specification used the same META type for another layout. Its second byte
    /// was the station type (0 to 2 in use), which reads here as "no valid position".
    pub fn from_lsf(lsf: &Lsf) -> Option<Position> {
        let t = lsf.type_field;
        // The top four TYPE bits are reserved: set, they mean a TYPE field of another version.
        if !t.is_stream() || t.encryption() != 0 || (t.0 >> 5) & 3 != 1 || t.0 & 0xF000 != 0 {
            return None;
        }
        let m = &lsf.meta;
        if !matches!(m[0] >> 4, 0 | 1 | 15) || m[12] & 0x0F != 0 || m[13] != 0 {
            return None;
        }
        let station = match m[0] & 0x0F {
            0 => Station::Fixed,
            1 => Station::Mobile,
            2 => Station::Handheld,
            15 => Station::Other,
            _ => return None,
        };
        let valid = |bit: u8| m[1] & (bit << 4) != 0;
        if !valid(0b1000) {
            return None;
        }
        let s24 = |b: &[u8]| i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8;
        let (lat, lon) = (s24(&m[3..6]), s24(&m[6..9]));
        // The most negative value is never sent, and zero for both is a receiver without a fix.
        if lat < -FULL_SCALE || lon < -FULL_SCALE || (lat == 0 && lon == 0) {
            return None;
        }
        let bearing = u16::from(m[1] & 1) << 8 | u16::from(m[2]);
        let speed = u16::from(m[11]) << 4 | u16::from(m[12] >> 4);
        Some(Position {
            station,
            latitude: f64::from(lat) * 90.0 / f64::from(FULL_SCALE),
            longitude: f64::from(lon) * 180.0 / f64::from(FULL_SCALE),
            altitude_m: valid(0b0100).then(|| f64::from(u16::from_be_bytes([m[9], m[10]])) / 2.0 - 500.0),
            velocity: (valid(0b0010) && bearing < 360).then(|| (bearing, f64::from(speed) / 2.0)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Address, TypeField};

    /// Made with the M17 project's C library: handheld, 35.75 N 78.64 W, 100 m, 90 degrees, 50 km/h.
    const REFERENCE: [u8; 14] = [0x12, 0xE0, 0x5A, 0x32, 0xD8, 0x2D, 0xC8, 0x14, 0x07, 0x04, 0xB0, 0x06, 0x40, 0x00];

    fn lsf(type_field: u16, meta: [u8; 14]) -> Lsf {
        Lsf { dst: Address::Broadcast, src: Address::parse("N0CALL").unwrap(), type_field: TypeField(type_field), meta }
    }

    #[test]
    fn decodes_the_reference_encoding() {
        let p = Position::from_lsf(&lsf(0x0025, REFERENCE)).unwrap();
        assert_eq!(p.station, Station::Handheld);
        assert!((p.latitude - 35.75).abs() < 1e-4 && (p.longitude + 78.64).abs() < 1e-4, "{p:?}");
        assert_eq!((p.altitude_m, p.velocity), (Some(100.0), Some((90, 50.0))));
        // Altitude and velocity not marked valid are left out.
        let mut m = REFERENCE;
        m[1] = (m[1] & 0x0F) | 0x80;
        let p = Position::from_lsf(&lsf(0x0025, m)).unwrap();
        assert_eq!((p.altitude_m, p.velocity), (None, None));
    }

    #[test]
    fn refuses_what_is_not_a_valid_position() {
        for t in [0x0005, 0x0045, 0x0065, 0x002D, 0x0035, 0x0024, 0x2025] {
            assert_eq!(Position::from_lsf(&lsf(t, REFERENCE)), None, "TYPE {t:04x}");
        }
        let with = |i: usize, v: u8| {
            let mut m = REFERENCE;
            m[i] = v;
            Position::from_lsf(&lsf(0x0025, m))
        };
        assert_eq!(with(1, 0x70), None, "position not valid");
        assert_eq!(with(0, 0x03), None, "reserved station type");
        assert_eq!(with(0, 0x22), None, "reserved data source");
        assert_eq!(with(13, 1), None, "reserved bits");
        let mut m = REFERENCE;
        m[3..9].fill(0);
        assert_eq!(Position::from_lsf(&lsf(0x0025, m)), None, "no fix");
        // Version 1 layout: source, station type, whole and fractional degrees, ...
        let v1 = [0x01, 0x02, 35, 0xC0, 0x00, 78, 0xA3, 0xD7, 0x0F, 0x07, 0x24, 0x00, 0x5A, 0x1F];
        assert_eq!(Position::from_lsf(&lsf(0x0025, v1)), None);
    }
}
