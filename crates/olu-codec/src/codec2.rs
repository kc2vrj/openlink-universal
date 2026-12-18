//! Codec2 (3200 and 1600 bit/s, used by M17) through the shared Codec2 library, loaded at run
//! time: OLU builds without it, and the provider reports itself unavailable when it is missing.

use crate::provider::{check_len, Capability, CodecError, Decoder, Encoder, Profile, Provider};
use libloading::Library;
use std::ffi::c_void;
use std::os::raw::{c_int, c_short, c_uchar};
use std::sync::Arc;

type Create = unsafe extern "C" fn(c_int) -> *mut c_void;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Encode = unsafe extern "C" fn(*mut c_void, *mut c_uchar, *mut c_short);
type Decode = unsafe extern "C" fn(*mut c_void, *mut c_short, *const c_uchar);
type PerFrame = unsafe extern "C" fn(*mut c_void) -> c_int;

const MODE_3200: c_int = 0;
const MODE_1600: c_int = 2;

/// File names tried when no path is given: Debian 12 ships 1.0, Ubuntu 24.04 and Debian 13 ship 1.2.
pub const DEFAULT_NAMES: [&str; 3] = ["libcodec2.so.1.0", "libcodec2.so.1.2", "libcodec2.so"];

struct Lib {
    // Kept alive for the function pointers below.
    _lib: Library,
    create: Create,
    destroy: Destroy,
    encode: Encode,
    decode: Decode,
    samples: PerFrame,
    bytes: PerFrame,
}

pub struct Codec2 {
    lib: Arc<Lib>,
    path: String,
}

impl Codec2 {
    /// Load the library from `path`, or by its usual names.
    pub fn load(path: Option<&str>) -> Result<Codec2, CodecError> {
        let names: Vec<&str> = match path {
            Some(p) => vec![p],
            None => DEFAULT_NAMES.to_vec(),
        };
        let mut last = String::new();
        for name in names {
            // SAFETY: loading a shared library runs its initialisers; the Codec2 library has none
            // beyond the C runtime's.
            match unsafe { Library::new(name) } {
                Ok(lib) => return Codec2::from_library(lib, name),
                Err(e) => last = e.to_string(),
            }
        }
        Err(CodecError::Provider("codec2".into(), last))
    }

    fn from_library(lib: Library, path: &str) -> Result<Codec2, CodecError> {
        let err = |e: libloading::Error| CodecError::Provider("codec2".into(), e.to_string());
        // SAFETY: the symbol types match the Codec2 C API (codec2.h).
        unsafe {
            let create = *lib.get::<Create>(b"codec2_create\0").map_err(err)?;
            let destroy = *lib.get::<Destroy>(b"codec2_destroy\0").map_err(err)?;
            let encode = *lib.get::<Encode>(b"codec2_encode\0").map_err(err)?;
            let decode = *lib.get::<Decode>(b"codec2_decode\0").map_err(err)?;
            let samples = *lib.get::<PerFrame>(b"codec2_samples_per_frame\0").map_err(err)?;
            let bytes = *lib.get::<PerFrame>(b"codec2_bytes_per_frame\0").map_err(err)?;
            Ok(Codec2 { lib: Arc::new(Lib { _lib: lib, create, destroy, encode, decode, samples, bytes }), path: path.to_string() })
        }
    }

    /// Where the library was loaded from.
    pub fn path(&self) -> &str {
        &self.path
    }

    fn state(&self, p: Profile) -> Result<State, CodecError> {
        let mode = match p {
            Profile::Codec2_3200 => MODE_3200,
            Profile::Codec2_1600 => MODE_1600,
            _ => return Err(CodecError::Unavailable("use", p.name())),
        };
        // SAFETY: codec2_create returns an owned state or null.
        let ptr = unsafe { (self.lib.create)(mode) };
        if ptr.is_null() {
            return Err(CodecError::Provider("codec2".into(), format!("{} is not built into this library", p.name())));
        }
        let st = State { lib: self.lib.clone(), ptr, profile: p };
        // SAFETY: ptr is a live state.
        let (n, b) = unsafe { ((self.lib.samples)(ptr), (self.lib.bytes)(ptr)) };
        if n as usize != p.samples() || b as usize != p.frame_bytes() {
            return Err(CodecError::Provider("codec2".into(), format!("{}: library frame is {n} samples / {b} bytes", p.name())));
        }
        Ok(st)
    }
}

/// One Codec2 state: owned by one encoder or decoder, used by one thread at a time.
struct State {
    lib: Arc<Lib>,
    ptr: *mut c_void,
    profile: Profile,
}

// SAFETY: a Codec2 state has no thread affinity; State is never shared, only moved.
unsafe impl Send for State {}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: ptr came from codec2_create and is destroyed once.
        unsafe { (self.lib.destroy)(self.ptr) }
    }
}

impl Encoder for State {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        check_len(self.profile.name(), self.profile.samples(), pcm.len())?;
        let mut speech = pcm.to_vec();
        let mut bits = vec![0u8; self.profile.frame_bytes()];
        // SAFETY: buffers are the sizes the state reported.
        unsafe { (self.lib.encode)(self.ptr, bits.as_mut_ptr(), speech.as_mut_ptr()) };
        Ok(bits)
    }
}

impl Decoder for State {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError> {
        check_len(self.profile.name(), self.profile.frame_bytes(), frame.len())?;
        let mut speech = vec![0i16; self.profile.samples()];
        // SAFETY: as above.
        unsafe { (self.lib.decode)(self.ptr, speech.as_mut_ptr(), frame.as_ptr()) };
        Ok(speech)
    }
}

impl Provider for Codec2 {
    fn name(&self) -> &str {
        "codec2"
    }
    fn capabilities(&self) -> Vec<Capability> {
        [Profile::Codec2_3200, Profile::Codec2_1600].into_iter().filter(|p| self.state(*p).is_ok()).map(|profile| Capability { profile, encode: true, decode: true }).collect()
    }
    fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, CodecError> {
        Ok(Box::new(self.state(p)?))
    }
    fn decoder(&self, p: Profile) -> Result<Box<dyn Decoder>, CodecError> {
        Ok(Box::new(self.state(p)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_is_an_error() {
        assert!(matches!(Codec2::load(Some("/nonexistent/libcodec2.so")), Err(CodecError::Provider(..))));
    }

    fn run(c: &Codec2, p: Profile, pcm: &[i16]) -> Vec<i16> {
        let (mut e, mut d) = (c.encoder(p).unwrap(), c.decoder(p).unwrap());
        pcm.chunks_exact(p.samples()).flat_map(|f| d.decode(&e.encode(f).unwrap()).unwrap()).collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// Share of the energy at `hz`.
    fn at(x: &[i16], hz: f64) -> f64 {
        let k = 2.0 * (2.0 * std::f64::consts::PI * hz / 8000.0).cos();
        let (mut s1, mut s2) = (0.0, 0.0);
        for &v in x {
            let s = f64::from(v) + k * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        (s1 * s1 + s2 * s2 - k * s1 * s2) / (rms(x).powi(2) * (x.len() * x.len()) as f64 / 2.0)
    }

    /// A vowel-like test signal: a 125 Hz pulse train through resonators at 700 and 1200 Hz.
    fn vowel(n: usize) -> Vec<i16> {
        let mut y = [[0.0f64; 2]; 2];
        let mut res = |x: f64, k: usize, f: f64, bw: f64| {
            let r = (-std::f64::consts::PI * bw / 8000.0).exp();
            let v = x + 2.0 * r * (2.0 * std::f64::consts::PI * f / 8000.0).cos() * y[k][0] - r * r * y[k][1];
            y[k] = [v, y[k][0]];
            v
        };
        let raw: Vec<f64> = (0..n).map(|i| {
            let a = res(if i % 64 == 0 { 1.0 } else { 0.0 }, 0, 700.0, 80.0);
            res(a, 1, 1200.0, 100.0)
        }).collect();
        let m = raw.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        raw.iter().map(|v| (v / m * 12000.0) as i16).collect()
    }

    /// Runs where the library is installed; elsewhere says so and passes.
    #[test]
    fn round_trip_if_installed() {
        let Ok(c) = Codec2::load(None) else {
            eprintln!("codec2 library not installed: skipped");
            return;
        };
        let tone: Vec<i16> = (0..16000).map(|i| ((2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 8000.0).sin() * 8000.0) as i16).collect();
        let v = vowel(16000);
        for (p, min_ratio) in [(Profile::Codec2_3200, 0.9), (Profile::Codec2_1600, 0.7)] {
            assert!(c.capabilities().iter().any(|k| k.profile == p));
            // A 1 kHz tone keeps its frequency (its level drops: the codec models speech).
            let out = run(&c, p, &tone);
            assert_eq!(out.len(), tone.len());
            // Per 20 ms frame: the codec re-synthesises phase each frame.
            let r = out[3200..].chunks(160).map(|f| at(f, 1000.0)).sum::<f64>() / ((out.len() - 3200) / 160) as f64;
            assert!(r > min_ratio, "{}: ratio {r}", p.name());
            // A vowel keeps its level within 6 dB.
            let out = run(&c, p, &v);
            let gain = rms(&out[3200..]) / rms(&v[3200..]);
            assert!((0.5..2.0).contains(&gain), "{}: gain {gain}", p.name());
        }
    }
}
