//! Level control between a decoder and the next encoder: an automatic gain control that brings
//! each talker towards one speech level, and a soft limiter so nothing reaches an encoder
//! clipped. Vocoders lose quality on hot input (D-STAR's AMBE most: clipped decoder output and
//! a poorer envelope) and on very quiet input, so a cross-mode call sounds best when every leg
//! is fed speech at a steady, moderate level.

/// Speech level the transcoder feeds encoders, dBFS RMS of a speech block (chosen by measuring
/// tandems of every vocoder on real speech: no clipping, steadier levels, fewer recognition
/// errors for quiet and loud talkers).
pub const TARGET_DBFS: f64 = -18.0;

/// 20 ms at 8 kHz: the gain changes once per block, smoothly across it.
const BLOCK: usize = 160;
/// Blocks quieter than this are not speech: the gain is held (noise is not pumped up).
const GATE_DBFS: f64 = -50.0;
/// Gain falls quickly (about 6 dB per 20 ms) when a talker is too loud, and rises slowly
/// (about 0.5 dB per 20 ms) when one is too quiet.
const ATTACK_DB: f64 = 6.0;
const RELEASE_DB: f64 = 0.5;
/// Limits of the gain.
const MAX_GAIN_DB: f64 = 15.0;
const MIN_GAIN_DB: f64 = -20.0;
/// The soft limiter starts here (about -3 dBFS) and approaches full scale smoothly.
const KNEE: f64 = 23_000.0;
const FULL: f64 = 32_767.0;

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-9).log10()
}

fn lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// One stream's level control.
#[derive(Debug, Clone)]
pub struct Leveler {
    /// Target level of a speech block, dBFS RMS.
    target_db: f64,
    /// Present gain, dB.
    gain_db: f64,
}

impl Leveler {
    pub fn new(target_dbfs: f64) -> Leveler {
        Leveler { target_db: target_dbfs, gain_db: 0.0 }
    }

    /// The gain now, in dB.
    pub fn gain_db(&self) -> f64 {
        self.gain_db
    }

    /// Levels `pcm` in place. Samples are processed in whole 20 ms blocks; a partial block at
    /// the end uses the present gain (and still goes through the limiter).
    pub fn process(&mut self, pcm: &mut [i16]) {
        for block in pcm.chunks_mut(BLOCK) {
            let from = self.gain_db;
            if block.len() == BLOCK {
                let rms = (block.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / BLOCK as f64).sqrt();
                let level = db(rms / FULL);
                if level > GATE_DBFS {
                    let want = (self.target_db - level).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
                    let step = want - self.gain_db;
                    self.gain_db += step.clamp(-ATTACK_DB, RELEASE_DB);
                }
            }
            // Ramp across the block, so the gain never jumps (no clicks).
            let n = block.len().max(1) as f64;
            for (i, v) in block.iter_mut().enumerate() {
                let g = lin(from + (self.gain_db - from) * (i as f64 + 1.0) / n);
                *v = limit(f64::from(*v) * g);
            }
        }
    }
}

/// The soft limiter: unchanged below the knee, then a smooth curve that never reaches full scale.
fn limit(x: f64) -> i16 {
    let a = x.abs();
    let y = if a <= KNEE { a } else { KNEE + (FULL - KNEE) * ((a - KNEE) / (FULL - KNEE)).tanh() };
    (y.copysign(x)).round().clamp(-FULL, FULL) as i16
}

/// Downward expander for analog audio: follows the background noise (receiver hiss, a sound
/// card's preamp) and turns it down between words, so level control and a vocoder do not
/// bring it up as a steady hiss or warble. Speech passes unchanged: it opens at once when a
/// block rises clearly above the noise, holds through short pauses, then closes smoothly.
#[derive(Debug, Clone)]
pub struct Expander {
    /// Estimated noise level, dBFS of a 20 ms block.
    floor_db: f64,
    /// Present attenuation, dB (0 open, down to -DEPTH).
    gain_db: f64,
    /// Blocks left before closing.
    hold: u32,
    /// The talker's speech level, dBFS (follows loud blocks, decays slowly).
    speech_db: f64,
}

/// How far the noise is turned down between words.
pub const EXPANDER_DEPTH_DB: f64 = 12.0;
/// A block this far above the noise is speech ...
const OPEN_ABOVE_DB: f64 = 9.0;
/// ... unless it is this far below the talker's speech: background noise that comes and goes
/// (a room, a fan, a fading signal) is not a steady floor.
const BELOW_SPEECH_DB: f64 = 20.0;
/// ... and so is anything this loud, whatever the noise estimate.
const OPEN_DBFS: f64 = -36.0;
/// 240 ms through pauses between syllables and words before closing.
const HOLD_BLOCKS: u32 = 12;
/// Closing speed, dB per 20 ms (12 dB in about 160 ms).
const CLOSE_DB: f64 = 1.5;
/// The noise estimate falls to a quieter block at once and rises 1 dB a second (speech does not
/// move it; a noisier receiver does, within seconds).
const FLOOR_RISE_DB: f64 = 0.02;

impl Default for Expander {
    fn default() -> Self {
        Expander { floor_db: -70.0, gain_db: 0.0, hold: 0, speech_db: -30.0 }
    }
}

impl Expander {
    pub fn new() -> Expander {
        Expander::default()
    }

    /// The noise estimate, dBFS.
    pub fn floor_db(&self) -> f64 {
        self.floor_db
    }

    pub fn process(&mut self, pcm: &mut [i16]) {
        for block in pcm.chunks_mut(BLOCK) {
            let from = self.gain_db;
            if block.len() == BLOCK {
                let rms = (block.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / BLOCK as f64).sqrt();
                let level = db(rms / FULL);
                // Digital silence says nothing about the noise.
                if level > -90.0 {
                    self.floor_db = if level < self.floor_db { level } else { self.floor_db + FLOOR_RISE_DB };
                }
                // Speech level: up a fifth of the way to a louder block, down 0.5 dB a second.
                if level > self.speech_db {
                    self.speech_db += (level - self.speech_db) * 0.2;
                } else {
                    self.speech_db = (self.speech_db - 0.01).max(self.floor_db + OPEN_ABOVE_DB + BELOW_SPEECH_DB);
                }
                if level > OPEN_DBFS || (level > self.floor_db + OPEN_ABOVE_DB && level > self.speech_db - BELOW_SPEECH_DB) {
                    self.gain_db = 0.0;
                    self.hold = HOLD_BLOCKS;
                } else if self.hold > 0 {
                    self.hold -= 1;
                } else {
                    self.gain_db = (self.gain_db - CLOSE_DB).max(-EXPANDER_DEPTH_DB);
                }
            }
            let n = block.len().max(1) as f64;
            for (i, v) in block.iter_mut().enumerate() {
                let g = lin(from + (self.gain_db - from) * (i as f64 + 1.0) / n);
                *v = (f64::from(*v) * g).round().clamp(-FULL, FULL) as i16;
            }
        }
    }
}

/// Corner of the high-pass filter on analog audio entering a cross bridge: the bottom of the
/// telephone voice band. Below it is mostly CTCSS (67-254 Hz), which a node fed flat audio
/// passes on, and hum; vocoders render a steady low tone as buzz and clicks.
pub const HIGHPASS_HZ: f64 = 300.0;

/// One biquad section (direct form I).
#[derive(Debug, Clone)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    /// A second-order high-pass section at `hz` with quality `q`, for 8 kHz audio.
    fn highpass(hz: f64, q: f64) -> Biquad {
        let w = 2.0 * std::f64::consts::PI * hz / 8000.0;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let b0 = (1.0 + cos) / 2.0 / a0;
        Biquad { b: [b0, -2.0 * b0, b0], a: [-2.0 * cos / a0, (1.0 - alpha) / a0], x: [0.0; 2], y: [0.0; 2] }
    }

    fn run(&mut self, v: f64) -> f64 {
        let y = self.b[0] * v + self.b[1] * self.x[0] + self.b[2] * self.x[1] - self.a[0] * self.y[0] - self.a[1] * self.y[1];
        self.x = [v, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

/// A fourth-order Butterworth high-pass filter (two sections): about 26 dB down an octave
/// below the corner, flat above it.
#[derive(Debug, Clone)]
pub struct HighPass([Biquad; 2]);

impl HighPass {
    pub fn new(hz: f64) -> HighPass {
        HighPass([Biquad::highpass(hz, 0.541_196_1), Biquad::highpass(hz, 1.306_563)])
    }

    pub fn process(&mut self, pcm: &mut [i16]) {
        for s in pcm.iter_mut() {
            let [lo, hi] = &mut self.0;
            let v = hi.run(lo.run(f64::from(*s)));
            *s = v.round().clamp(-32768.0, 32767.0) as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(level_dbfs: f64, n: usize) -> Vec<i16> {
        let a = lin(level_dbfs) * FULL * std::f64::consts::SQRT_2;
        (0..n).map(|i| (a * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 8000.0).sin()).round().clamp(-FULL, FULL) as i16).collect()
    }

    fn rms_db(x: &[i16]) -> f64 {
        db((x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt() / FULL)
    }

    #[test]
    fn quiet_and_loud_talkers_end_near_the_target() {
        for start in [-30.0, -18.0, -8.0, -3.0] {
            let mut l = Leveler::new(-18.0);
            let mut x = tone(start, 8000 * 3);
            l.process(&mut x);
            let tail = rms_db(&x[8000 * 2..]);
            assert!((tail + 18.0).abs() < 1.5, "from {start} dBFS: {tail:.1} dBFS after 2 s");
        }
        // A very quiet talker is lifted by the most the gain allows, no more (noise stays low).
        let mut l = Leveler::new(-18.0);
        let mut x = tone(-40.0, 8000 * 5);
        l.process(&mut x);
        assert!((rms_db(&x[8000 * 4..]) - (-40.0 + MAX_GAIN_DB)).abs() < 1.0);
    }

    #[test]
    fn loud_input_is_tamed_fast_and_never_clips() {
        let mut l = Leveler::new(-18.0);
        let mut x = tone(0.0, 8000);
        l.process(&mut x);
        assert!(x.iter().all(|v| v.unsigned_abs() < 32_767));
        // Within 100 ms the level is down by more than 15 dB.
        assert!(rms_db(&x[800..960]) < -12.0, "{:.1}", rms_db(&x[800..960]));
    }

    #[test]
    fn highpass_removes_ctcss_and_keeps_speech() {
        let sine = |hz: f64, n: usize| -> Vec<i16> { (0..n).map(|i| ((2.0 * std::f64::consts::PI * hz * i as f64 / 8000.0).sin() * 10000.0) as i16).collect() };
        let after = |hz: f64| {
            let mut x = sine(hz, 16000);
            super::HighPass::new(super::HIGHPASS_HZ).process(&mut x);
            rms_db(&x[8000..]) - rms_db(&sine(hz, 16000)[8000..])
        };
        // PL tones: up to 150 Hz at least 20 dB down (141.3 Hz: about 27); the top of the CTCSS
        // range less (203.5 Hz about 14 dB, 254.1 Hz about 7: a fourth-order Butterworth).
        for hz in [67.0, 100.0, 141.3] {
            assert!(after(hz) < -20.0, "{hz} Hz: {:.1} dB", after(hz));
        }
        assert!(after(203.5) < -12.0, "203.5 Hz: {:.1} dB", after(203.5));
        assert!(after(254.1) < -6.0, "254.1 Hz: {:.1} dB", after(254.1));
        // Speech band: within 0.5 dB from 500 Hz up (-3 dB at the corner).
        for hz in [500.0, 1000.0, 2000.0, 3400.0] {
            assert!(after(hz).abs() < 0.5, "{hz} Hz: {:.2} dB", after(hz));
        }
        assert!((after(300.0) + 3.0).abs() < 0.3, "corner: {:.2} dB", after(300.0));
    }

    #[test]
    fn silence_and_noise_are_not_boosted() {
        let mut l = Leveler::new(-18.0);
        let mut x = tone(-60.0, 8000);
        let before = x.clone();
        l.process(&mut x);
        assert_eq!(l.gain_db(), 0.0);
        assert_eq!(x, before);
    }

    fn noise(level_dbfs: f64, n: usize, seed: &mut u64) -> Vec<i16> {
        let a = lin(level_dbfs) * FULL * 3f64.sqrt();
        (0..n)
            .map(|_| {
                *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (a * (((*seed >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0)).round() as i16
            })
            .collect()
    }

    #[test]
    fn expander_turns_hiss_down_between_words_and_leaves_speech() {
        let mut seed = 7;
        // Hiss at -58 dBFS; "words" (a tone 30 dB above it) of 1 s with 1 s pauses.
        let mut x = vec![];
        for _ in 0..4 {
            let mut w = noise(-58.0, 8000, &mut seed);
            for (a, b) in w.iter_mut().zip(tone(-28.0, 8000)) {
                *a = a.saturating_add(b);
            }
            x.extend(w);
            x.extend(noise(-58.0, 8000, &mut seed));
        }
        let orig = x.clone();
        let mut e = Expander::new();
        e.process(&mut x);
        // A minimum follower: a few dB under the average hiss block.
        assert!((-64.0..=-57.0).contains(&e.floor_db()), "floor {:.1}", e.floor_db());
        let s = 8000 * 6; // the last word, then its pause
        // The word is untouched after its first block.
        assert!((rms_db(&x[s + 160..s + 8000]) - rms_db(&orig[s + 160..s + 8000])).abs() < 0.1);
        // Within the hold, still open; half a second in, down by the full depth.
        assert!((rms_db(&x[s + 8000..s + 8000 + 1600]) - rms_db(&orig[s + 8000..s + 8000 + 1600])).abs() < 0.5);
        let gap = rms_db(&x[s + 12000..s + 16000]) - rms_db(&orig[s + 12000..s + 16000]);
        assert!((gap + EXPANDER_DEPTH_DB).abs() < 0.5, "{gap:.1} dB");
        // No step bigger than the signal itself makes (no clicks).
        let jump = x.windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap();
        let ojump = orig.windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap();
        assert!(jump <= ojump);
    }

    #[test]
    fn expander_leaves_clean_audio_alone() {
        // A quiet talker on a clean line (no hiss): never attenuated while talking.
        let mut x = tone(-45.0, 8000 * 2);
        let orig = x.clone();
        Expander::new().process(&mut x);
        assert!((rms_db(&x[1600..]) - rms_db(&orig[1600..])).abs() < 0.1);
    }

    #[test]
    fn the_limiter_is_transparent_below_the_knee() {
        assert_eq!(limit(1000.0), 1000);
        assert_eq!(limit(-22_000.0), -22_000);
        assert!(limit(40_000.0) < 32_767 && limit(40_000.0) > 30_000);
        assert!(limit(-1e9) == -32_767 || limit(-1e9) > -32_768);
    }
}

/// The analog chain over a file: OLU_LEVEL_IN (raw s16le 8 kHz) to OLU_LEVEL_OUT, with the
/// expander unless OLU_LEVEL_NO_EXPANDER is set. For listening and measuring; run with --ignored.
#[cfg(test)]
#[test]
#[ignore]
fn analog_chain_over_a_file() {
    let (Ok(i), Ok(o)) = (std::env::var("OLU_LEVEL_IN"), std::env::var("OLU_LEVEL_OUT")) else { panic!("set OLU_LEVEL_IN and OLU_LEVEL_OUT") };
    let b = std::fs::read(i).unwrap();
    let mut x: Vec<i16> = b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let mut hp = HighPass::new(HIGHPASS_HZ);
    let mut ex = std::env::var("OLU_LEVEL_NO_EXPANDER").is_err().then(Expander::new);
    let mut lv = Leveler::new(TARGET_DBFS);
    for c in x.chunks_mut(160) {
        hp.process(c);
        if let Some(e) = ex.as_mut() {
            e.process(c);
        }
        lv.process(c);
    }
    std::fs::write(o, x.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
}
