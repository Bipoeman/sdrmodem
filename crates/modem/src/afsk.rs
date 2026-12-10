//! AFSK (Bell 202 / V.23 / HF 300 baud) demodulator and modulator.
//!
//! Demodulator structure (after Dire Wolf's "profile A"):
//! band-pass prefilter → mix with mark and space local oscillators → RRC low-pass each →
//! envelope → per-tone peak/valley AGC → difference → DPLL symbol timing → soft bit.
//! The separate AGC on each tone compensates for de-emphasis / pre-emphasis "twist".

use dsp::agc::PeakValleyAgc;
use dsp::design::{bandpass, lowpass, root_raised_cosine, Window};
use dsp::fir::Fir;
use dsp::nco::Nco;
use dsp::C32;

use crate::pll::SymbolPll;
use crate::{AudioDemodulator, AudioModulator, ScopeBuf, SoftBit};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AfskParams {
    pub mark_hz: f64,
    pub space_hz: f64,
    pub baud: f64,
}

impl AfskParams {
    /// Bell 202, used by 1200 baud APRS / packet.
    pub const BELL202: Self = Self {
        mark_hz: 1200.0,
        space_hz: 2200.0,
        baud: 1200.0,
    };
}

/// Tunable demodulator constants. Defaults are tuned on the WA8LMF TNC test tracks
/// (track 1: 1001 frames, track 2: 975, track 4: 99; Dire Wolf 1.7 `atest` E+: 1005 / 982 / 101).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AfskTuning {
    /// Prefilter extends this many × baud beyond the tones (0 disables the prefilter).
    pub prefilter_baud: f64,
    /// Prefilter length in symbols.
    pub prefilter_len_sym: f64,
    /// Low-pass after mixing: RRC roll-off if > 0 (length `lpf_len_sym`), else windowed sinc.
    pub rrc_beta: f64,
    /// Windowed-sinc low-pass cutoff after mixing, × baud (when `rrc_beta` is 0).
    pub lpf_baud: f64,
    /// Low-pass length in symbols.
    pub lpf_len_sym: f64,
    /// AGC attack/decay, per sample at 44.1 kHz (scaled to the actual rate).
    pub agc_attack: f32,
    pub agc_decay: f32,
    pub pll_locked_inertia: f32,
    pub pll_searching_inertia: f32,
}

impl Default for AfskTuning {
    fn default() -> Self {
        Self {
            prefilter_baud: 0.155,
            prefilter_len_sym: 383.0 * 1200.0 / 44100.0,
            rrc_beta: 0.1,
            lpf_baud: 0.14,
            lpf_len_sym: 2.8,
            agc_attack: 0.70,
            agc_decay: 0.000090,
            pll_locked_inertia: 0.74,
            pll_searching_inertia: 0.50,
        }
    }
}

fn odd_len(samples: f64) -> usize {
    (samples.round() as usize).max(3) | 1
}

/// Convert a per-sample smoothing factor defined at 44.1 kHz to `fs`.
fn rescale(alpha: f32, fs: f64) -> f32 {
    1.0 - (1.0 - alpha as f64).powf(44_100.0 / fs) as f32
}

pub struct AfskDemod {
    fs: f64,
    prefilter: Option<Fir<f32>>,
    mark_osc: Nco,
    space_osc: Nco,
    mark_lpf: Fir<C32>,
    space_lpf: Fir<C32>,
    mark_agc: PeakValleyAgc,
    space_agc: PeakValleyAgc,
    pll: SymbolPll,
    scope: ScopeBuf,
}

impl AfskDemod {
    pub fn new(fs: f64, p: AfskParams) -> Self {
        Self::with_tuning(fs, p, AfskTuning::default())
    }

    pub fn with_tuning(fs: f64, p: AfskParams, t: AfskTuning) -> Self {
        let sps = fs / p.baud;
        let lo = p.mark_hz.min(p.space_hz);
        let hi = p.mark_hz.max(p.space_hz);
        let prefilter = (t.prefilter_baud > 0.0).then(|| {
            let f1 = (lo - t.prefilter_baud * p.baud).max(10.0) / fs;
            let f2 = (hi + t.prefilter_baud * p.baud).min(fs / 2.0 - 10.0) / fs;
            Fir::new(&bandpass(
                odd_len(t.prefilter_len_sym * sps),
                f1,
                f2,
                Window::Hamming,
            ))
        });
        let lpf = if t.rrc_beta > 0.0 {
            root_raised_cosine(sps, t.rrc_beta, t.lpf_len_sym)
        } else {
            lowpass(
                odd_len(t.lpf_len_sym * sps),
                t.lpf_baud * p.baud / fs,
                Window::Hamming,
            )
        };
        let attack = rescale(t.agc_attack, fs);
        let decay = rescale(t.agc_decay, fs);
        let mut pll = SymbolPll::new(fs, p.baud);
        pll.set_inertia(t.pll_locked_inertia, t.pll_searching_inertia);
        Self {
            fs,
            prefilter,
            mark_osc: Nco::new(-p.mark_hz / fs),
            space_osc: Nco::new(-p.space_hz / fs),
            mark_lpf: Fir::new(&lpf),
            space_lpf: Fir::new(&lpf),
            mark_agc: PeakValleyAgc::new(attack, decay),
            space_agc: PeakValleyAgc::new(attack, decay),
            pll,
            scope: ScopeBuf::default(),
        }
    }

    /// Demodulator output before symbol sampling (for scopes / debugging).
    #[inline]
    fn discriminate(&mut self, x: f32) -> f32 {
        let x = match &mut self.prefilter {
            Some(f) => f.filter(x),
            None => x,
        };
        let m = self.mark_lpf.filter(self.mark_osc.next_sample() * x).norm();
        let s = self
            .space_lpf
            .filter(self.space_osc.next_sample() * x)
            .norm();
        self.mark_agc.process(m) - self.space_agc.process(s)
    }

    pub fn locked(&self) -> bool {
        self.pll.locked()
    }
}

impl AudioDemodulator for AfskDemod {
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

    fn process(&mut self, audio: &[f32], out: &mut Vec<SoftBit>) {
        for &x in audio {
            let d = self.discriminate(x);
            self.scope.push(self.pll.eye_position(), d);
            if let Some(v) = self.pll.step(d) {
                out.push(v);
            }
        }
    }
}

/// Phase-continuous AFSK modulator. Line bit 1 = mark, 0 = space.
pub struct AfskMod {
    fs: f64,
    p: AfskParams,
    phase: f64,
    /// Fractional sample position within the current bit.
    bit_clock: f64,
    pub amplitude: f32,
}

impl AfskMod {
    pub fn new(fs: f64, p: AfskParams) -> Self {
        Self {
            fs,
            p,
            phase: 0.0,
            bit_clock: 0.0,
            amplitude: 0.5,
        }
    }
}

impl AudioModulator for AfskMod {
    fn modulate(&mut self, line_bits: &[u8], out: &mut Vec<f32>) {
        let sps = self.fs / self.p.baud;
        for &b in line_bits {
            let f = if b & 1 == 1 {
                self.p.mark_hz
            } else {
                self.p.space_hz
            };
            let w = std::f64::consts::TAU * f / self.fs;
            self.bit_clock += sps;
            while self.bit_clock >= 1.0 {
                out.push(self.amplitude * self.phase.sin() as f32);
                self.phase = (self.phase + w) % std::f64::consts::TAU;
                self.bit_clock -= 1.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use framing::ax25::build_ui;
    use framing::hdlc::{HdlcDeframer, HdlcEncoder};
    use rand::{Rng, SeedableRng};

    fn gaussian(rng: &mut impl Rng) -> f32 {
        // Box-Muller.
        let u1: f32 = rng.gen_range(1e-9..1.0);
        let u2: f32 = rng.gen();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }

    /// Modulate `n` frames, add white noise at `noise_rms`, return (sent, decoded).
    fn loopback(fs: f64, n: usize, noise_rms: f32, twist_db: f32) -> (usize, usize) {
        let p = AfskParams::BELL202;
        let mut enc = HdlcEncoder::new();
        let mut bits = Vec::new();
        for i in 0..n {
            let info = format!("!4903.50N/07201.75W-Test packet number {i:04}");
            enc.encode(
                &build_ui("N0CALL-9", "APRS", &["WIDE2-1"], info.as_bytes()),
                20,
                3,
                &mut bits,
            );
        }
        let mut m = AfskMod::new(fs, p);
        let mut audio = Vec::new();
        m.modulate(&bits, &mut audio);
        // Crude twist: emphasise space by boosting the derivative component.
        if twist_db != 0.0 {
            let g = 10f32.powf(twist_db / 20.0) - 1.0;
            let mut prev = 0.0;
            for s in audio.iter_mut() {
                let d = *s - prev;
                prev = *s;
                *s += g * d * (fs as f32 / (std::f32::consts::TAU * 2200.0));
            }
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        for s in audio.iter_mut() {
            *s += noise_rms * gaussian(&mut rng);
        }
        let mut d = AfskDemod::new(fs, p);
        let mut soft = Vec::new();
        d.process(&audio, &mut soft);
        let hard: Vec<u8> = soft.iter().map(|&b| crate::hard(b)).collect();
        let mut frames = Vec::new();
        HdlcDeframer::new().push(&hard, &mut frames);
        (n, frames.len())
    }

    #[test]
    fn clean_loopback_48k() {
        let (sent, got) = loopback(48_000.0, 20, 0.0, 0.0);
        assert_eq!(got, sent);
    }

    #[test]
    fn clean_loopback_44k1_and_22k05() {
        assert_eq!(loopback(44_100.0, 10, 0.0, 0.0), (10, 10));
        assert_eq!(loopback(22_050.0, 10, 0.0, 0.0), (10, 10));
    }

    #[test]
    fn noisy_loopback() {
        // Signal RMS ≈ 0.35; noise 0.2 RMS over 24 kHz is roughly 15 dB SNR in-band.
        let (sent, got) = loopback(48_000.0, 50, 0.2, 0.0);
        assert!(got >= sent * 9 / 10, "decoded {got}/{sent}");
    }

    #[test]
    fn twisted_loopback() {
        let (sent, got) = loopback(48_000.0, 20, 0.02, 6.0);
        assert_eq!(got, sent);
    }
}
