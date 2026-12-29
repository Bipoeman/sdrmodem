//! Demodulators and modulators for sdrmodem.
//!
//! Demodulators output *soft line bits*: `f32` whose sign is the hard decision (positive = 1)
//! and whose magnitude is a confidence. Line bits are still NRZI-encoded; framing handles that.

pub mod afsk;
pub mod fsk;
pub mod lora;
pub mod pll;
pub mod psk;

/// Soft line bit: sign = decision, magnitude = confidence.
pub type SoftBit = f32;

/// A demodulator working on real (audio / FM-discriminator) samples.
pub trait AudioDemodulator: Send {
    /// Sample rate this demodulator was built for.
    fn sample_rate(&self) -> f64;
    fn process(&mut self, audio: &[f32], out: &mut Vec<SoftBit>);
    /// Data carrier detect: the symbol clock is locked onto something that looks like data.
    fn dcd(&self) -> bool {
        false
    }
    /// Start/stop collecting eye-diagram points.
    fn set_scope(&mut self, _on: bool) {}
    /// Move collected eye-diagram points ([position 0..1, value ≈ -1..1]) into `out`.
    fn drain_scope(&mut self, _out: &mut Vec<[f32; 2]>) {}
}

/// Bounded collector for eye-diagram points.
#[derive(Default)]
pub struct ScopeBuf {
    pub on: bool,
    pts: Vec<[f32; 2]>,
}

impl ScopeBuf {
    const MAX: usize = 8192;

    #[inline]
    pub fn push(&mut self, x: f32, y: f32) {
        if self.on && self.pts.len() < Self::MAX {
            self.pts.push([x, y]);
        }
    }

    pub fn drain(&mut self, out: &mut Vec<[f32; 2]>) {
        out.append(&mut self.pts);
    }

    pub fn set(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.pts.clear();
        }
    }
}

/// A modulator producing real (audio) samples from line bits.
pub trait AudioModulator: Send {
    fn modulate(&mut self, line_bits: &[u8], out: &mut Vec<f32>);
}

/// Hard decision for a soft bit.
#[inline]
pub fn hard(b: SoftBit) -> u8 {
    (b > 0.0) as u8
}
