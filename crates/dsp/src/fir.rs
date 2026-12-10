//! FIR filters with real taps over real or complex samples.

use crate::Sample;

/// Streaming FIR filter. Uses a doubled history buffer so each output is one contiguous dot
/// product (no modulo in the inner loop).
#[derive(Clone)]
pub struct Fir<T: Sample> {
    /// Taps stored reversed so the dot product runs forward over history.
    rtaps: Vec<f32>,
    hist: Vec<T>,
    pos: usize,
}

impl<T: Sample> Fir<T> {
    pub fn new(taps: &[f32]) -> Self {
        assert!(!taps.is_empty(), "FIR needs at least one tap");
        let rtaps: Vec<f32> = taps.iter().rev().copied().collect();
        Self {
            hist: vec![T::default(); 2 * taps.len()],
            rtaps,
            pos: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.rtaps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rtaps.is_empty()
    }

    /// Group delay in samples for a linear-phase design.
    pub fn delay(&self) -> f32 {
        (self.rtaps.len() as f32 - 1.0) / 2.0
    }

    /// Push one sample without computing an output (used by decimators).
    #[inline]
    pub fn push(&mut self, x: T) {
        let n = self.rtaps.len();
        self.hist[self.pos] = x;
        self.hist[self.pos + n] = x;
        self.pos += 1;
        if self.pos == n {
            self.pos = 0;
        }
    }

    /// Output for the current history.
    #[inline]
    pub fn output(&self) -> T {
        let n = self.rtaps.len();
        let h = &self.hist[self.pos..self.pos + n];
        // Four independent accumulators break the add dependency chain (≈2–3× faster).
        let (mut a0, mut a1, mut a2, mut a3) =
            (T::default(), T::default(), T::default(), T::default());
        let hc = h.chunks_exact(4);
        let tc = self.rtaps.chunks_exact(4);
        let (hr, tr) = (hc.remainder(), tc.remainder());
        for (x, t) in hc.zip(tc) {
            a0 = a0 + x[0] * t[0];
            a1 = a1 + x[1] * t[1];
            a2 = a2 + x[2] * t[2];
            a3 = a3 + x[3] * t[3];
        }
        for (x, &t) in hr.iter().zip(tr) {
            a0 = a0 + *x * t;
        }
        (a0 + a1) + (a2 + a3)
    }

    #[inline]
    pub fn filter(&mut self, x: T) -> T {
        self.push(x);
        self.output()
    }

    pub fn process(&mut self, input: &[T], out: &mut Vec<T>) {
        out.reserve(input.len());
        for &x in input {
            out.push(self.filter(x));
        }
    }

    pub fn reset(&mut self) {
        self.hist.iter_mut().for_each(|v| *v = T::default());
        self.pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::C32;

    #[test]
    fn impulse_response_matches_taps() {
        let taps = [1.0, 2.0, 3.0, 4.0];
        let mut f = Fir::<f32>::new(&taps);
        let mut out = Vec::new();
        f.process(&[1.0, 0.0, 0.0, 0.0, 0.0], &mut out);
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0, 0.0]);
    }

    #[test]
    fn complex_samples() {
        let mut f = Fir::<C32>::new(&[0.5, 0.5]);
        assert_eq!(f.filter(C32::new(2.0, 4.0)), C32::new(1.0, 2.0));
        assert_eq!(f.filter(C32::new(0.0, 0.0)), C32::new(1.0, 2.0));
    }
}
