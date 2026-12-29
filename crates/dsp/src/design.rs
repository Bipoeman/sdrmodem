//! FIR filter design: windowed-sinc low/band-pass.
//!
//! Frequencies are normalised to the sample rate (cycles/sample, 0..0.5).

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Window {
    Rectangular,
    Hamming,
    Blackman,
    /// Half-cosine (sine) window.
    Cosine,
    /// Kaiser with the given beta.
    Kaiser(f64),
}

impl Window {
    /// Window coefficient for tap `n` of `len` taps.
    pub fn coef(self, n: usize, len: usize) -> f64 {
        if len <= 1 {
            return 1.0;
        }
        self.coef_at(n as f64 / (len - 1) as f64)
    }

    /// Window value at continuous position `x` in 0..=1 (0 outside).
    pub fn coef_at(self, x: f64) -> f64 {
        if !(0.0..=1.0).contains(&x) {
            return 0.0;
        }
        match self {
            Window::Rectangular => 1.0,
            Window::Hamming => 0.54 - 0.46 * (2.0 * PI * x).cos(),
            Window::Cosine => (PI * x).sin(),
            Window::Blackman => 0.42 - 0.5 * (2.0 * PI * x).cos() + 0.08 * (4.0 * PI * x).cos(),
            Window::Kaiser(beta) => {
                let r = 2.0 * x - 1.0;
                bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(beta)
            }
        }
    }

    /// Kaiser beta for a desired stop-band attenuation in dB.
    pub fn kaiser_for_atten(atten_db: f64) -> Window {
        let beta = if atten_db > 50.0 {
            0.1102 * (atten_db - 8.7)
        } else if atten_db >= 21.0 {
            0.5842 * (atten_db - 21.0).powf(0.4) + 0.07886 * (atten_db - 21.0)
        } else {
            0.0
        };
        Window::Kaiser(beta)
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50 {
        term *= (half / k as f64) * (half / k as f64);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

pub(crate) fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// Estimate the number of taps for a Kaiser-windowed filter (Kaiser's formula), forced odd.
pub fn estimate_taps(transition_norm: f64, atten_db: f64) -> usize {
    let n = ((atten_db - 7.95) / (14.36 * transition_norm.max(1e-6))).ceil() as usize + 1;
    n.max(3) | 1
}

/// Low-pass filter with cutoff `fc` (normalised), unity DC gain.
pub fn lowpass(len: usize, fc: f64, win: Window) -> Vec<f32> {
    let mid = (len as f64 - 1.0) / 2.0;
    let mut h: Vec<f64> = (0..len)
        .map(|n| 2.0 * fc * sinc(2.0 * fc * (n as f64 - mid)) * win.coef(n, len))
        .collect();
    let sum: f64 = h.iter().sum();
    if sum.abs() > 1e-12 {
        h.iter_mut().for_each(|v| *v /= sum);
    }
    h.into_iter().map(|v| v as f32).collect()
}

/// Band-pass filter between `f1` and `f2` (normalised), unity gain at the centre frequency.
pub fn bandpass(len: usize, f1: f64, f2: f64, win: Window) -> Vec<f32> {
    let mid = (len as f64 - 1.0) / 2.0;
    let h: Vec<f64> = (0..len)
        .map(|n| {
            let t = n as f64 - mid;
            (2.0 * f2 * sinc(2.0 * f2 * t) - 2.0 * f1 * sinc(2.0 * f1 * t)) * win.coef(n, len)
        })
        .collect();
    // Normalise gain at the band centre.
    let fc = (f1 + f2) / 2.0;
    let (mut re, mut im) = (0.0, 0.0);
    for (n, v) in h.iter().enumerate() {
        let w = 2.0 * PI * fc * n as f64;
        re += v * w.cos();
        im -= v * w.sin();
    }
    let g = (re * re + im * im).sqrt();
    h.into_iter().map(|v| (v / g) as f32).collect()
}

/// Root-raised-cosine pulse: `sps` samples/symbol, roll-off `beta`, `span_sym` symbols long.
/// Normalised to unity DC gain.
pub fn root_raised_cosine(sps: f64, beta: f64, span_sym: f64) -> Vec<f32> {
    let len = ((span_sym * sps).round() as usize).max(3) | 1;
    let mid = (len as f64 - 1.0) / 2.0;
    let mut h: Vec<f64> = (0..len)
        .map(|n| {
            let t = (n as f64 - mid) / sps;
            if t.abs() < 1e-9 {
                1.0 - beta + 4.0 * beta / PI
            } else if beta > 0.0 && (t.abs() - 1.0 / (4.0 * beta)).abs() < 1e-9 {
                beta / 2f64.sqrt()
                    * ((1.0 + 2.0 / PI) * (PI / (4.0 * beta)).sin()
                        + (1.0 - 2.0 / PI) * (PI / (4.0 * beta)).cos())
            } else {
                ((PI * t * (1.0 - beta)).sin() + 4.0 * beta * t * (PI * t * (1.0 + beta)).cos())
                    / (PI * t * (1.0 - (4.0 * beta * t).powi(2)))
            }
        })
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= sum);
    h.into_iter().map(|v| v as f32).collect()
}

/// Magnitude response of real taps at normalised frequency `f`.
pub fn magnitude(taps: &[f32], f: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (n, &v) in taps.iter().enumerate() {
        let w = 2.0 * PI * f * n as f64;
        re += v as f64 * w.cos();
        im -= v as f64 * w.sin();
    }
    (re * re + im * im).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(x: f64) -> f64 {
        20.0 * x.log10()
    }

    #[test]
    fn lowpass_response() {
        let h = lowpass(101, 0.1, Window::Blackman);
        assert!((magnitude(&h, 0.0) - 1.0).abs() < 1e-6);
        assert!(db(magnitude(&h, 0.05)) > -0.1);
        assert!(db(magnitude(&h, 0.2)) < -60.0);
    }

    #[test]
    fn kaiser_meets_spec() {
        let atten = 70.0;
        let n = estimate_taps(0.05, atten);
        let h = lowpass(n, 0.125, Window::kaiser_for_atten(atten));
        assert!(db(magnitude(&h, 0.1)) > -0.1);
        assert!(
            db(magnitude(&h, 0.15)) < -65.0,
            "{}",
            db(magnitude(&h, 0.15))
        );
    }

    #[test]
    fn rrc_squared_is_nyquist() {
        // RRC convolved with itself has zero crossings at integer symbol offsets.
        let sps = 8.0;
        let h = root_raised_cosine(sps, 0.35, 12.0);
        let n = h.len();
        let mut rc = vec![0f64; 2 * n - 1];
        for i in 0..n {
            for j in 0..n {
                rc[i + j] += h[i] as f64 * h[j] as f64;
            }
        }
        let c = n - 1;
        for k in 1..5 {
            assert!((rc[c + k * 8] / rc[c]).abs() < 0.01, "isi at {k}");
        }
    }

    #[test]
    fn bandpass_response() {
        let h = bandpass(129, 0.1, 0.2, Window::Hamming);
        assert!((magnitude(&h, 0.15) - 1.0).abs() < 1e-6);
        assert!(db(magnitude(&h, 0.02)) < -40.0);
        assert!(db(magnitude(&h, 0.3)) < -40.0);
    }
}
