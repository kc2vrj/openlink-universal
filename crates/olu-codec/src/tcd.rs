//! IMBE, D-STAR AMBE and AMBE+2 through `libolu_tcd.so`: the software vocoders of a tcd checkout
//! the operator builds with `providers/tcd/build.sh`, loaded at run time. OLU ships none of it.

use crate::provider::{check_len, Capability, CodecError, Decoder, Encoder, Profile, Provider};
use libloading::Library;
use std::ffi::c_void;
use std::os::raw::c_int;
use std::sync::Arc;

type Abi = unsafe extern "C" fn() -> c_int;
type New = unsafe extern "C" fn(c_int) -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type Enc = unsafe extern "C" fn(*mut c_void, *const i16, *mut u8) -> c_int;
type Dec = unsafe extern "C" fn(*mut c_void, *const u8, *mut i16) -> c_int;

/// 2: the 49-bit encoder fills its frame itself (tcd's packing leaves the 49th bit undefined).
const ABI: c_int = 2;

fn id(p: Profile) -> Option<c_int> {
    match p {
        Profile::Imbe => Some(1),
        Profile::AmbeDstar => Some(2),
        Profile::Ambe2Dmr => Some(3),
        Profile::Ambe2 => Some(4),
        _ => None,
    }
}

const PROFILES: [Profile; 4] = [Profile::Imbe, Profile::AmbeDstar, Profile::Ambe2Dmr, Profile::Ambe2];

struct Lib {
    _lib: Library,
    new: New,
    free: Free,
    enc: Enc,
    dec: Dec,
}

pub struct Tcd {
    lib: Arc<Lib>,
    path: String,
}

impl Tcd {
    pub fn load(path: &str) -> Result<Tcd, CodecError> {
        let err = |e: libloading::Error| CodecError::Provider("tcd".into(), e.to_string());
        // SAFETY: loading runs the library's static constructors (tcd's tables).
        let lib = unsafe { Library::new(path) }.map_err(err)?;
        // SAFETY: the symbol types match providers/tcd/olu_tcd.cpp.
        unsafe {
            let abi = (*lib.get::<Abi>(b"olu_tcd_abi\0").map_err(err)?)();
            if abi != ABI {
                return Err(CodecError::Provider("tcd".into(), format!("{path}: interface version {abi}, need {ABI}: rebuild it")));
            }
            let new = *lib.get::<New>(b"olu_tcd_new\0").map_err(err)?;
            let free = *lib.get::<Free>(b"olu_tcd_free\0").map_err(err)?;
            let enc = *lib.get::<Enc>(b"olu_tcd_encode\0").map_err(err)?;
            let dec = *lib.get::<Dec>(b"olu_tcd_decode\0").map_err(err)?;
            Ok(Tcd { lib: Arc::new(Lib { _lib: lib, new, free, enc, dec }), path: path.to_string() })
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    fn state(&self, p: Profile) -> Result<State, CodecError> {
        let i = id(p).ok_or(CodecError::Unavailable("use", p.name()))?;
        // SAFETY: returns an owned handle or null.
        let ptr = unsafe { (self.lib.new)(i) };
        if ptr.is_null() {
            return Err(CodecError::Provider("tcd".into(), format!("could not start {}", p.name())));
        }
        Ok(State { lib: self.lib.clone(), ptr, profile: p })
    }
}

struct State {
    lib: Arc<Lib>,
    ptr: *mut c_void,
    profile: Profile,
}

// SAFETY: a vocoder handle has no thread affinity; State is moved, never shared.
unsafe impl Send for State {}

impl Drop for State {
    fn drop(&mut self) {
        // SAFETY: freed once.
        unsafe { (self.lib.free)(self.ptr) }
    }
}

impl Encoder for State {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        check_len(self.profile.name(), 160, pcm.len())?;
        let mut out = vec![0u8; self.profile.frame_bytes()];
        // SAFETY: 160 samples in, frame_bytes out.
        let n = unsafe { (self.lib.enc)(self.ptr, pcm.as_ptr(), out.as_mut_ptr()) };
        if n as usize != out.len() {
            return Err(CodecError::Provider("tcd".into(), format!("{} encode returned {n}", self.profile.name())));
        }
        Ok(out)
    }
}

struct DmrFec(State);

impl Encoder for DmrFec {
    fn profile(&self) -> Profile {
        Profile::Ambe2Dmr
    }
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, CodecError> {
        let p: [u8; 7] = self.0.encode(pcm)?.try_into().map_err(|_| CodecError::Provider("tcd".into(), "ambe2 frame size".into()))?;
        Ok(crate::ambe2::params_to_dmr(&p).to_vec())
    }
}

impl Decoder for State {
    fn profile(&self) -> Profile {
        self.profile
    }
    fn decode(&mut self, frame: &[u8]) -> Result<Vec<i16>, CodecError> {
        check_len(self.profile.name(), self.profile.frame_bytes(), frame.len())?;
        let mut pcm = vec![0i16; 160];
        // SAFETY: frame_bytes in, 160 samples out.
        let r = unsafe { (self.lib.dec)(self.ptr, frame.as_ptr(), pcm.as_mut_ptr()) };
        if r != 0 {
            return Err(CodecError::Provider("tcd".into(), format!("{} decode returned {r}", self.profile.name())));
        }
        Ok(pcm)
    }
}

impl Provider for Tcd {
    fn name(&self) -> &str {
        "tcd"
    }
    fn capabilities(&self) -> Vec<Capability> {
        PROFILES.into_iter().map(|profile| Capability { profile, encode: true, decode: true }).collect()
    }
    fn encoder(&self, p: Profile) -> Result<Box<dyn Encoder>, CodecError> {
        if p == Profile::Ambe2Dmr {
            // The 49 parameter bits from the vocoder, the DMR FEC from OLU.
            return Ok(Box::new(DmrFec(self.state(Profile::Ambe2)?)));
        }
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
        assert!(matches!(Tcd::load("/nonexistent/libolu_tcd.so"), Err(CodecError::Provider(..))));
    }

    /// Share of a 160-sample frame's energy between 800 and 1300 Hz (DFT bins, 50 Hz apart).
    fn band_share(x: &[i16]) -> f64 {
        let n = x.len();
        let p: Vec<f64> = (0..=n / 2)
            .map(|k| {
                let (mut re, mut im) = (0.0, 0.0);
                for (t, &v) in x.iter().enumerate() {
                    let a = 2.0 * std::f64::consts::PI * (k * t) as f64 / n as f64;
                    re += f64::from(v) * a.cos();
                    im += f64::from(v) * a.sin();
                }
                re * re + im * im
            })
            .collect();
        let total: f64 = p.iter().sum();
        p[16..=26].iter().sum::<f64>() / total.max(1.0)
    }

    /// With OLU_TCD_LIB set to a built libolu_tcd.so: every profile round-trips a 1 kHz tone
    /// with its energy near 1 kHz. (These speech vocoders move a pure tone a little: IMBE puts
    /// it near 1.15 kHz. interop/xcode checks speech.)
    #[test]
    fn round_trip_if_built() {
        let Ok(path) = std::env::var("OLU_TCD_LIB") else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        let t = Tcd::load(&path).unwrap();
        for p in PROFILES {
            let (mut e, mut d) = (t.encoder(p).unwrap(), t.decoder(p).unwrap());
            let mut share = 0.0;
            for f in 0..50 {
                let pcm: Vec<i16> = (0..160).map(|i| ((2.0 * std::f64::consts::PI * 1000.0 * (f * 160 + i) as f64 / 8000.0).sin() * 8000.0) as i16).collect();
                let out = d.decode(&e.encode(&pcm).unwrap()).unwrap();
                assert_eq!(out.len(), 160);
                if f >= 10 {
                    share += band_share(&out) / 40.0;
                }
            }
            eprintln!("{}: 800-1300 Hz share {share:.3}", p.name());
            assert!(share > 0.8, "{}: {share}", p.name());
        }
    }

    /// With OLU_TCD_LIB set: starting and dropping vocoders gives their memory back.
    #[cfg(target_os = "linux")]
    #[test]
    fn vocoders_are_freed_if_built() {
        let Ok(path) = std::env::var("OLU_TCD_LIB") else {
            eprintln!("OLU_TCD_LIB not set: skipped");
            return;
        };
        // Memory is counted for the whole process: run in one of its own, away from other tests.
        if std::env::var_os("OLU_TEST_ALONE").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tcd::tests::vocoders_are_freed_if_built", "--nocapture"])
                .env("OLU_TEST_ALONE", "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let resident_kb = || -> usize {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
            line.split_ascii_whitespace().nth(1).unwrap().parse().unwrap()
        };
        let t = Tcd::load(&path).unwrap();
        let cycle = |n: usize| {
            for _ in 0..n {
                for p in PROFILES {
                    drop((t.encoder(p).unwrap(), t.decoder(p).unwrap()));
                }
            }
        };
        cycle(5);
        let before = resident_kb();
        cycle(25);
        let grown = resident_kb().saturating_sub(before);
        assert!(grown < 20_000, "200 vocoders left {grown} KB behind");
    }
}
