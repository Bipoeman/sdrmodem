//! Demodulators and modulators for sdrmodem.
//!
//! Demodulators output *soft line bits*: `f32` whose sign is the hard decision (positive = 1)
//! and whose magnitude is a confidence. Line bits are still NRZI-encoded; framing handles that.

pub mod afsk;
pub mod fsk;
pub mod pll;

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
