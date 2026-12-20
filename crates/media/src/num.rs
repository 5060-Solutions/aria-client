//! Checked numeric conversions for the signal processing, so no conversion
//! silently wraps.

use num_traits::ToPrimitive;

/// A sample value, rounded and clamped to the 16-bit range.
pub(crate) fn sample(x: f32) -> i16 {
    x.round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX))
        .to_i16()
        .unwrap_or(0)
}

/// A count as a float, for averages.
pub(crate) fn count(n: usize) -> f64 {
    n.to_f64().unwrap_or(f64::MAX)
}

/// A float as `f32`, saturating.
pub(crate) fn narrow(x: f64) -> f32 {
    x.to_f32()
        .unwrap_or(if x < 0.0 { f32::MIN } else { f32::MAX })
}

/// Milliseconds of audio in `samples` at `rate`, saturating.
pub(crate) fn millis(samples: u64, rate: u32) -> u32 {
    u32::try_from(samples.saturating_mul(1000) / u64::from(rate.max(1))).unwrap_or(u32::MAX)
}
