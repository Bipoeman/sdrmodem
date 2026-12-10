//! Spectrum analyser for the display tap: windowed FFT, power in dBFS, exponential averaging.

use std::sync::Arc;

use dsp::design::Window;
use dsp::C32;
use rustfft::{Fft, FftPlanner};

pub struct SpectrumAnalyzer {
    size: usize,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// Circular history of the most recent `size` samples.
    hist: Vec<C32>,
    pos: usize,
    filled: usize,
    work: Vec<C32>,
    scratch: Vec<C32>,
    avg: Vec<f32>,
    /// Averaging factor (0 = none, closer to 1 = smoother).
    pub averaging: f32,
    interval: usize,
    since: usize,
}

impl SpectrumAnalyzer {
    /// `fps` frames per second at `sample_rate`.
    pub fn new(size: usize, sample_rate: f64, fps: f64) -> Self {
        let size = size.clamp(64, 1 << 16).next_power_of_two();
        let fft = FftPlanner::new().plan_fft_forward(size);
        // Blackman–Harris-like sidelobes via Blackman; normalise to coherent gain 1.
        let w: Vec<f32> = (0..size)
            .map(|n| Window::Blackman.coef(n, size) as f32)
            .collect();
        let g: f32 = w.iter().sum();
        let window = w.iter().map(|x| x / g).collect();
        let scratch = vec![C32::default(); fft.get_inplace_scratch_len()];
        Self {
            size,
            fft,
            window,
            hist: vec![C32::default(); size],
            pos: 0,
            filled: 0,
            work: vec![C32::default(); size],
            scratch,
            avg: vec![-120.0; size],
            averaging: 0.5,
            interval: ((sample_rate / fps.max(1.0)) as usize).max(size),
            since: 0,
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    /// Feed samples; returns a new frame (DC in the middle) when one is due.
    pub fn push(&mut self, input: &[C32]) -> Option<&[f32]> {
        // Only the most recent `size` samples matter.
        let tail = &input[input.len().saturating_sub(self.size)..];
        for &x in tail {
            self.hist[self.pos] = x;
            self.pos = (self.pos + 1) % self.size;
        }
        self.filled = (self.filled + tail.len()).min(self.size);
        self.since += input.len();
        if self.since < self.interval || self.filled < self.size {
            return None;
        }
        self.since = 0;
        for i in 0..self.size {
            let x = self.hist[(self.pos + i) % self.size];
            self.work[i] = x * self.window[i];
        }
        self.fft
            .process_with_scratch(&mut self.work, &mut self.scratch);
        let half = self.size / 2;
        let a = self.averaging.clamp(0.0, 0.99);
        for i in 0..self.size {
            // fftshift: bin k → index (k + half) % size.
            let p = self.work[i].norm_sqr().max(1e-20);
            let d = 10.0 * p.log10();
            let j = (i + half) % self.size;
            self.avg[j] = a * self.avg[j] + (1.0 - a) * d;
        }
        Some(&self.avg)
    }

    /// Feed real samples (audio sources).
    pub fn push_real(&mut self, input: &[f32]) -> Option<&[f32]> {
        let c: Vec<C32> = input[input.len().saturating_sub(self.size)..]
            .iter()
            .map(|&x| C32::new(x, 0.0))
            .collect();
        self.since += input.len().saturating_sub(c.len());
        self.push(&c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsp::nco::Nco;

    #[test]
    fn tone_lands_in_right_bin() {
        let fs = 48_000.0;
        let mut sa = SpectrumAnalyzer::new(1024, fs, 1000.0);
        sa.averaging = 0.0;
        let f = 6_000.0;
        let mut nco = Nco::new(f / fs);
        let x: Vec<C32> = (0..2048).map(|_| nco.next_sample()).collect();
        let frame = sa.push(&x).expect("frame").to_vec();
        let peak = frame
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        let expected = 512 + (f / fs * 1024.0) as usize;
        assert_eq!(peak, expected);
        assert!(
            frame[peak].abs() < 0.5,
            "unit tone ≈ 0 dBFS, got {}",
            frame[peak]
        );
    }
}
