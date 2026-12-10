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
