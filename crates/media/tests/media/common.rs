//! Fixture loading and signal helpers.

use aria_media::wav;
use num_traits::ToPrimitive;

/// `x` as a sample, rounded and clamped.
pub fn sample(x: f32) -> i16 {
    x.round().clamp(-32768.0, 32767.0).to_i16().unwrap_or(0)
}

/// `n` as a float.
pub fn float(n: usize) -> f32 {
    n.to_f32().unwrap_or(f32::MAX)
}

/// A 16 kHz fixture from `tests/fixtures/audio`.
pub fn fixture(name: &str) -> Option<Vec<i16>> {
    let path = format!(
        "{}/tests/fixtures/audio/{name}.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let parsed = wav::parse(&std::fs::read(path).ok()?).ok()?;
    (parsed.rate == 16_000).then_some(parsed.samples)
}

/// `samples` scaled by `db`.
pub fn gain(samples: &[i16], db: f32) -> Vec<i16> {
    let g = 10f32.powf(db / 20.0);
    samples.iter().map(|s| sample(f32::from(*s) * g)).collect()
}

/// Deterministic noise at about `db` dBFS RMS, low-passed a little so it is
/// more like traffic than hiss.
pub fn noise(len: usize, db: f32, seed: u32) -> Vec<i16> {
    let mut x = seed.max(1);
    let mut last = 0.0_f32;
    let amplitude = 32768.0 * 10f32.powf(db / 20.0) * 2.4;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let white = f32::from(u16::try_from(x >> 16).unwrap_or(0)) / 32_768.0 - 1.0;
            last = 0.7 * last + 0.3 * white;
            sample(last * amplitude)
        })
        .collect()
}

/// `a + b`, sample by sample, as long as the longer.
pub fn mix(a: &[i16], b: &[i16]) -> Vec<i16> {
    (0..a.len().max(b.len()))
        .map(|i| {
            let sum = i32::from(*a.get(i).unwrap_or(&0)) + i32::from(*b.get(i).unwrap_or(&0));
            i16::try_from(sum.clamp(-32768, 32767)).unwrap_or(0)
        })
        .collect()
}

/// `samples` delayed by `n` samples of silence.
pub fn delayed(samples: &[i16], n: usize) -> Vec<i16> {
    let mut out = vec![0; n];
    out.extend_from_slice(samples);
    out
}

/// Index of the first sample of the first 20 ms frame above -45 dBFS.
pub fn onset(samples: &[i16]) -> Option<usize> {
    samples
        .chunks(320)
        .position(|frame| aria_media::level_db(frame) > -45.0)
        .map(|frame| frame * 320)
}
