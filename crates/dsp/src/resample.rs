//! Decimation and interpolation.

use crate::design::{estimate_taps, lowpass, Window};
use crate::fir::Fir;
use crate::Sample;

/// FIR decimator by an integer factor. Only every `factor`-th output is computed, which is
/// equivalent in cost to a polyphase decimator.
#[derive(Clone)]
pub struct Decimator<T: Sample> {
    fir: Fir<T>,
    factor: usize,
    phase: usize,
}

impl<T: Sample> Decimator<T> {
    pub fn new(taps: &[f32], factor: usize) -> Self {
        assert!(factor >= 1);
        Self {
            fir: Fir::new(taps),
            factor,
            phase: 0,
        }
    }

    pub fn factor(&self) -> usize {
        self.factor
    }

    pub fn taps(&self) -> usize {
        self.fir.len()
    }

    pub fn process(&mut self, input: &[T], out: &mut Vec<T>) {
        out.reserve(input.len() / self.factor + 1);
        for &x in input {
            self.fir.push(x);
            self.phase += 1;
            if self.phase == self.factor {
                self.phase = 0;
                out.push(self.fir.output());
            }
        }
    }
}

/// Polyphase FIR interpolator by an integer factor (used by modulators).
#[derive(Clone)]
pub struct Interpolator<T: Sample> {
    branches: Vec<Fir<T>>,
}

impl<T: Sample> Interpolator<T> {
    /// `taps` designed at the output rate; gain is scaled by `factor` to preserve amplitude.
    pub fn new(taps: &[f32], factor: usize) -> Self {
        assert!(factor >= 1);
        let branches = (0..factor)
            .map(|p| {
                let b: Vec<f32> = taps
                    .iter()
                    .skip(p)
                    .step_by(factor)
                    .map(|t| t * factor as f32)
                    .collect();
                Fir::new(if b.is_empty() { &[0.0] } else { &b })
            })
            .collect();
        Self { branches }
    }

    pub fn process(&mut self, input: &[T], out: &mut Vec<T>) {
        out.reserve(input.len() * self.branches.len());
        for &x in input {
            for b in &mut self.branches {
                out.push(b.filter(x));
            }
        }
    }
}

/// Multi-stage decimator: brings a wide input down to a channel rate while protecting a
/// passband of `passband_hz` (one-sided). Each stage only has to reject what would alias into
/// the final passband, so early stages are short.
pub struct MultiStageDecimator<T: Sample> {
    stages: Vec<Decimator<T>>,
    scratch: Vec<T>,
    out_rate: f64,
}

impl<T: Sample> MultiStageDecimator<T> {
    /// Choose a total decimation so the output rate is the largest integer division of
    /// `in_rate` that is still ≥ `min_out_rate`.
    pub fn design(in_rate: f64, min_out_rate: f64, passband_hz: f64, atten_db: f64) -> Self {
        // Largest factor ≤ in/min whose prime factors are all small, so it splits into short
        // stages (a prime like 109 would force one huge single-stage filter).
        let max_total = ((in_rate / min_out_rate).floor() as usize).max(1);
        let total = (1..=max_total)
            .rev()
            .find(|&m| largest_prime_factor(m) <= 7)
            .unwrap_or(1);
        let factors = factorize_stages(total);
        let mut stages = Vec::new();
        let mut rate = in_rate;
        let n_stages = factors.len();
        for (i, &m) in factors.iter().enumerate() {
            let out_rate = rate / m as f64;
            let last = i + 1 == n_stages;
            // Stopband edge: last stage must reach Nyquist of its output; earlier stages only
            // have to protect the final passband from aliasing.
            // The last stage is the channel filter: its stopband starts just above the
            // passband (not at Nyquist), so wideband noise does not reach the demodulator.
            let stop = if last {
                (passband_hz * 1.25).min(out_rate / 2.0)
            } else {
                out_rate - passband_hz
            };
            let stop = stop.max(passband_hz * 1.05);
            let trans = (stop - passband_hz) / rate;
            let n = estimate_taps(trans, atten_db).min(4095);
            let fc = (passband_hz + stop) / 2.0 / rate;
            let taps = lowpass(n, fc, Window::kaiser_for_atten(atten_db));
            stages.push(Decimator::new(&taps, m));
            rate = out_rate;
        }
        Self {
            stages,
            scratch: Vec::new(),
            out_rate: rate,
        }
    }

    pub fn out_rate(&self) -> f64 {
        self.out_rate
    }

    pub fn factor(&self) -> usize {
        self.stages.iter().map(|s| s.factor()).product()
    }

    /// (decimation, taps) per stage, for diagnostics.
    pub fn stage_info(&self) -> Vec<(usize, usize)> {
        self.stages.iter().map(|s| (s.factor(), s.taps())).collect()
    }

    pub fn process(&mut self, input: &[T], out: &mut Vec<T>) {
        if self.stages.is_empty() {
            out.extend_from_slice(input);
            return;
        }
        let mut cur: Vec<T> = std::mem::take(&mut self.scratch);
        cur.clear();
        cur.extend_from_slice(input);
        let mut next = Vec::with_capacity(cur.len());
        for s in &mut self.stages {
            next.clear();
            s.process(&cur, &mut next);
            std::mem::swap(&mut cur, &mut next);
        }
        out.extend_from_slice(&cur);
        self.scratch = cur;
    }
}

fn largest_prime_factor(mut n: usize) -> usize {
    let mut largest = 1;
    let mut p = 2;
    while p * p <= n {
        while n.is_multiple_of(p) {
            largest = p;
            n /= p;
        }
        p += 1;
    }
    largest.max(n)
}

/// Split a decimation factor into stages, largest first, each ≤ 16 where possible.
fn factorize_stages(mut n: usize) -> Vec<usize> {
    if n <= 1 {
        return vec![1];
    }
    let mut primes = Vec::new();
    let mut p = 2;
    while p * p <= n {
        while n.is_multiple_of(p) {
            primes.push(p);
            n /= p;
        }
        p += 1;
    }
    if n > 1 {
        primes.push(n);
    }
    // Greedily combine prime factors into stages ≤ 16, largest decimations first.
    primes.sort_unstable_by(|a, b| b.cmp(a));
    let mut stages: Vec<usize> = Vec::new();
    for f in primes {
        if let Some(s) = stages.iter_mut().find(|s| **s * f <= 16) {
            *s *= f;
        } else {
            stages.push(f);
        }
    }
    stages.sort_unstable_by(|a, b| b.cmp(a));
    stages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nco::Nco;
    use crate::C32;

    #[test]
    fn avoids_prime_decimation() {
        // 2.4 MSPS → ≥ 22 kHz would be ×109 (prime); must pick a smooth factor instead.
        let d = MultiStageDecimator::<C32>::design(2_400_000.0, 22_000.0, 7_000.0, 60.0);
        assert_eq!(d.factor(), 108);
        assert!(
            d.stage_info()
                .iter()
                .all(|&(m, taps)| m <= 16 && taps < 600),
            "{:?}",
            d.stage_info()
        );
    }

    #[test]
    fn factorize() {
        assert_eq!(factorize_stages(100), vec![10, 10]);
        assert_eq!(factorize_stages(50), vec![10, 5]);
        assert_eq!(factorize_stages(1), vec![1]);
        assert_eq!(factorize_stages(17), vec![17]);
        assert_eq!(factorize_stages(8).iter().product::<usize>(), 8);
    }

    fn power_after(dec: &mut MultiStageDecimator<C32>, in_rate: f64, f: f64) -> f32 {
        let mut nco = Nco::new(f / in_rate);
        let input: Vec<C32> = (0..200_000).map(|_| nco.next_sample()).collect();
        let mut out = Vec::new();
        dec.process(&input, &mut out);
        let tail = &out[out.len() / 2..];
        tail.iter().map(|x| x.norm_sqr()).sum::<f32>() / tail.len() as f32
    }

    #[test]
    fn multistage_passes_band_rejects_alias() {
        let fs = 2_400_000.0;
        let mk = || MultiStageDecimator::<C32>::design(fs, 24_000.0, 8_000.0, 60.0);
        let d = mk();
        assert_eq!(d.out_rate(), 24_000.0);
        let pass = power_after(&mut mk(), fs, 5_000.0);
        assert!((pass - 1.0).abs() < 0.05, "passband power {pass}");
        // 50 kHz would alias to 2 kHz without filtering.
        let stop = power_after(&mut mk(), fs, 50_000.0);
        assert!(stop < 1e-5, "alias power {stop}");
    }

    #[test]
    fn interpolator_preserves_amplitude() {
        let taps = lowpass(63, 0.5 / 4.0 * 0.8, Window::Blackman);
        let mut i = Interpolator::<f32>::new(&taps, 4);
        let mut out = Vec::new();
        i.process(&vec![1.0; 100], &mut out);
        assert!((out[out.len() - 1] - 1.0).abs() < 1e-3);
    }
}
