//! Receive GPS-A positions from the D-STAR DV slow-data channel.
use crate::header::crc;

const SYNC: [u8; 3] = [0x55, 0x2d, 0x16];
const SCRAMBLE: [u8; 3] = [0x70, 0x4f, 0x93];
const MAX_LINE: usize = 480;

/// A CRC-checked GPS-A position in TNC2 format, ready for an APRS-IS gate.
#[derive(PartialEq, Eq)]
pub struct Position {
    line: String,
    source_end: usize,
    payload_start: usize,
}

impl Position {
    pub fn source(&self) -> &str {
        &self.line[..self.source_end]
    }

    pub fn matches_station(&self, station: &str) -> bool {
        let source = self.source().split('-').next().unwrap_or_default();
        source.eq_ignore_ascii_case(station)
            // Seven-character D-STAR callsigns append the radio ID without a hyphen.
            || (station.len() == 7
                && source.len() == 8
                && source[..7].eq_ignore_ascii_case(station))
    }

    pub fn gated_line(&self, login: &str) -> String {
        let (header, payload) = self.line.split_at(self.payload_start);
        format!("{header},qAR,{login}{payload}\r\n")
    }

    pub fn payload(&self) -> &str {
        &self.line[self.payload_start + 1..]
    }
}

/// A TNC2 address (including the optional SSID).
pub fn valid_address(value: &str) -> bool {
    let (call, ssid) = value
        .split_once('-')
        .map_or((value, None), |(call, ssid)| (call, Some(ssid)));
    (3..=9).contains(&call.len())
        && value.len() <= 9
        && call.bytes().all(|c| c.is_ascii_alphanumeric())
        && ssid.is_none_or(|s| {
            (1..=2).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}

fn coordinate(data: &[u8], digits: usize, max: u16, direction: &[u8; 2]) -> bool {
    let number = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u16>().ok();
    if !data[..digits + 2]
        .iter()
        .chain(&data[digits + 3..digits + 5])
        .all(u8::is_ascii_digit)
        || data[digits + 2] != b'.'
        || !direction.contains(&data[digits + 5])
    {
        return false;
    }
    let degrees = number(&data[..digits]).expect("digits checked");
    let minutes = number(&data[digits..digits + 2]).expect("digits checked");
    let hundredths = number(&data[digits + 3..digits + 5]).expect("digits checked");
    degrees <= max && minutes < 60 && (degrees != max || (minutes == 0 && hundredths == 0))
}

fn is_position(payload: &[u8]) -> bool {
    let start = match payload.first() {
        Some(b'!' | b'=') => 1,
        Some(b'/' | b'@')
            if payload
                .get(1..7)
                .is_some_and(|ts| ts.iter().all(u8::is_ascii_digit))
                && payload.get(7).is_some_and(|b| b"zh/".contains(b)) =>
        {
            8
        }
        _ => return false,
    };
    let Some(field) = payload.get(start..start + 19) else {
        return false;
    };
    coordinate(&field[..8], 2, 90, b"NS")
        && (b"/\\".contains(&field[8]) || field[8].is_ascii_alphanumeric())
        && coordinate(&field[9..18], 3, 180, b"EW")
        && field[18].is_ascii_graphic()
}

fn parse(line: &[u8]) -> Option<Position> {
    let envelope = line.strip_prefix(b"$$CRC")?;
    let (check, rest) = envelope.split_at_checked(4)?;
    if !check.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let check = u16::from_str_radix(std::str::from_utf8(check).ok()?, 16).ok()?;
    let packet = rest.strip_prefix(b",")?;
    if u16::from_le_bytes(crc(packet)) != check {
        return None;
    }
    let bytes = packet.strip_suffix(b"\r")?;
    if !bytes.iter().all(|b| (b' '..=b'~').contains(b)) {
        return None;
    }
    let line = std::str::from_utf8(bytes).ok()?;
    let (header, payload) = line.split_once(':')?;
    let (source, destination_path) = header.split_once('>')?;
    let mut route = destination_path.split(',');
    let destination = route.next()?;
    if !valid_address(source) || !valid_address(destination) || !is_position(payload.as_bytes()) {
        return None;
    }
    for hop in route {
        let hop = hop.strip_suffix('*').unwrap_or(hop);
        let upper = hop.to_ascii_uppercase();
        if !valid_address(hop)
            || matches!(upper.as_str(), "NOGATE" | "RFONLY" | "TCPIP" | "TCPXX")
            || (hop.len() == 3 && upper.starts_with("QA"))
        {
            return None;
        }
    }
    Some(Position {
        line: line.into(),
        source_end: source.len(),
        payload_start: header.len(),
    })
}

/// One decoder per incoming DV stream. Loss discards the incomplete line,
/// but a normally placed sync frame preserves a report spanning two cycles.
#[derive(Default)]
pub struct Decoder {
    expected: Option<u8>,
    first: [u8; 3],
    line: Vec<u8>,
    overflow: bool,
}

impl Decoder {
    pub fn push(&mut self, sequence: u8, data: [u8; 3]) -> Option<Position> {
        let seq = sequence & 0x1f;
        if seq > 20 || self.expected == Some((seq + 1) % 21) {
            return None;
        }
        if self.expected != Some(seq) {
            self.expected = None;
            self.line.clear();
            self.overflow = false;
        }
        if seq == 0 {
            self.expected = (data == SYNC).then_some(1);
            return None;
        }
        self.expected?;
        self.expected = Some((seq + 1) % 21);
        let data = [
            data[0] ^ SCRAMBLE[0],
            data[1] ^ SCRAMBLE[1],
            data[2] ^ SCRAMBLE[2],
        ];
        if seq % 2 != 0 {
            self.first = data;
            return None;
        }
        let kind = self.first[0];
        if !(0x31..=0x35).contains(&kind) {
            return None;
        }

        let block = [self.first[1], self.first[2], data[0], data[1], data[2]];
        let mut position = None;
        for &byte in &block[..usize::from(kind & 0x0f)] {
            if self.line.is_empty() && byte == b'\n' {
                continue;
            }
            if self.line.len() == MAX_LINE {
                self.overflow = true;
            }
            if !self.overflow {
                self.line.push(byte);
            }
            if byte == b'\r' {
                if !self.overflow && position.is_none() {
                    position = parse(&self.line);
                }
                self.line.clear();
                self.overflow = false;
            }
        }
        position
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The CRC in this published GPS-A example is independent of the encoder.
    const EXAMPLE: &[u8] = b"$$CRCCE3E,AE5PL-T>API282,DSTAR*:!3302.39N/09644.66W>/\r";

    fn frames(line: &[u8]) -> Vec<(u8, [u8; 3])> {
        let mut frames = Vec::new();
        let mut seq = 0;
        for chunk in line.chunks(5) {
            if seq == 0 {
                frames.push((0, SYNC));
                seq = 1;
            }
            let mut block = [b'f'; 6];
            block[0] = 0x30 | chunk.len() as u8;
            block[1..1 + chunk.len()].copy_from_slice(chunk);
            for half in block.chunks_exact(3) {
                frames.push((
                    seq,
                    [
                        half[0] ^ SCRAMBLE[0],
                        half[1] ^ SCRAMBLE[1],
                        half[2] ^ SCRAMBLE[2],
                    ],
                ));
                seq = (seq + 1) % 21;
            }
        }
        frames
    }

    #[test]
    fn published_position_spans_sync_boundary() {
        let mut decoder = Decoder::default();
        let positions: Vec<_> = frames(EXAMPLE)
            .into_iter()
            .filter_map(|(seq, data)| decoder.push(seq, data))
            .collect();
        assert_eq!(positions.len(), 1);
        assert!(positions[0].matches_station("AE5PL"));
        assert!(!positions[0].matches_station("AE5P"));
        assert_eq!(
            positions[0].gated_line("N0CALL-10"),
            "AE5PL-T>API282,DSTAR*,qAR,N0CALL-10:!3302.39N/09644.66W>/\r\n"
        );
    }

    #[test]
    fn rejects_bad_crc_packet_loss_and_non_positions() {
        let mut corrupt = EXAMPLE.to_vec();
        corrupt[5] = b'A';
        assert!(parse(&corrupt).is_none());
        let mut decoder = Decoder::default();
        let positions = frames(EXAMPLE)
            .into_iter()
            .enumerate()
            .filter_map(|(i, (seq, data))| {
                if i == 6 {
                    None
                } else {
                    decoder.push(seq, data)
                }
            })
            .count();
        assert_eq!(positions, 0);
        for packet in [
            "N0CALL>APRS,NOGATE:!3302.39N/09644.66W>/\r",
            "N0CALL>APRS,DSTAR*,qAR,N0CALL:!3302.39N/09644.66W>/\r",
            "N0CALL>APRS,DSTAR*::APRS     :message\r",
            "N0CALL>APRS,DSTAR*:!9960.99N/09644.66W>/\r",
        ] {
            let line = format!(
                "$$CRC{:04X},{packet}",
                u16::from_le_bytes(crc(packet.as_bytes()))
            );
            assert!(parse(line.as_bytes()).is_none(), "{packet}");
        }
    }
}
