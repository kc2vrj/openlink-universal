//! GSM 06.10 full-rate speech codec (RPE-LTP, 13 kbit/s): 160 samples (20 ms) to 33 bytes.
//!
//! Written from the fixed-point algorithm in ETSI GSM 06.10 (sections 4.2 and 4.3), whose
//! arithmetic is bit-exact by definition: every operation below is one of the standard's
//! saturating 16/32-bit primitives. The 33-byte frame is the common packing used by IAX2 and
//! RTP: a 0xD signature nibble, then every parameter most-significant bit first.

// The loops follow the standard's indexed equations; iterator forms would hide the indices.
#![allow(clippy::needless_range_loop)]

pub const FRAME_SAMPLES: usize = 160;
pub const FRAME_BYTES: usize = 33;

// ---- Fixed-point primitives (06.10 §4.1) -------------------------------------------------------

const MIN: i32 = i16::MIN as i32;
const MAX: i32 = i16::MAX as i32;

fn sat(x: i64) -> i16 {
    x.clamp(MIN as i64, MAX as i64) as i16
}

fn add(a: i16, b: i16) -> i16 {
    sat(a as i64 + b as i64)
}

fn sub(a: i16, b: i16) -> i16 {
    sat(a as i64 - b as i64)
}

/// a·b / 2^15, truncated.
fn mult(a: i16, b: i16) -> i16 {
    if a == i16::MIN && b == i16::MIN {
        i16::MAX
    } else {
        ((a as i32 * b as i32) >> 15) as i16
    }
}

/// a·b / 2^15, rounded.
fn mult_r(a: i16, b: i16) -> i16 {
    if a == i16::MIN && b == i16::MIN {
        i16::MAX
    } else {
        ((a as i32 * b as i32 + 16384) >> 15) as i16
    }
}

fn abs(a: i16) -> i16 {
    if a == i16::MIN {
        i16::MAX
    } else {
        a.abs()
    }
}

fn l_add(a: i32, b: i32) -> i32 {
    (a as i64 + b as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// Left shifts that normalise a non-zero 32-bit value (bit 30 becomes significant).
fn norm(a: i32) -> i32 {
    debug_assert!(a != 0);
    let a = if a < 0 {
        if a <= -(1 << 30) {
            return 0;
        }
        !a
    } else {
        a
    };
    a.leading_zeros() as i32 - 1
}

/// num/denum as a 15-bit fraction, 0 <= num <= denum.
fn div(num: i16, denum: i16) -> i16 {
    if num == 0 {
        return 0;
    }
    let (mut n, d) = (num as i32, denum as i32);
    let mut q = 0i32;
    for _ in 0..15 {
        q <<= 1;
        n <<= 1;
        if n >= d {
            n -= d;
            q += 1;
        }
    }
    q as i16
}

/// Arithmetic shift right by n; a negative n shifts left (16-bit result, truncated).
fn asr(a: i16, n: i32) -> i16 {
    if n >= 16 {
        if a < 0 {
            -1
        } else {
            0
        }
    } else if n <= -16 {
        0
    } else if n < 0 {
        ((a as i32) << -n) as i16
    } else {
        a >> n
    }
}

fn asl(a: i16, n: i32) -> i16 {
    if n >= 16 {
        0
    } else if n <= -16 {
        if a < 0 {
            -1
        } else {
            0
        }
    } else if n < 0 {
        asr(a, -n)
    } else {
        ((a as i32) << n) as i16
    }
}

// ---- Tables -------------------------------------------------------------------------------------

/// LAR quantiser: scale, offset, smallest and largest code (06.10 table 4.1).
const LAR_A: [i16; 8] = [20480, 20480, 20480, 20480, 13964, 15360, 8534, 9036];
const LAR_B: [i16; 8] = [0, 0, 2048, -2560, 94, -1792, -341, -1144];
const LAR_MIC: [i16; 8] = [-32, -32, -16, -16, -8, -8, -4, -4];
const LAR_MAC: [i16; 8] = [31, 31, 15, 15, 7, 7, 3, 3];
/// 1/A for decoding.
const LAR_INVA: [i16; 8] = [13107, 13107, 13107, 13107, 19223, 17476, 31454, 29708];
/// LTP gain decision levels and quantised gains (table 4.3).
const DLB: [i16; 4] = [6554, 16384, 26214, 32767];
const QLB: [i16; 4] = [3277, 11469, 21299, 32767];
/// Weighting filter impulse response (table 4.4).
const H: [i16; 11] = [-134, -374, 0, 2054, 5741, 8192, 5741, 2054, 0, -374, -134];
/// Normalised inverse mantissa, and mantissa, of the block maximum (tables 4.5, 4.6).
const NRFAC: [i16; 8] = [29128, 26215, 23832, 21846, 20165, 18725, 17476, 16384];
const FAC: [i16; 8] = [18431, 20479, 22527, 24575, 26623, 28671, 30719, 32767];
/// Bits per field, in frame order.
const LAR_BITS: [u32; 8] = [6, 6, 5, 5, 4, 4, 3, 3];

// ---- Frame parameters ---------------------------------------------------------------------------

/// One frame's coded parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Params {
    /// Log area ratios, coded (non-negative).
    pub larc: [i16; 8],
    /// Per subframe: LTP lag, LTP gain, RPE grid, block maximum, and 13 RPE pulses.
    pub nc: [i16; 4],
    pub bc: [i16; 4],
    pub mc: [i16; 4],
    pub xmaxc: [i16; 4],
    pub xmc: [[i16; 13]; 4],
}

struct BitWriter<'a> {
    out: &'a mut [u8; FRAME_BYTES],
    pos: usize,
}

impl BitWriter<'_> {
    fn put(&mut self, v: i16, bits: u32) {
        for b in (0..bits).rev() {
            if (v >> b) & 1 != 0 {
                self.out[self.pos / 8] |= 0x80 >> (self.pos % 8);
            }
            self.pos += 1;
        }
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn get(&mut self, bits: u32) -> i16 {
        let mut v = 0i16;
        for _ in 0..bits {
            v = v << 1 | ((self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1) as i16;
            self.pos += 1;
        }
        v
    }
}

impl Params {
    pub fn pack(&self) -> [u8; FRAME_BYTES] {
        let mut out = [0u8; FRAME_BYTES];
        let mut w = BitWriter { out: &mut out, pos: 0 };
        w.put(0xD, 4);
        for (v, b) in self.larc.iter().zip(LAR_BITS) {
            w.put(*v, b);
        }
        for j in 0..4 {
            w.put(self.nc[j], 7);
            w.put(self.bc[j], 2);
            w.put(self.mc[j], 2);
            w.put(self.xmaxc[j], 6);
            for x in self.xmc[j] {
                w.put(x, 3);
            }
        }
        debug_assert_eq!(w.pos, FRAME_BYTES * 8);
        out
    }

    /// None unless `data` is a 33-byte frame with the 0xD signature.
    pub fn unpack(data: &[u8]) -> Option<Params> {
        if data.len() != FRAME_BYTES || data[0] >> 4 != 0xD {
            return None;
        }
        let mut r = BitReader { data, pos: 4 };
        let mut p = Params::default();
        for (v, b) in p.larc.iter_mut().zip(LAR_BITS) {
            *v = r.get(b);
        }
        for j in 0..4 {
            p.nc[j] = r.get(7);
            p.bc[j] = r.get(2);
            p.mc[j] = r.get(2);
            p.xmaxc[j] = r.get(6);
            for x in p.xmc[j].iter_mut() {
                *x = r.get(3);
            }
        }
        Some(p)
    }
}

// ---- Shared by both directions ------------------------------------------------------------------

/// §4.2.8: coded LARs back to LAR''.
fn decode_lar(larc: &[i16; 8]) -> [i16; 8] {
    let mut out = [0; 8];
    for i in 0..8 {
        let mut t = asl(add(larc[i], LAR_MIC[i]), 10);
        t = sub(t, LAR_B[i] << 1);
        t = mult_r(LAR_INVA[i], t);
        out[i] = add(t, t);
    }
    out
}

/// §4.2.9: LAR' for one of the four interpolation segments, converted to reflection
/// coefficients r'.
fn segment_rp(prev: &[i16; 8], cur: &[i16; 8], seg: usize) -> [i16; 8] {
    let mut rp = [0i16; 8];
    for i in 0..8 {
        let lar = match seg {
            0 => add(add(prev[i] >> 2, cur[i] >> 2), prev[i] >> 1),
            1 => add(prev[i] >> 1, cur[i] >> 1),
            2 => add(add(prev[i] >> 2, cur[i] >> 2), cur[i] >> 1),
            _ => cur[i],
        };
        let m = abs(lar);
        let r = if m < 11059 {
            m << 1
        } else if m < 20070 {
            m + 11059
        } else {
            add(m >> 2, 26112)
        };
        rp[i] = if lar < 0 { -r } else { r };
    }
    rp
}

/// The sample ranges of the four interpolation segments.
const SEGMENTS: [(usize, usize); 4] = [(0, 13), (13, 27), (27, 40), (40, 160)];

/// §4.2.15 (second half): block maximum code to exponent and mantissa.
fn exp_mant(xmaxc: i16) -> (i16, i16) {
    let mut exp = if xmaxc > 15 { (xmaxc >> 3) - 1 } else { 0 };
    let mut mant = xmaxc - (exp << 3);
    if mant == 0 {
        exp = -4;
        mant = 7;
    } else {
        while mant <= 7 {
            mant = mant << 1 | 1;
            exp -= 1;
        }
        mant -= 8;
    }
    (exp, mant)
}

/// §4.2.16 and §4.2.17: RPE pulses back to a 40-sample excitation.
fn rpe_decode(xmaxc: i16, mc: i16, xmc: &[i16; 13]) -> [i16; 40] {
    let (exp, mant) = exp_mant(xmaxc);
    let fac = FAC[mant as usize];
    let shift = sub(6, exp);
    let round = asl(1, sub(shift, 1) as i32);
    let mut ep = [0i16; 40];
    for (i, &x) in xmc.iter().enumerate() {
        let t = ((x << 1) - 7) << 12;
        let t = add(mult_r(fac, t), round);
        ep[mc as usize + 3 * i] = asr(t, shift as i32);
    }
    ep
}

// ---- Encoder ------------------------------------------------------------------------------------

pub struct Encoder {
    /// Offset compensation and pre-emphasis state.
    z1: i16,
    l_z2: i32,
    mp: i16,
    /// LAR'' of the previous frame.
    larpp: [i16; 8],
    /// Short-term analysis lattice state.
    u: [i16; 8],
    /// Reconstructed short-term residual: 120 samples of history, then this frame's 160.
    dp: [i16; 280],
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Encoder {
    pub fn new() -> Encoder {
        Encoder { z1: 0, l_z2: 0, mp: 0, larpp: [0; 8], u: [0; 8], dp: [0; 280] }
    }

    /// Encode 160 samples (a shorter slice is padded with silence) to one 33-byte frame.
    pub fn encode(&mut self, pcm: &[i16]) -> [u8; FRAME_BYTES] {
        self.analyse(pcm).pack()
    }

    pub fn analyse(&mut self, pcm: &[i16]) -> Params {
        let mut s = [0i16; FRAME_SAMPLES];
        for (k, v) in s.iter_mut().enumerate() {
            *v = self.preprocess(pcm.get(k).copied().unwrap_or(0));
        }
        let mut p = Params { larc: lpc(&mut s), ..Params::default() };

        // Short-term analysis filtering, in place: s becomes the short-term residual d.
        let larpp = decode_lar(&p.larc);
        for (seg, &(a, b)) in SEGMENTS.iter().enumerate() {
            let rp = segment_rp(&self.larpp, &larpp, seg);
            for x in &mut s[a..b] {
                let mut di = *x;
                let mut sav = di;
                for i in 0..8 {
                    let ui = self.u[i];
                    self.u[i] = sav;
                    sav = add(ui, mult_r(rp[i], di));
                    di = add(di, mult_r(rp[i], ui));
                }
                *x = di;
            }
        }
        self.larpp = larpp;

        for j in 0..4 {
            let d = &s[j * 40..j * 40 + 40];
            let base = 120 + j * 40;
            let (nc, bc) = ltp_params(d, &self.dp, base);
            // Long-term analysis filtering: e = d - b·dp[k - Nc].
            let mut dpp = [0i16; 40];
            // e with 5 zero samples on either side, for the weighting filter.
            let mut e = [0i16; 50];
            for k in 0..40 {
                dpp[k] = mult_r(QLB[bc as usize], self.dp[base + k - nc as usize]);
                e[5 + k] = sub(d[k], dpp[k]);
            }
            let (mc, xmaxc, xmc) = rpe_encode(&e);
            let ep = rpe_decode(xmaxc, mc, &xmc);
            for k in 0..40 {
                self.dp[base + k] = add(ep[k], dpp[k]);
            }
            p.nc[j] = nc;
            p.bc[j] = bc;
            p.mc[j] = mc;
            p.xmaxc[j] = xmaxc;
            p.xmc[j] = xmc;
        }
        self.dp.copy_within(160..280, 0);
        p
    }

    /// §4.2.1–4.2.3: down-scaling, offset compensation and pre-emphasis of one sample.
    fn preprocess(&mut self, x: i16) -> i16 {
        let so = (x >> 3) << 2;
        let s1 = so as i32 - self.z1 as i32;
        self.z1 = so;
        let mut l_s2 = s1 << 15;
        let msp = (self.l_z2 >> 15) as i16;
        let lsp = (self.l_z2 - ((msp as i32) << 15)) as i16;
        l_s2 += mult_r(lsp, 32735) as i32;
        self.l_z2 = l_add(msp as i32 * 32735, l_s2);
        let sof = (l_add(self.l_z2, 16384) >> 15) as i16;
        let out = add(sof, mult_r(self.mp, -28180));
        self.mp = sof;
        out
    }
}

/// §4.2.4–4.2.7: LPC analysis of a pre-processed frame to coded LARs. Like the standard, it
/// leaves `s` re-scaled by the autocorrelation step: the short-term filter runs on that.
fn lpc(s: &mut [i16; FRAME_SAMPLES]) -> [i16; 8] {
    // Autocorrelation with dynamic scaling.
    let smax = s.iter().map(|&x| abs(x)).max().unwrap_or(0);
    let scal = if smax == 0 { 0 } else { 4 - norm((smax as i32) << 16) };
    if scal > 0 {
        let f = 16384 >> (scal - 1);
        for x in s.iter_mut() {
            *x = mult_r(*x, f);
        }
    }
    let mut acf = [0i64; 9];
    for (k, a) in acf.iter_mut().enumerate() {
        *a = (k..FRAME_SAMPLES).map(|i| s[i] as i64 * s[i - k] as i64).sum::<i64>() << 1;
    }
    if scal > 0 {
        for x in s.iter_mut() {
            *x = ((*x as i32) << scal) as i16;
        }
    }

    // Schur recursion to reflection coefficients.
    let mut r = [0i16; 8];
    if acf[0] != 0 {
        let sh = norm(acf[0] as i32);
        let a: Vec<i16> = acf.iter().map(|&v| (((v << sh) as i32) >> 16) as i16).collect();
        let mut p = [0i16; 9];
        let mut kk = [0i16; 9];
        p.copy_from_slice(&a);
        kk[1..8].copy_from_slice(&a[1..8]);
        for n in 1..=8 {
            let t = abs(p[1]);
            if p[0] < t {
                break;
            }
            let mut rn = div(t, p[0]);
            if p[1] > 0 {
                rn = -rn;
            }
            r[n - 1] = rn;
            if n == 8 {
                break;
            }
            p[0] = add(p[0], mult_r(p[1], rn));
            for m in 1..=8 - n {
                let pm1 = p[m + 1];
                p[m] = add(pm1, mult_r(kk[m], rn));
                kk[m] = add(kk[m], mult_r(pm1, rn));
            }
        }
    }

    // Reflection coefficients to log area ratios, then quantised.
    let mut larc = [0i16; 8];
    for i in 0..8 {
        let m = abs(r[i]);
        let l = if m < 22118 {
            m >> 1
        } else if m < 31130 {
            m - 11059
        } else {
            (m - 26112) << 2
        };
        let lar = if r[i] < 0 { -l } else { l };
        let q = add(add(mult(LAR_A[i], lar), LAR_B[i]), 256) >> 9;
        larc[i] = q.clamp(LAR_MIC[i], LAR_MAC[i]) - LAR_MIC[i];
    }
    larc
}

/// §4.2.11: LTP lag and coded gain for one subframe `d`, against `dp[base - 120 .. base]`.
fn ltp_params(d: &[i16], dp: &[i16; 280], base: usize) -> (i16, i16) {
    let dmax = d.iter().map(|&x| abs(x)).max().unwrap_or(0);
    let t = if dmax == 0 { 0 } else { norm((dmax as i32) << 16) };
    let scal = if t > 6 { 0 } else { 6 - t };
    let wt: Vec<i64> = d.iter().map(|&x| (x >> scal) as i64).collect();

    let (mut nc, mut l_max) = (40usize, 0i64);
    for lambda in 40..=120 {
        let l: i64 = (0..40).map(|k| wt[k] * dp[base + k - lambda] as i64).sum();
        if l > l_max {
            nc = lambda;
            l_max = l;
        }
    }
    let l_max = (l_max << 1) >> (6 - scal);
    let l_power: i64 = (0..40).map(|k| (dp[base + k - nc] >> 3) as i64).map(|v| v * v).sum::<i64>() << 1;

    let bc = if l_max <= 0 {
        0
    } else if l_max >= l_power {
        3
    } else {
        let sh = norm(l_power as i32);
        let r = (((l_max << sh) as i32) >> 16) as i16;
        let s = (((l_power << sh) as i32) >> 16) as i16;
        (0..3).find(|&b| r <= mult(s, DLB[b])).unwrap_or(3) as i16
    };
    (nc as i16, bc)
}

/// §4.2.13–4.2.15: weighting filter, grid selection and APCM quantisation of the LTP residual
/// `e` (40 samples with 5 zeros either side). Returns (Mc, xmaxc, xMc).
fn rpe_encode(e: &[i16; 50]) -> (i16, i16, [i16; 13]) {
    let mut x = [0i16; 40];
    for (k, xk) in x.iter_mut().enumerate() {
        let acc: i64 = 4096 + (0..11).map(|i| e[k + i] as i64 * H[i] as i64).sum::<i64>();
        *xk = sat(acc >> 13);
    }

    let mut mc = 0usize;
    let mut em = -1i64;
    for m in 0..4 {
        let l: i64 = (0..13).map(|i| (x[m + 3 * i] >> 2) as i64).map(|v| v * v).sum::<i64>() << 1;
        if l > em {
            mc = m;
            em = l;
        }
    }
    let xm: Vec<i16> = (0..13).map(|i| x[mc + 3 * i]).collect();

    let xmax = xm.iter().map(|&v| abs(v)).max().unwrap_or(0);
    let mut exp = 0i16;
    let mut t = xmax >> 9;
    let mut stop = false;
    for _ in 0..6 {
        stop |= t <= 0;
        t >>= 1;
        if !stop {
            exp += 1;
        }
    }
    let xmaxc = add(xmax >> (exp + 5), exp << 3);
    let (exp, mant) = exp_mant(xmaxc);
    let shift = 6 - exp;
    let nrfac = NRFAC[mant as usize];
    let mut xmc = [0i16; 13];
    for (c, &v) in xmc.iter_mut().zip(&xm) {
        let t = ((v as i32) << shift) as i16;
        *c = (mult(t, nrfac) >> 12) + 4;
    }
    (mc as i16, xmaxc, xmc)
}

// ---- Decoder ------------------------------------------------------------------------------------

pub struct Decoder {
    larpp: [i16; 8],
    /// Short-term synthesis lattice state.
    v: [i16; 9],
    /// Reconstructed long-term residual: 120 samples of history, then a subframe.
    drp: [i16; 160],
    /// Last valid LTP lag.
    nrp: i16,
    /// De-emphasis state.
    msr: i16,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder { larpp: [0; 8], v: [0; 9], drp: [0; 160], nrp: 40, msr: 0 }
    }

    /// Decode one 33-byte frame to 160 samples; None if it is not a GSM frame.
    pub fn decode(&mut self, frame: &[u8]) -> Option<[i16; FRAME_SAMPLES]> {
        Params::unpack(frame).map(|p| self.synthesise(&p))
    }

    pub fn synthesise(&mut self, p: &Params) -> [i16; FRAME_SAMPLES] {
        let mut wt = [0i16; FRAME_SAMPLES];
        for j in 0..4 {
            let erp = rpe_decode(p.xmaxc[j], p.mc[j], &p.xmc[j]);
            // §4.3.2: long-term synthesis.
            let nr = if (40..=120).contains(&p.nc[j]) { p.nc[j] } else { self.nrp };
            self.nrp = nr;
            let brp = QLB[p.bc[j] as usize];
            for k in 0..40 {
                let drpp = mult_r(brp, self.drp[120 + k - nr as usize]);
                self.drp[120 + k] = add(erp[k], drpp);
            }
            wt[j * 40..j * 40 + 40].copy_from_slice(&self.drp[120..160]);
            self.drp.copy_within(40..160, 0);
        }

        // §4.3.3–4.3.4: short-term synthesis.
        let larpp = decode_lar(&p.larc);
        let mut out = [0i16; FRAME_SAMPLES];
        for (seg, &(a, b)) in SEGMENTS.iter().enumerate() {
            let rrp = segment_rp(&self.larpp, &larpp, seg);
            for k in a..b {
                let mut sri = wt[k];
                for i in (0..8).rev() {
                    sri = sub(sri, mult_r(rrp[i], self.v[i]));
                    self.v[i + 1] = add(self.v[i], mult_r(rrp[i], sri));
                }
                self.v[0] = sri;
                out[k] = sri;
            }
        }
        self.larpp = larpp;

        // §4.3.5–4.3.7: de-emphasis, up-scaling, truncation.
        for x in out.iter_mut() {
            self.msr = add(*x, mult_r(self.msr, 28180));
            *x = add(self.msr, self.msr) & !7;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives() {
        assert_eq!(mult(i16::MIN, i16::MIN), i16::MAX);
        assert_eq!(mult_r(16384, 16384), 8192);
        assert_eq!(add(30000, 30000), i16::MAX);
        assert_eq!(norm(1), 30);
        assert_eq!(norm(-1), 31);
        assert_eq!(norm(1 << 30), 0);
        assert_eq!(div(1, 2), 16384);
        assert_eq!(asr(-8, -2), -32);
        assert_eq!(asl(1, -1), 0);
    }

    #[test]
    fn pack_round_trips() {
        let mut p = Params::default();
        for i in 0..8 {
            p.larc[i] = (1 << LAR_BITS[i]) - 1 - i as i16 % 2;
        }
        for j in 0..4 {
            p.nc[j] = 40 + 20 * j as i16;
            p.bc[j] = j as i16;
            p.mc[j] = 3 - j as i16;
            p.xmaxc[j] = 63 - j as i16;
            p.xmc[j] = core::array::from_fn(|i| (i % 8) as i16);
        }
        let b = p.pack();
        assert_eq!(b[0] >> 4, 0xD);
        assert_eq!(Params::unpack(&b), Some(p));
        assert_eq!(Params::unpack(&b[..32]), None);
    }

    #[test]
    fn tone_survives_a_round_trip() {
        let (mut enc, mut dec) = (Encoder::new(), Decoder::new());
        let pcm: Vec<i16> = (0..8000).map(|n| ((n as f64 * 2.0 * std::f64::consts::PI * 1000.0 / 8000.0).sin() * 8000.0) as i16).collect();
        let mut out = vec![];
        for f in pcm.chunks(FRAME_SAMPLES) {
            out.extend(dec.decode(&enc.encode(f)).unwrap());
        }
        // After the codec settles, the decoded 1 kHz tone matches the input's level and phase
        // within GSM's ~10 dB SNR. Compare energy correlation over the last half second.
        let (a, b) = (&pcm[4000..], &out[4000..]);
        let dot: f64 = a.iter().zip(b).map(|(&x, &y)| x as f64 * y as f64).sum();
        let ea: f64 = a.iter().map(|&x| (x as f64).powi(2)).sum();
        let eb: f64 = b.iter().map(|&x| (x as f64).powi(2)).sum();
        let corr = dot / (ea * eb).sqrt();
        assert!(corr > 0.9, "correlation {corr}");
        assert!((0.5..2.0).contains(&(eb / ea)), "energy ratio {}", eb / ea);
    }
}
