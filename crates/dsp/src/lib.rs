//! DSP primitives for sdrmodem.
//!
//! Everything here is allocation-free in the hot path: filters keep their own history and
//! process caller-provided slices.

pub mod agc;
pub mod dc;
pub mod design;
pub mod fir;
pub mod fm;
pub mod nco;
pub mod resample;

pub use num_complex::Complex32 as C32;

/// Sample types the generic filters can operate on (`f32` and `C32`).
pub trait Sample:
    Copy + Default + Send + core::ops::Add<Output = Self> + core::ops::Mul<f32, Output = Self> + 'static
{
}
impl Sample for f32 {}
impl Sample for C32 {}
