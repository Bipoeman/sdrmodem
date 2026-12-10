//! Automatic gain control.

/// Peak/valley tracking normaliser: fast attack, slow decay. Output is centred and scaled so
/// that the tracked peak maps to +0.5 and the valley to -0.5. Used on envelope signals such as
/// tone amplitudes in the AFSK demodulator.
#[derive(Clone, Debug)]
pub struct PeakValleyAgc {
    peak: f32,
    valley: f32,
    attack: f32,
    decay: f32,
}

impl PeakValleyAgc {
    /// `attack` and `decay` are per-sample smoothing factors (0..1).
    pub fn new(attack: f32, decay: f32) -> Self {
        Self {
            peak: 0.0,
            valley: 0.0,
            attack,
            decay,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        if x >= self.peak {
            self.peak = x * self.attack + self.peak * (1.0 - self.attack);
        } else {
            self.peak = x * self.decay + self.peak * (1.0 - self.decay);
        }
        if x <= self.valley {
            self.valley = x * self.attack + self.valley * (1.0 - self.attack);
        } else {
            self.valley = x * self.decay + self.valley * (1.0 - self.decay);
        }
        let span = self.peak - self.valley;
        if span > 1e-12 {
            (x - 0.5 * (self.peak + self.valley)) / span
        } else {
            0.0
        }
    }
}

/// Feedback AGC on complex/real magnitude: drives the output RMS toward `target`.
#[derive(Clone, Debug)]
pub struct Agc {
    gain: f32,
    target: f32,
    rate: f32,
    max_gain: f32,
}

impl Agc {
    pub fn new(target: f32, rate: f32) -> Self {
        Self {
            gain: 1.0,
            target,
            rate,
            max_gain: 1e6,
        }
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = x * self.gain;
        self.update(y.abs());
        y
    }

    /// Multiplicative update so convergence time does not depend on the input level.
    #[inline]
    fn update(&mut self, mag: f32) {
        let err = (self.target - mag) / self.target;
        self.gain =
            (self.gain * (1.0 + self.rate * err.clamp(-1.0, 1.0))).clamp(1e-6, self.max_gain);
    }

    #[inline]
    pub fn process_c(&mut self, x: crate::C32) -> crate::C32 {
        let y = x * self.gain;
        self.update(y.norm());
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agc_converges() {
        let mut agc = Agc::new(1.0, 0.01);
        let mut y = 0.0;
        for i in 0..20000 {
            y = agc.process(if i % 2 == 0 { 0.01 } else { -0.01 });
        }
        assert!((y.abs() - 1.0).abs() < 0.05, "{y}");
    }

    #[test]
    fn peak_valley_normalises() {
        let mut agc = PeakValleyAgc::new(0.7, 0.0001);
        let mut out = 0.0;
        for i in 0..100_000 {
            out = agc.process(if i % 10 < 5 { 3.0 } else { 1.0 });
        }
        assert!((out.abs() - 0.5).abs() < 0.05, "{out}");
    }
}
