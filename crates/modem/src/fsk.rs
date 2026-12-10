//! 2-FSK / GFSK / G3RUH baseband demodulator working on FM-discriminator output.
//!
//! discriminator → polyphase-interpolating low-pass (upsampled so the DPLL has ≥ 16 samples
//! per bit) → carrier-offset / level normalisation (peak/valley AGC midpoint) → DPLL symbol
//! timing → soft bits. Positive frequency deviation = 1; `invert` swaps the sense.
//!
//! [`FskTuning::g3ruh`] follows Dire Wolf's 9600-baud demodulator constants (WB2OSZ);
//! [`FskTuning::burst`] tracks fast for bursty packet radios (SX127x) with noise in between.

use dsp::design::{lowpass, Window};
use dsp::fir::Fir;
use dsp::resample::Interpolator;

use crate::pll::SymbolPll;
use crate::{AudioDemodulator, AudioModulator, ScopeBuf, SoftBit};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FskParams {
    pub bitrate: f64,
    /// Peak frequency deviation in Hz.
    pub deviation: f64,
    pub invert: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FskTuning {
    /// Low-pass cutoff × bit rate.
    pub lpf_baud: f64,
    /// Low-pass length in bits.
    pub lpf_len_bits: f64,
    pub window: Window,
    /// AGC attack / decay per *bit* (converted to per-sample internally).
    pub attack_per_bit: f64,
    pub decay_per_bit: f64,
    pub pll_locked_inertia: f32,
    pub pll_searching_inertia: f32,
}

impl FskTuning {
    /// Continuous-carrier / FM-radio packet (G3RUH 4800–19200, GMSK satellites).
    pub fn g3ruh() -> Self {
        // Dire Wolf: attack 0.080 and decay 0.00012 per sample at ~19 samples/bit.
        Self {
            lpf_baud: 1.0,
            lpf_len_bits: 1.0,
            window: Window::Cosine,
            attack_per_bit: 0.080 * 19.0,
            decay_per_bit: 0.00012 * 19.0,
            pll_locked_inertia: 0.89,
            pll_searching_inertia: 0.67,
        }
    }

    /// Satellites / bursty GMSK: G3RUH filtering and loop, but a ~50-bit threshold decay so a
    /// burst after noise is acquired within its preamble.
    pub fn satellite() -> Self {
        Self {
            decay_per_bit: 1.0 / 50.0,
            ..Self::g3ruh()
        }
    }

    /// Bursty transmitters with noise between packets (SX127x and similar).
    pub fn burst() -> Self {
        Self {
            lpf_baud: 0.75,
            lpf_len_bits: 2.0,
            window: Window::Hamming,
            attack_per_bit: 2.0,
            decay_per_bit: 1.0 / 16.0,
            pll_locked_inertia: 0.74,
            pll_searching_inertia: 0.5,
        }
    }
}

pub struct FskDemod {
    fs: f64,
    interp: Interpolator<f32>,
    up_buf: Vec<f32>,
    peak: f32,
    valley: f32,
    attack: f32,
    decay: f32,
    pll: SymbolPll,
    sign: f32,
    scope: ScopeBuf,
}

impl FskDemod {
    pub fn new(fs: f64, p: FskParams) -> Self {
        Self::with_tuning(fs, p, FskTuning::burst())
    }

    pub fn with_tuning(fs: f64, p: FskParams, t: FskTuning) -> Self {
        let sps = fs / p.bitrate;
        let up = ((16.0 / sps).ceil() as usize).clamp(1, 8);
        let fs_up = fs * up as f64;
        let sps_up = fs_up / p.bitrate;
        let len = ((t.lpf_len_bits * sps_up).round() as usize).max(3) | 1;
        let taps = lowpass(
            len,
            (t.lpf_baud * p.bitrate / fs_up).min(0.45 / up as f64),
            t.window,
        );
        let per_sample = |per_bit: f64| (per_bit / sps_up).min(1.0) as f32;
        let mut pll = SymbolPll::new(fs_up, p.bitrate);
        pll.set_inertia(t.pll_locked_inertia, t.pll_searching_inertia);
        Self {
            fs,
            interp: Interpolator::new(&taps, up),
            up_buf: Vec::new(),
            peak: 0.0,
            valley: 0.0,
            attack: per_sample(t.attack_per_bit),
            decay: per_sample(t.decay_per_bit),
            pll,
            sign: if p.invert { -1.0 } else { 1.0 },
            scope: ScopeBuf::default(),
        }
    }
}

impl AudioDemodulator for FskDemod {
    fn sample_rate(&self) -> f64 {
        self.fs
    }

    fn dcd(&self) -> bool {
        self.pll.locked()
    }

    fn set_scope(&mut self, on: bool) {
        self.scope.set(on);
    }

    fn drain_scope(&mut self, out: &mut Vec<[f32; 2]>) {
        self.scope.drain(out);
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<SoftBit>) {
        let mut up = std::mem::take(&mut self.up_buf);
        up.clear();
        self.interp.process(input, &mut up);
        for &y in &up {
            let a = if y > self.peak {
                self.attack
            } else {
                self.decay
            };
            self.peak += a * (y - self.peak);
            let a = if y < self.valley {
                self.attack
            } else {
                self.decay
            };
            self.valley += a * (y - self.valley);
            let d = self.sign * (y - 0.5 * (self.peak + self.valley));
            if self.scope.on {
                let half = 0.5 * (self.peak - self.valley).max(1e-9);
                self.scope.push(self.pll.eye_position(), d / half);
            }
            if let Some(v) = self.pll.step(d) {
                out.push(v);
            }
        }
        self.up_buf = up;
    }
}

/// FSK modulator producing the *instantaneous frequency* (Hz) per sample, optionally
/// Gaussian-shaped. Feed it to an FM modulator (phase accumulator) to get IQ.
pub struct FskMod {
    fs: f64,
    p: FskParams,
    shaper: Option<Fir<f32>>,
    clock: f64,
}

impl FskMod {
    /// `bt` = Gaussian bandwidth-time product (e.g. 0.5); `None` for plain FSK.
    pub fn new(fs: f64, p: FskParams, bt: Option<f64>) -> Self {
        let shaper = bt.map(|bt| {
            let sps = fs / p.bitrate;
            let len = ((4.0 * sps).round() as usize) | 1;
            let sigma = (2f64.ln()).sqrt() / (std::f64::consts::TAU * bt) * sps;
            let mid = (len - 1) as f64 / 2.0;
            let g: Vec<f64> = (0..len)
                .map(|n| (-((n as f64 - mid).powi(2)) / (2.0 * sigma * sigma)).exp())
                .collect();
            let s: f64 = g.iter().sum();
            Fir::new(&g.iter().map(|v| (v / s) as f32).collect::<Vec<_>>())
        });
        Self {
            fs,
            p,
            shaper,
            clock: 0.0,
        }
    }
}

impl AudioModulator for FskMod {
    fn modulate(&mut self, bits: &[u8], out: &mut Vec<f32>) {
        let sps = self.fs / self.p.bitrate;
        let s = if self.p.invert { -1.0 } else { 1.0 };
        for &b in bits {
            let level = if b & 1 == 1 { s } else { -s };
            self.clock += sps;
            while self.clock >= 1.0 {
                let v = match &mut self.shaper {
                    Some(f) => f.filter(level),
                    None => level,
                };
                out.push(v * self.p.deviation as f32);
                self.clock -= 1.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsp::fm::FmDiscriminator;
    use dsp::C32;
    use framing::sx127x::{encode, Sx127xDeframer, Sx127xFormat};
    use rand::{Rng, SeedableRng};

    /// Packets → (G)FSK → FM IQ with carrier offset and noise → discriminator → demod → deframer.
    fn loopback(bitrate: f64, dev: f64, offset: f64, snr_db: f64, bt: Option<f64>) -> usize {
        loopback_ext(bitrate, dev, offset, snr_db, bt, false)
    }

    /// `bursty`: carrier only during packets, pure noise in between (real SX127x traffic).
    fn loopback_ext(
        bitrate: f64,
        dev: f64,
        offset: f64,
        snr_db: f64,
        bt: Option<f64>,
        bursty: bool,
    ) -> usize {
        let fs = bitrate * 10.0;
        let p = FskParams {
            bitrate,
            deviation: dev,
            invert: false,
        };
        let fmt = Sx127xFormat::default();
        let mut bits = vec![0u8; 200];
        let mut on = vec![false; 200];
        for i in 0..10 {
            let pkt = encode(&fmt, format!("packet {i} from an SX1278").as_bytes(), 4);
            on.extend(std::iter::repeat_n(true, pkt.len() + 8));
            bits.extend(pkt);
            bits.extend(std::iter::repeat_n(0u8, 40));
            on.extend(std::iter::repeat_n(false, 32));
        }
        let sps = fs / bitrate;
        let mut freq = Vec::new();
        FskMod::new(fs, p, bt).modulate(&bits, &mut freq);
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let n_amp = 10f64.powf(-snr_db / 20.0) as f32 / 2f32.sqrt();
        let mut phase = 0.0f64;
        let iq: Vec<C32> = freq
            .iter()
            .enumerate()
            .map(|(n, &f)| {
                phase += std::f64::consts::TAU * (f as f64 + offset) / fs;
                let amp = if !bursty || on.get((n as f64 / sps) as usize).copied().unwrap_or(false)
                {
                    1.0
                } else {
                    0.0
                };
                let g = |r: &mut rand::rngs::StdRng| {
                    let u1: f32 = r.gen_range(1e-9..1.0);
                    let u2: f32 = r.gen();
                    (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
                };
                C32::new(
                    amp * phase.cos() as f32 + n_amp * g(&mut rng),
                    amp * phase.sin() as f32 + n_amp * g(&mut rng),
                )
            })
            .collect();
        let mut audio = Vec::new();
        FmDiscriminator::new((dev + offset.abs()) / fs).process(&iq, &mut audio);
        let mut d = FskDemod::new(fs, p);
        let mut soft = Vec::new();
        d.process(&audio, &mut soft);
        let hard: Vec<u8> = soft.iter().map(|&b| crate::hard(b)).collect();
        let mut frames = Vec::new();
        Sx127xDeframer::new(fmt).push(&hard, &mut frames);
        frames.len()
    }

    #[test]
    fn fsk_4k8_clean() {
        assert_eq!(loopback(4_800.0, 5_000.0, 0.0, 40.0, None), 10);
    }

    #[test]
    fn gfsk_9k6_with_carrier_offset() {
        // 8 kHz offset ≈ 20 ppm at 433 MHz.
        assert_eq!(loopback(9_600.0, 4_800.0, 8_000.0, 30.0, Some(0.5)), 10);
    }

    #[test]
    fn bursts_with_noise_between() {
        // Squelch-less noise between packets, 4-byte preamble, 6 kHz offset.
        let got = loopback_ext(9_600.0, 4_800.0, 6_000.0, 20.0, Some(0.5), true);
        assert!(got >= 9, "decoded {got}/10");
    }

    #[test]
    fn fsk_50k_noisy() {
        assert!(loopback(50_000.0, 25_000.0, -5_000.0, 15.0, Some(1.0)) >= 9);
    }
}
