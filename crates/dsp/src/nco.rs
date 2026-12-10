//! Numerically controlled oscillator / frequency translator.

use crate::C32;

/// Complex oscillator implemented as a recursive phasor rotation (one complex multiply per
/// sample, no trig), renormalised periodically so the amplitude cannot drift.
#[derive(Clone, Debug)]
pub struct Nco {
    /// Current phasor (f64 for long-run accuracy).
    re: f64,
    im: f64,
    /// Per-sample rotation.
    step_re: f64,
    step_im: f64,
    freq: f64,
    count: u32,
}

impl Nco {
    /// `freq_norm` in cycles/sample (may be negative).
    pub fn new(freq_norm: f64) -> Self {
        let mut n = Self {
            re: 1.0,
            im: 0.0,
            step_re: 1.0,
            step_im: 0.0,
            freq: 0.0,
            count: 0,
        };
        n.set_freq(freq_norm);
        n
    }

    pub fn set_freq(&mut self, freq_norm: f64) {
        let (s, c) = (std::f64::consts::TAU * freq_norm).sin_cos();
        self.step_re = c;
        self.step_im = s;
        self.freq = freq_norm;
    }

    pub fn freq(&self) -> f64 {
        self.freq
    }

    /// Adjust phase (radians), e.g. from a PLL.
    pub fn adjust_phase(&mut self, d: f64) {
        let (s, c) = d.sin_cos();
        let (re, im) = (self.re * c - self.im * s, self.re * s + self.im * c);
        self.re = re;
        self.im = im;
    }

    #[inline]
    pub fn next_sample(&mut self) -> C32 {
        let out = C32::new(self.re as f32, self.im as f32);
        let re = self.re * self.step_re - self.im * self.step_im;
        let im = self.re * self.step_im + self.im * self.step_re;
        self.re = re;
        self.im = im;
        self.count += 1;
        if self.count == 1024 {
            self.count = 0;
            let g = 1.0 / (re * re + im * im).sqrt();
            self.re *= g;
            self.im *= g;
        }
        out
    }

    /// Multiply `buf` in place by the oscillator (shift spectrum by +freq).
    pub fn mix(&mut self, buf: &mut [C32]) {
        for x in buf {
            *x *= self.next_sample();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts_tone_to_dc() {
        let f = 0.123;
        let mut src = Nco::new(f);
        let mut buf: Vec<C32> = (0..1000).map(|_| src.next_sample()).collect();
        Nco::new(-f).mix(&mut buf);
        for x in &buf {
            assert!((x.re - 1.0).abs() < 1e-4 && x.im.abs() < 1e-4);
        }
    }

    #[test]
    fn long_run_phase_and_amplitude_accuracy() {
        let f = 0.0123456;
        let mut n = Nco::new(f);
        let total = 10_000_000u64;
        let mut last = C32::new(0.0, 0.0);
        for _ in 0..total {
            last = n.next_sample();
        }
        let expect = std::f64::consts::TAU * f * (total - 1) as f64;
        let err = (last.arg() as f64 - expect.sin().atan2(expect.cos())).abs();
        assert!(err < 1e-3, "phase error {err}");
        assert!((last.norm() - 1.0).abs() < 1e-5);
    }
}
