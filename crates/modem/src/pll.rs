//! Digital PLL symbol clock recovery driven by zero crossings of the demodulator output.
//!
//! Technique after Dire Wolf (WB2OSZ): a 32-bit signed phase accumulator advances by
//! `baud/fs` of a full cycle per sample; a symbol is sampled when it wraps from positive to
//! negative. On each zero crossing of the demodulated signal the phase is pulled toward zero
//! (the mid-point between sampling instants) by multiplying it by an inertia factor < 1.

#[derive(Clone, Debug)]
pub struct SymbolPll {
    phase: i32,
    step: i32,
    prev_sign: bool,
    locked_inertia: f32,
    searching_inertia: f32,
    /// Smoothed |phase| at crossings, 0 (perfect) .. 1 (worst).
    jitter: f32,
}

impl SymbolPll {
    pub fn new(sample_rate: f64, baud: f64) -> Self {
        let step = (baud / sample_rate * 4_294_967_296.0).round() as i64;
        Self {
            phase: 0,
            step: step as u32 as i32,
            prev_sign: false,
            locked_inertia: 0.74,
            searching_inertia: 0.50,
            jitter: 1.0,
        }
    }

    pub fn set_inertia(&mut self, locked: f32, searching: f32) {
        self.locked_inertia = locked;
        self.searching_inertia = searching;
    }

    /// True when crossings consistently land near the expected place (carrier/data detect).
    /// Position within the symbol period, 0..1, with the sampling instant at 0.5 and expected
    /// zero crossings at 0/1 (for eye diagrams).
    pub fn eye_position(&self) -> f32 {
        ((self.phase as f64 / 4_294_967_296.0 + 1.0) % 1.0) as f32
    }

    pub fn locked(&self) -> bool {
        self.jitter < 0.35
    }

    /// Feed one demodulator sample. Returns `Some(value)` when a symbol should be sampled.
    #[inline]
    pub fn step(&mut self, x: f32) -> Option<f32> {
        let prev = self.phase;
        self.phase = self.phase.wrapping_add(self.step);
        let sample = if prev > 0 && self.phase < 0 {
            Some(x)
        } else {
            None
        };

        let sign = x > 0.0;
        if sign != self.prev_sign {
            let err = (self.phase as f32 / 2_147_483_648.0).abs();
            self.jitter += 0.1 * (err - self.jitter);
            let inertia = if self.locked() {
                self.locked_inertia
            } else {
                self.searching_inertia
            };
            self.phase = (self.phase as f32 * inertia) as i32;
        }
        self.prev_sign = sign;
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_symbols_from_square_wave() {
        // 1200 baud alternating symbols at 48 kHz = 40 samples/symbol.
        let mut pll = SymbolPll::new(48_000.0, 1200.0);
        let mut got = Vec::new();
        for n in 0..40 * 200 {
            let sym = (n / 40) % 2;
            if let Some(v) = pll.step(if sym == 1 { 1.0 } else { -1.0 }) {
                got.push(v > 0.0);
            }
        }
        assert!(pll.locked());
        let tail = &got[got.len() - 50..];
        assert!(tail.windows(2).all(|w| w[0] != w[1]));
    }
}
