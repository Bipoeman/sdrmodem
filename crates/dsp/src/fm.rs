//! FM discriminator and de-emphasis.

use crate::C32;

/// Quadrature (polar) discriminator: output = phase difference between successive samples,
/// scaled so that a deviation of `max_dev_norm` (cycles/sample) gives ±1.0.
#[derive(Clone, Debug)]
pub struct FmDiscriminator {
    prev: C32,
    gain: f32,
}

impl FmDiscriminator {
    pub fn new(max_dev_norm: f64) -> Self {
        Self {
            prev: C32::new(1.0, 0.0),
            gain: (1.0 / (std::f64::consts::TAU * max_dev_norm)) as f32,
        }
    }

    #[inline]
    pub fn demod(&mut self, x: C32) -> f32 {
        let d = x * self.prev.conj();
        self.prev = x;
        d.im.atan2(d.re) * self.gain
    }

    pub fn process(&mut self, input: &[C32], out: &mut Vec<f32>) {
        out.reserve(input.len());
        for &x in input {
            out.push(self.demod(x));
        }
    }
}

/// FM modulator: instantaneous frequency (Hz, at `in_rate`) → unit-amplitude IQ at `out_rate`
/// centred on `offset` Hz. The frequency signal is linearly interpolated, and phase is
/// accumulated in f64, so the output is phase-continuous across calls.
#[derive(Clone, Debug)]
pub struct FmModulator {
    in_rate: f64,
    out_rate: f64,
    phase: f64,
    /// Fractional input position.
    pos: f64,
    prev: f32,
}

impl FmModulator {
    pub fn new(in_rate: f64, out_rate: f64) -> Self {
        Self {
            in_rate,
            out_rate,
            phase: 0.0,
            pos: 0.0,
            prev: 0.0,
        }
    }

    /// Modulate `freq` (Hz deviation per input sample) at carrier `offset` Hz.
    pub fn process(&mut self, freq: &[f32], offset: f64, out: &mut Vec<C32>) {
        let step = self.in_rate / self.out_rate;
        let tau = std::f64::consts::TAU / self.out_rate;
        for &f in freq {
            // Emit output samples while the interpolation position lies in [prev, f).
            while self.pos < 1.0 {
                let fi = self.prev as f64 + (f - self.prev) as f64 * self.pos;
                self.phase += tau * (offset + fi);
                if self.phase > std::f64::consts::PI {
                    self.phase -= std::f64::consts::TAU;
                } else if self.phase < -std::f64::consts::PI {
                    self.phase += std::f64::consts::TAU;
                }
                out.push(C32::new(self.phase.cos() as f32, self.phase.sin() as f32));
                self.pos += step;
            }
            self.pos -= 1.0;
            self.prev = f;
        }
    }
}

/// Single-pole de-emphasis filter (e.g. 75 µs / 50 µs, or a corner frequency).
#[derive(Clone, Debug)]
pub struct Deemphasis {
    a: f32,
    y: f32,
}

impl Deemphasis {
    pub fn new(sample_rate: f64, tau_s: f64) -> Self {
        let a = (-1.0 / (sample_rate * tau_s)).exp() as f32;
        Self { a, y: 0.0 }
    }

    #[inline]
    pub fn filter(&mut self, x: f32) -> f32 {
        self.y = x * (1.0 - self.a) + self.y * self.a;
        self.y
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nco::Nco;

    #[test]
    fn modulator_demodulator_roundtrip() {
        let mut m = FmModulator::new(48_000.0, 240_000.0);
        let tone: Vec<f32> = (0..4800)
            .map(|n| 2000.0 * (n as f32 * 0.05).sin())
            .collect();
        let mut iq = Vec::new();
        m.process(&tone, 10_000.0, &mut iq);
        assert!((iq.len() as i64 - 24_000).abs() <= 1);
        let mut d = FmDiscriminator::new(1.0 / 240_000.0); // output in Hz
        let mut f = Vec::new();
        d.process(&iq, &mut f);
        // Mean is the carrier offset; peak deviation ≈ 2 kHz.
        let mean = f[100..].iter().sum::<f32>() / (f.len() - 100) as f32;
        let max = f[100..].iter().fold(f32::MIN, |a, &b| a.max(b));
        assert!((mean - 10_000.0).abs() < 50.0, "{mean}");
        assert!((max - 12_000.0).abs() < 100.0, "{max}");
    }

    #[test]
    fn constant_frequency_gives_constant_output() {
        let dev = 0.05;
        let mut osc = Nco::new(dev * 0.5);
        let mut d = FmDiscriminator::new(dev);
        d.demod(osc.next_sample());
        for _ in 0..100 {
            let y = d.demod(osc.next_sample());
            assert!((y - 0.5).abs() < 1e-3, "{y}");
        }
    }
}
