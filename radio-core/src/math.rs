//! Float maths for `no_std` builds
//!
//! `core` has no `sin`, `sqrt` or `exp` for `f32`. [`F32Ext`] adds the
//! methods the DSP code uses, backed by `libm`, so a `no_std` build (the
//! wasm32 payload, the bare-metal firmware) computes the same values as
//! the host tests do with `std`, to within a unit in the last place.
//!
//! The crate used `micromath` here before. Its approximations are fast
//! but about 0.1 % off, which is audible in this code: a recursive
//! oscillator stepped by an approximate `(cos, sin)` drifts in amplitude
//! between renormalisations (measured in the payload: 19 dB of spurious
//! modulation on the SSB exciter), and an approximate square root
//! distorts the AM envelope (27 dB instead of 47 dB).
//!
//! With the `std` feature this module is empty and the inherent `f32`
//! methods are used.

/// The `f32` methods `core` lacks.
#[cfg(not(feature = "std"))]
pub trait F32Ext {
    /// Sine (radians).
    fn sin(self) -> f32;
    /// Cosine (radians).
    fn cos(self) -> f32;
    /// Tangent (radians).
    fn tan(self) -> f32;
    /// Four-quadrant arctangent of `self / x`.
    fn atan2(self, x: f32) -> f32;
    /// Square root.
    fn sqrt(self) -> f32;
    /// `e^self`.
    fn exp(self) -> f32;
    /// Natural logarithm.
    fn ln(self) -> f32;
    /// Base-10 logarithm.
    fn log10(self) -> f32;
    /// `self^exponent`.
    fn powf(self, exponent: f32) -> f32;
    /// `self^exponent` for an integer exponent.
    fn powi(self, exponent: i32) -> f32;
    /// Largest integer not above `self`.
    fn floor(self) -> f32;
    /// Smallest integer not below `self`.
    fn ceil(self) -> f32;
    /// Nearest integer, halves away from zero.
    fn round(self) -> f32;
}

#[cfg(not(feature = "std"))]
impl F32Ext for f32 {
    fn sin(self) -> f32 {
        libm::sinf(self)
    }
    fn cos(self) -> f32 {
        libm::cosf(self)
    }
    fn tan(self) -> f32 {
        libm::tanf(self)
    }
    fn atan2(self, x: f32) -> f32 {
        libm::atan2f(self, x)
    }
    fn sqrt(self) -> f32 {
        libm::sqrtf(self)
    }
    fn exp(self) -> f32 {
        libm::expf(self)
    }
    fn ln(self) -> f32 {
        libm::logf(self)
    }
    fn log10(self) -> f32 {
        libm::log10f(self)
    }
    fn powf(self, exponent: f32) -> f32 {
        libm::powf(self, exponent)
    }
    fn powi(self, exponent: i32) -> f32 {
        libm::powf(self, exponent as f32)
    }
    fn floor(self) -> f32 {
        libm::floorf(self)
    }
    fn ceil(self) -> f32 {
        libm::ceilf(self)
    }
    fn round(self) -> f32 {
        libm::roundf(self)
    }
}
