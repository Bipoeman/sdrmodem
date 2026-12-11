//! PSK demodulator / modulator on complex baseband (BPSK, differential QPSK).
//!
//! RX: NCO derotation → RRC matched filter → RMS normalisation → Gardner timing recovery
//! (cubic interpolation) → per-symbol FLL (M-th power of the symbol-to-symbol phase change)
//! + Costas loop (coherent BPSK) → soft bits.
//!
//! Optional coarse carrier acquisition ([`PskDemod::set_acquisition`]): while not locked, every
//! ~64 symbols the M-th power of the input (which strips the modulation) is FFT'd; a clear spectral
//! line at M × offset anywhere in the search window sets the NCO directly, and the FLL / Costas
//! loop take over from there. This lets a burst lock within its preamble even when the carrier is
//! kHz away from the nominal frequency (cheap crystals, residual Doppler).
//!
//! - Coherent BPSK: soft bit = in-phase component. The 180° ambiguity is harmless for AX.25
//!   (NRZI and the self-synchronising G3RUH descrambler absorb it).
//! - Differential QPSK, V.26 alternative B (Dire Wolf's 2400 bit/s mode): each dibit (first bit
//!   most significant) adds Gray(00→0°, 01→90°, 11→180°, 10→270°) + 45° of phase.

use std::sync::Arc;

use dsp::design::{root_raised_cosine, Window};
use dsp::fir::Fir;
use dsp::C32;
use rustfft::{Fft, FftPlanner};

use crate::{ScopeBuf, SoftBit};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PskParams {
    /// Symbol rate.
    pub symbol_rate: f64,
    /// 2 = BPSK, 4 = QPSK.
    pub order: u8,
    /// Differential detection (required for QPSK; optional for BPSK).
    pub differential: bool,
    /// Extra phase per symbol in the differential mapping (V.26B: 45°).
    pub diff_offset: f64,
    pub rrc_beta: f64,
}

impl PskParams {
    /// Dire Wolf / V.26B QPSK: 2400 bit/s = 1200 symbols/s.
    pub const V26B: Self = Self {
        symbol_rate: 1200.0,
        order: 4,
        differential: true,
        diff_offset: std::f64::consts::FRAC_PI_4,
        rrc_beta: 1.0,
    };

    pub fn bpsk(baud: f64) -> Self {
        Self {
            symbol_rate: baud,
            order: 2,
            differential: false,
            diff_offset: 0.0,
            rrc_beta: 0.35,
        }
    }

    /// Timing-loop gain suited to the mode (BPSK bursts from satellites need faster tracking).
    pub fn default_timing_gain(&self) -> f64 {
        if self.order == 2 {
            0.05
        } else {
            0.02
        }
    }
}

pub struct PskDemod {
    p: PskParams,
    sps: f64,
    // Carrier NCO (radians, radians/sample).
    phase: f64,
    freq: f64,
    mf: Fir<C32>,
    power: f32,
    // Timing recovery.
    buf: [C32; 4],
    n: u64,
    next_strobe: f64,
    waiting_mid: bool,
    mid: C32,
    prev_sym: C32,
    // Loop gains.
    fll_gain: f64,
    costas_a: f64,
    costas_b: f64,
    timing_gain: f64,
    lock: f32,
    /// Noise-floor estimate of the matched-filter power (signal presence / squelch).
    floor: f32,
    /// Largest carrier offset the loops may pull to (rad/sample).
    max_freq: f64,
    acq: Option<Acquisition>,
    scope: ScopeBuf,
}

/// Peak-to-mean ratio of the M-th power spectrum line required to accept an estimate.
/// Noise alone peaks at ≈ ln(bins) ≈ 6–7; 15 keeps false triggers to roughly one per hour.
const ACQ_THRESHOLD: f32 = 15.0;

/// FFT-based coarse carrier acquisition on the M-th power of the input.
struct Acquisition {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<C32>,
    scratch: Vec<C32>,
    /// Search half-width in FFT bins of the M-th power spectrum.
    max_bin: usize,
}

impl PskDemod {
    pub fn new(fs: f64, p: PskParams) -> Self {
        let sps = fs / p.symbol_rate;
        let taps = root_raised_cosine(sps, p.rrc_beta, 8.0);
        // Loop bandwidths relative to the symbol rate.
        let bw = 0.02; // Costas noise bandwidth × T
        let zeta = 0.707;
        let theta = bw / (zeta + 0.25 / zeta);
        let d = 1.0 + 2.0 * zeta * theta + theta * theta;
        let _ = Window::Hamming;
        Self {
            p,
            sps,
            phase: 0.0,
            freq: 0.0,
            mf: Fir::new(&taps),
            power: 1e-6,
            buf: [C32::default(); 4],
            n: 0,
            next_strobe: sps,
            waiting_mid: true,
            mid: C32::default(),
            prev_sym: C32::default(),
            fll_gain: 0.05,
            costas_a: 4.0 * zeta * theta / d,
            costas_b: 4.0 * theta * theta / d,
            timing_gain: p.default_timing_gain(),
            lock: 0.0,
            floor: f32::MAX,
            max_freq: std::f64::consts::TAU * 0.3 * p.symbol_rate / fs,
            acq: None,
            scope: ScopeBuf::default(),
        }
    }

    pub fn sample_rate(&self) -> f64 {
        self.sps * self.p.symbol_rate
    }

    /// Override loop gains (tuning aid): FLL gain, timing gain.
    pub fn set_gains(&mut self, fll: f64, timing: f64) {
        self.fll_gain = fll;
        self.timing_gain = timing;
    }

    /// Limit the carrier search/track range to ±`hz`.
    pub fn set_max_offset(&mut self, hz: f64) {
        self.max_freq = std::f64::consts::TAU * hz / self.sample_rate();
    }

    /// Enable or disable coarse FFT carrier acquisition over the whole ±max-offset window
    /// (see [`Self::set_max_offset`]; call that first). For order M the unambiguous range is
    /// limited to ±0.45·fs/M.
    pub fn set_acquisition(&mut self, on: bool) {
        if !on {
            self.acq = None;
            return;
        }
        let fs = self.sample_rate();
        let m = self.p.order as f64;
        // ~64 symbols per estimate: enough line SNR at low Eb/N0, short enough for a preamble.
        let n = ((64.0 * self.sps) as usize)
            .next_power_of_two()
            .clamp(256, 8192);
        let search_hz = (self.max_freq * fs / std::f64::consts::TAU).min(0.45 * fs / m);
        let max_bin = ((m * search_hz * n as f64 / fs) as usize).min(n / 2 - 2);
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![C32::default(); fft.get_inplace_scratch_len()];
        let window = (0..n)
            .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32)
            .collect();
        self.acq = Some(Acquisition {
            fft,
            window,
            buf: Vec::with_capacity(n),
            scratch,
            max_bin,
        });
    }

    /// Shift the tracked carrier by `hz` (e.g. after the channel itself was retuned by -`hz`,
    /// so that the total correction stays the same).
    pub fn shift_freq(&mut self, hz: f64) {
        self.freq += std::f64::consts::TAU * hz / self.sample_rate();
    }

    /// Run one acquisition over the buffered M-th power block.
    fn acquire(&mut self) {
        let Some(a) = self.acq.as_mut() else { return };
        let n = a.buf.len();
        // Only while searching: never disturb a locked carrier mid-frame.
        if self.lock >= 0.5 {
            a.buf.clear();
            return;
        }
        for (x, w) in a.buf.iter_mut().zip(&a.window) {
            *x *= *w;
        }
        a.fft.process_with_scratch(&mut a.buf, &mut a.scratch);
        let pw = |k: isize| a.buf[k.rem_euclid(n as isize) as usize].norm_sqr();
        let mb = a.max_bin as isize;
        let (mut best, mut best_p, mut sum) = (0isize, 0f32, 0f32);
        for k in -mb..=mb {
            let p = pw(k);
            sum += p;
            if p > best_p {
                best_p = p;
                best = k;
            }
        }
        let mean = sum / (2 * mb + 1) as f32;
        if best_p > ACQ_THRESHOLD * mean && mean > 0.0 {
            // Parabolic interpolation on log power (Hann window).
            let (l, c, r) = (
                pw(best - 1).max(1e-30).ln(),
                best_p.ln(),
                pw(best + 1).max(1e-30).ln(),
            );
            let den = l - 2.0 * c + r;
            let delta = if den.abs() > 1e-12 {
                (0.5 * (l - r) / den).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            let m = self.p.order as f64;
            // Line at M·f (cycles/sample) → carrier in rad/sample.
            let f = std::f64::consts::TAU * (best as f64 + delta as f64) / n as f64 / m;
            let bin = std::f64::consts::TAU / n as f64 / m;
            if (f - self.freq).abs() > bin {
                self.freq = f.clamp(-self.max_freq, self.max_freq);
            }
        }
        a.buf.clear();
    }

    /// True while a signal is present above the noise floor.
    fn present(&self) -> bool {
        self.power > 4.0 * self.floor
    }

    /// Costas loop noise bandwidth × symbol period (default 0.02).
    pub fn set_costas_bw(&mut self, bw: f64) {
        let zeta = 0.707;
        let theta = bw / (zeta + 0.25 / zeta);
        let d = 1.0 + 2.0 * zeta * theta + theta * theta;
        self.costas_a = 4.0 * zeta * theta / d;
        self.costas_b = 4.0 * theta * theta / d;
    }

    /// Carrier offset currently tracked, Hz.
    pub fn freq_offset(&self) -> f64 {
        self.freq * self.sample_rate() / std::f64::consts::TAU
    }

    pub fn dcd(&self) -> bool {
        self.lock > 0.6
    }

    pub fn set_scope(&mut self, on: bool) {
        self.scope.set(on);
    }

    pub fn drain_scope(&mut self, out: &mut Vec<[f32; 2]>) {
        self.scope.drain(out);
    }

    /// Cubic (4-point Lagrange) interpolation at fractional sample index `t` (absolute).
    fn interp(&self, t: f64) -> C32 {
        // buf holds samples n-3 .. n (buf[3] = newest, index self.n - 1).
        let newest = self.n as f64 - 1.0;
        let base = newest - 3.0; // index of buf[0]
        let mu = (t - (base + 1.0)) as f32; // 0..1 between buf[1] and buf[2]
        let [y0, y1, y2, y3] = self.buf;
        let c0 = y1;
        let c1 = (y2 - y0) * 0.5;
        let c2 = y0 - y1 * 2.5 + y2 * 2.0 - y3 * 0.5;
        let c3 = (y3 - y0) * 0.5 + (y1 - y2) * 1.5;
        ((c3 * mu + c2) * mu + c1) * mu + c0
    }

    fn symbol(&mut self, y: C32, out: &mut Vec<SoftBit>) {
        let y = y / self.power.sqrt().max(1e-9);
        // Gardner timing error (normalised).
        let e = ((y - self.prev_sym) * self.mid.conj() / self.power.sqrt().max(1e-9)).re as f64;
        self.next_strobe += self.sps - self.timing_gain * self.sps * e.clamp(-1.0, 1.0);
        let m = self.p.order as i32;
        // Loops only adapt while a signal is present; the FLL only while not yet locked.
        let present = self.present();
        let acquiring = present && self.lock < 0.5;

        // FLL on the M-th power of the phase change between symbols.
        let d = y * self.prev_sym.conj();
        if acquiring && d.norm_sqr() > 1e-6 {
            let dm = d.powi(m) * C32::from_polar(1.0, -(m as f32) * self.p.diff_offset as f32);
            let ferr = (dm.arg() as f64) / m as f64; // radians per symbol
            self.freq += self.fll_gain * ferr / self.sps * 0.1;
        }

        if self.p.differential {
            let z = d * C32::from_polar(1.0, -(self.p.diff_offset as f32));
            if m == 2 {
                // 0° → 0, 180° → 1.
                out.push(-z.re);
                self.scope
                    .push(z.re.clamp(-2.0, 2.0) / 2.0, z.im.clamp(-2.0, 2.0) / 2.0);
            } else {
                // Rotate so the four points sit in the quadrants: 00 (+,+), 01 (-,+), 11 (-,-), 10 (+,-).
                let q = z * C32::from_polar(1.0, std::f32::consts::FRAC_PI_4);
                out.push(-q.im); // first (most significant) bit
                out.push(-q.re);
                self.scope
                    .push(q.re.clamp(-2.0, 2.0) / 2.0, q.im.clamp(-2.0, 2.0) / 2.0);
            }
            let quality = if m == 2 {
                (z.re.abs() - z.im.abs()) / z.norm().max(1e-6)
            } else {
                1.0 - 2.0 * ((q_err(z)) as f32)
            };
            self.lock += 0.05 * (quality - self.lock);
        } else {
            // Coherent BPSK with a Costas loop.
            if present {
                let err = (y.re * y.im) as f64 / (y.norm_sqr() as f64).max(1e-9);
                self.phase += self.costas_a * err;
                self.freq += self.costas_b * err / self.sps;
            }
            out.push(y.re);
            self.scope
                .push(y.re.clamp(-2.0, 2.0) / 2.0, y.im.clamp(-2.0, 2.0) / 2.0);
            let quality = (y.re.abs() - y.im.abs()) / y.norm().max(1e-6);
            self.lock += 0.05 * (quality - self.lock);
        }
        self.freq = self.freq.clamp(-self.max_freq, self.max_freq);
        if !present {
            self.lock *= 0.9;
        }
        self.prev_sym = y;
    }

    /// Feed complex baseband samples (carrier near 0 Hz).
    pub fn process(&mut self, input: &[C32], out: &mut Vec<SoftBit>) {
        let m = self.p.order as i32;
        for &x in input {
            if let Some(a) = self.acq.as_mut() {
                a.buf.push(x.powi(m));
                if a.buf.len() == a.window.len() {
                    self.acquire();
                }
            }
            let rot = C32::from_polar(1.0, -self.phase as f32);
            self.phase += self.freq;
            if self.phase > std::f64::consts::PI {
                self.phase -= std::f64::consts::TAU;
            } else if self.phase < -std::f64::consts::PI {
                self.phase += std::f64::consts::TAU;
            }
            let y = self.mf.filter(x * rot);
            self.power += 0.002 * (y.norm_sqr() - self.power);
            // Noise floor: fast down, very slow up.
            self.floor = if self.power < self.floor {
                self.power
            } else {
                self.floor * 1.000_02
            };
            self.buf = [self.buf[1], self.buf[2], self.buf[3], y];
            self.n += 1;
            let newest = self.n as f64 - 1.0;
            loop {
                // Interpolation needs one sample beyond the target position.
                if self.waiting_mid {
                    let t = self.next_strobe - self.sps / 2.0;
                    if t > newest - 1.0 {
                        break;
                    }
                    self.mid = self.interp(t.max(newest - 2.0)) / self.power.sqrt().max(1e-9);
                    self.waiting_mid = false;
                } else {
                    let t = self.next_strobe;
                    if t > newest - 1.0 {
                        break;
                    }
                    let s = self.interp(t.max(newest - 2.0));
                    self.waiting_mid = true;
                    self.symbol(s, out);
                }
            }
        }
    }
}

/// Distance of a differential QPSK point from the nearest ideal phase, 0 (on) .. 0.5 (between).
fn q_err(z: C32) -> f64 {
    let a = (z.arg() as f64).rem_euclid(std::f64::consts::FRAC_PI_2) / std::f64::consts::FRAC_PI_2;
    (a - 0.5).abs().mul_add(-1.0, 0.5).abs()
}

/// PSK modulator: line bits → complex baseband (RRC-shaped symbols) at `fs`.
pub struct PskMod {
    p: PskParams,
    fs: f64,
    shaper: Fir<C32>,
    phase: f64,
    clock: f64,
    pending: Option<u8>,
}

impl PskMod {
    pub fn new(fs: f64, p: PskParams) -> Self {
        let sps = fs / p.symbol_rate;
        let mut taps = root_raised_cosine(sps, p.rrc_beta, 8.0);
        // Unit symbol amplitude after shaping.
        let peak = taps.iter().fold(0f32, |m, &t| m.max(t));
        taps.iter_mut().for_each(|t| *t /= peak);
        Self {
            p,
            fs,
            shaper: Fir::new(&taps),
            phase: 0.0,
            clock: 0.0,
            pending: None,
        }
    }

    fn emit(&mut self, sym: C32, out: &mut Vec<C32>) {
        let sps = self.fs / self.p.symbol_rate;
        self.clock += sps;
        let mut first = true;
        while self.clock >= 1.0 {
            let x = if first { sym } else { C32::default() };
            first = false;
            out.push(self.shaper.filter(x));
            self.clock -= 1.0;
        }
    }

    pub fn modulate(&mut self, bits: &[u8], out: &mut Vec<C32>) {
        for &b in bits {
            let b = b & 1;
            match (self.p.order, self.p.differential) {
                (2, false) => {
                    let s = if b == 1 { 1.0 } else { -1.0 };
                    self.emit(C32::new(s, 0.0), out);
                }
                (2, true) => {
                    if b == 1 {
                        self.phase += std::f64::consts::PI;
                    }
                    self.phase += self.p.diff_offset;
                    self.emit(C32::from_polar(1.0, self.phase as f32), out);
                }
                _ => match self.pending.take() {
                    None => self.pending = Some(b),
                    Some(hi) => {
                        let dibit = (hi << 1) | b;
                        let quad = [0, 1, 3, 2][dibit as usize] as f64;
                        self.phase += quad * std::f64::consts::FRAC_PI_2 + self.p.diff_offset;
                        self.emit(C32::from_polar(1.0, self.phase as f32), out);
                    }
                },
            }
        }
    }

    /// Flush the shaping filter.
    pub fn flush(&mut self, out: &mut Vec<C32>) {
        let n = (self.fs / self.p.symbol_rate * 8.0) as usize;
        for _ in 0..n {
            out.push(self.shaper.filter(C32::default()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng_bits(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s & 1) as u8
            })
            .collect()
    }

    /// Modulate random bits with a carrier/clock offset and check the bit error count after
    /// convergence (accounting for the expected delay / polarity).
    fn ber(p: PskParams, fs: f64, freq_off: f64, coherent_ambiguity: bool) -> f64 {
        ber_opts(p, fs, freq_off, coherent_ambiguity, None, 3000)
    }

    /// `acq`: enable acquisition with this search range (Hz); `from`: first bit scored.
    fn ber_opts(
        p: PskParams,
        fs: f64,
        freq_off: f64,
        coherent_ambiguity: bool,
        acq: Option<f64>,
        from: usize,
    ) -> f64 {
        let bits = rng_bits(6000, 0x1234_5678);
        let mut iq = Vec::new();
        let mut m = PskMod::new(fs * 1.0001, p); // 100 ppm clock error
        m.modulate(&bits, &mut iq);
        m.flush(&mut iq);
        let w = std::f64::consts::TAU * freq_off / fs;
        let iq: Vec<C32> = iq
            .iter()
            .enumerate()
            .map(|(n, x)| *x * C32::from_polar(1.0, (w * n as f64) as f32))
            .collect();
        let mut d = PskDemod::new(fs, p);
        if let Some(hz) = acq {
            d.set_max_offset(hz);
            d.set_acquisition(true);
        }
        let mut soft = Vec::new();
        d.process(&iq, &mut soft);
        let hard: Vec<u8> = soft.iter().map(|&s| (s > 0.0) as u8).collect();
        // Search delay (and polarity for coherent BPSK) over the second half.
        let mut best = f64::MAX;
        for lag in 0..40usize {
            for inv in [0u8, 1] {
                if inv == 1 && !coherent_ambiguity {
                    continue;
                }
                let n = hard.len().min(bits.len() + lag);
                if n < from + lag {
                    continue;
                }
                let errs = (from..n - lag)
                    .filter(|&i| hard[i + lag] ^ inv != bits[i])
                    .count();
                best = best.min(errs as f64 / (n - lag - from) as f64);
            }
        }
        best
    }

    #[test]
    fn bpsk_coherent_locks() {
        let b = ber(PskParams::bpsk(1200.0), 9600.0, 60.0, true);
        assert!(b < 1e-3, "BER {b}");
    }

    #[test]
    fn dqpsk_v26b_locks() {
        let b = ber(PskParams::V26B, 9600.0, 40.0, false);
        assert!(b < 1e-3, "BER {b}");
    }

    #[test]
    fn bpsk_acquires_large_offset_quickly() {
        for off in [-1800.0, -700.0, 400.0, 1500.0] {
            // Scored from bit 300 (0.25 s at 1200 Bd): lock must happen inside a preamble.
            let b = ber_opts(
                PskParams::bpsk(1200.0),
                9600.0,
                off,
                true,
                Some(2000.0),
                300,
            );
            assert!(b < 1e-3, "offset {off}: BER {b}");
            // Without acquisition the loops cannot pull this far.
            if off.abs() > 1000.0 {
                let b = ber_opts(PskParams::bpsk(1200.0), 9600.0, off, true, None, 300);
                assert!(
                    b > 0.05,
                    "offset {off} decoded without acquisition: BER {b}"
                );
            }
        }
    }

    #[test]
    fn acquisition_rarely_triggers_on_noise() {
        use rand::{Rng, SeedableRng};
        let fs = 9600.0;
        let mut d = PskDemod::new(fs, PskParams::bpsk(1200.0));
        d.set_max_offset(2000.0);
        d.set_acquisition(true);
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let mut soft = Vec::new();
        let mut jumps = 0;
        let mut last = d.freq_offset();
        // 10 minutes of complex Gaussian noise, in 0.1 s chunks.
        for _ in 0..6000 {
            let chunk: Vec<C32> = (0..960)
                .map(|_| {
                    let (u1, u2): (f32, f32) = (rng.gen::<f32>().max(1e-12), rng.gen());
                    let r = (-2.0 * u1.ln()).sqrt();
                    C32::from_polar(r, std::f32::consts::TAU * u2)
                })
                .collect();
            soft.clear();
            d.process(&chunk, &mut soft);
            let f = d.freq_offset();
            if (f - last).abs() > 100.0 {
                jumps += 1;
            }
            last = f;
        }
        assert!(
            jumps <= 3,
            "{jumps} false acquisitions in 10 minutes of noise"
        );
    }
}
