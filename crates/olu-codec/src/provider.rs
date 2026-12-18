//! The provider interface and registry.

use std::sync::Arc;

/// A voice codec profile: one frame format on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    /// G.711 µ-law, 20 ms.
    Ulaw,
    /// G.711 A-law, 20 ms.
    Alaw,
    /// GSM 06.10 full rate, 20 ms / 33 bytes.
    Gsm,
    /// Codec2 3200 bit/s, 20 ms / 8 bytes (M17 voice).
    Codec2_3200,
    /// Codec2 1600 bit/s, 40 ms / 8 bytes (M17 voice + data).
    Codec2_1600,
    /// IMBE 4400 (P25 Phase 1, YSF voice full-rate), 20 ms / 11 bytes: u0..u7 MSB first, no FEC.
    Imbe,
    /// AMBE 2400x1200 (D-STAR), 20 ms / 9 bytes as on the air, with FEC.
    AmbeDstar,
    /// AMBE+2 2450x1150 (DMR), 20 ms / 9 bytes: one 72-bit voice frame, with FEC.
    Ambe2Dmr,
    /// AMBE+2 2450 without FEC, 20 ms / 7 bytes: 49 bits MSB first.
    Ambe2,
}

impl Profile {
    pub const ALL: [Profile; 9] = [
        Profile::Ulaw,
        Profile::Alaw,
        Profile::Gsm,
        Profile::Codec2_3200,
        Profile::Codec2_1600,
        Profile::Imbe,
        Profile::AmbeDstar,
        Profile::Ambe2Dmr,
        Profile::Ambe2,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Ulaw => "ulaw",
            Profile::Alaw => "alaw",
            Profile::Gsm => "gsm",
            Profile::Codec2_3200 => "codec2-3200",
            Profile::Codec2_1600 => "codec2-1600",
            Profile::Imbe => "imbe",
            Profile::AmbeDstar => "ambe-dstar",
            Profile::Ambe2Dmr => "ambe2-dmr",
            Profile::Ambe2 => "ambe2",
        }
    }

    /// PCM samples in one frame.
    pub fn samples(self) -> usize {
        match self {
            Profile::Codec2_1600 => 320,
            _ => 160,
        }
    }

    /// Bytes in one encoded frame.
    pub fn frame_bytes(self) -> usize {
        match self {
            Profile::Ulaw | Profile::Alaw => 160,
            Profile::Gsm => 33,
            Profile::Codec2_3200 | Profile::Codec2_1600 => 8,
            Profile::Imbe => 11,
            Profile::AmbeDstar | Profile::Ambe2Dmr => 9,
            Profile::Ambe2 => 7,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("no provider can {0} {1}")]
    Unavailable(&'static str, &'static str),
    #[error("{0}: expected {1} bytes or samples, got {2}")]
    BadLength(&'static str, usize, usize),
    #[error("{0}: frame not decodable")]
    BadFrame(&'static str),
    #[error("provider {0}: {1}")]
    Provider(String, String),
}

/// Encodes one frame of [`Profile::samples`] samples to [`Profile::frame_bytes`] bytes.
pub trait Encoder: Send {
    fn profile(&self) -> Profile;
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError>;
}

/// Decodes one frame to [`Profile::samples`] samples.
pub trait Decoder: Send {
    fn profile(&self) -> Profile;
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Capability {
    pub profile: Profile,
    pub encode: bool,
    pub decode: bool,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    fn capabilities(&self) -> Vec<Capability>;
    fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, CodecError>;
    fn decoder(&self, p: Profile) -> Result<Box<dyn Decoder>, CodecError>;
    /// Device state, for providers backed by hardware.
    fn device_status(&self) -> Option<crate::dvsi::DeviceStatus> {
        None
    }
    /// Channels the provider can run at once (None: limited only by the host).
    fn channels(&self) -> Option<usize> {
        None
    }
}

pub(crate) fn check_len(what: &'static str, want: usize, got: usize) -> Result<(), CodecError> {
    if want == got {
        Ok(())
    } else {
        Err(CodecError::BadLength(what, want, got))
    }
}

/// The codecs written in OLU: G.711 and GSM.
pub struct Builtin;

struct G711 {
    profile: Profile,
}

impl Encoder for G711 {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        check_len(self.profile.name(), 160, pcm.len())?;
        let f = if self.profile == Profile::Ulaw { crate::g711::ulaw_encode } else { crate::g711::alaw_encode };
        Ok(pcm.iter().map(|&s| f(s)).collect())
    }
}

impl Decoder for G711 {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError> {
        check_len(self.profile.name(), 160, frame.len())?;
        let f = if self.profile == Profile::Ulaw { crate::g711::ulaw_decode } else { crate::g711::alaw_decode };
        Ok(frame.iter().map(|&b| f(b)).collect())
    }
}

struct GsmEnc(crate::gsm::Encoder);
struct GsmDec(crate::gsm::Decoder);

impl Encoder for GsmEnc {
    fn profile(&self) -> Profile {
        Profile::Gsm
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        check_len("gsm", 160, pcm.len())?;
        Ok(self.0.encode(pcm).to_vec())
    }
}

impl Decoder for GsmDec {
    fn profile(&self) -> Profile {
        Profile::Gsm
    }
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError> {
        check_len("gsm", 33, frame.len())?;
        self.0.decode(frame).map(|s| s.to_vec()).ok_or(CodecError::BadFrame("gsm"))
    }
}

impl Provider for Builtin {
    fn name(&self) -> &str {
        "builtin"
    }
    fn capabilities(&self) -> Vec<Capability> {
        [Profile::Ulaw, Profile::Alaw, Profile::Gsm].into_iter().map(|profile| Capability { profile, encode: true, decode: true }).collect()
    }
    fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, CodecError> {
        match p {
            Profile::Ulaw | Profile::Alaw => Ok(Box::new(G711 { profile: p })),
            Profile::Gsm => Ok(Box::new(GsmEnc(crate::gsm::Encoder::new()))),
            _ => Err(CodecError::Unavailable("encode", p.name())),
        }
    }
    fn decoder(&self, p: Profile) -> Result<Box<dyn Decoder>, CodecError> {
        match p {
            Profile::Ulaw | Profile::Alaw => Ok(Box::new(G711 { profile: p })),
            Profile::Gsm => Ok(Box::new(GsmDec(crate::gsm::Decoder::new()))),
            _ => Err(CodecError::Unavailable("decode", p.name())),
        }
    }
}

/// Providers in order of preference.
#[derive(Clone, Default)]
pub struct Registry {
    providers: Vec<Arc<dyn Provider>>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    pub fn add(&mut self, p: Arc<dyn Provider>) {
        self.providers.push(p);
    }

    pub fn providers(&self) -> impl Iterator<Item = &Arc<dyn Provider>> {
        self.providers.iter()
    }

    fn find(&self, p: Profile, encode: bool) -> Option<&Arc<dyn Provider>> {
        self.providers.iter().find(|pr| pr.capabilities().iter().any(|c| c.profile == p && if encode { c.encode } else { c.decode }))
    }

    pub fn can_encode(&self, p: Profile) -> bool {
        self.find(p, true).is_some()
    }

    pub fn can_decode(&self, p: Profile) -> bool {
        self.find(p, false).is_some()
    }

    /// An encoder from the first provider that has one, and that provider's name.
    pub fn encoder(&self, p: Profile) -> Result<(Box<dyn Encoder>, String), CodecError> {
        let pr = self.find(p, true).ok_or(CodecError::Unavailable("encode", p.name()))?;
        Ok((pr.encoder(p)?, pr.name().to_string()))
    }

    pub fn decoder(&self, p: Profile) -> Result<(Box<dyn Decoder>, String), CodecError> {
        let pr = self.find(p, false).ok_or(CodecError::Unavailable("decode", p.name()))?;
        Ok((pr.decoder(p)?, pr.name().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_through_registry() {
        let mut r = Registry::new();
        r.add(Arc::new(Builtin));
        assert!(r.can_encode(Profile::Gsm) && !r.can_encode(Profile::Codec2_3200));
        let (mut e, who) = r.encoder(Profile::Ulaw).unwrap();
        assert_eq!(who, "builtin");
        let pcm: Vec<i16> = (0..160).map(|i| (i * 100) as i16).collect();
        let u = e.encode(&pcm).unwrap();
        let (mut d, _) = r.decoder(Profile::Ulaw).unwrap();
        let back = d.decode(&u).unwrap();
        assert!(back.iter().zip(&pcm).all(|(a, b)| (a - b).abs() <= (b.abs() / 16).max(8)));
        assert!(matches!(e.encode(&pcm[..10]), Err(CodecError::BadLength(..))));
        assert_eq!(r.encoder(Profile::Codec2_1600).err(), Some(CodecError::Unavailable("encode", "codec2-1600")));
        let (mut g, _) = r.decoder(Profile::Gsm).unwrap();
        assert_eq!(g.decode(&[0u8; 33]).err(), Some(CodecError::BadFrame("gsm")), "no 0xD signature");
    }
}
