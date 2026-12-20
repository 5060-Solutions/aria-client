//! Sample rate conversion between the codecs, the 16 kHz pipeline and the
//! speech providers' rates.
//!
//! A polyphase windowed-sinc FIR for rational ratios: streaming, with state
//! across calls, so 20 ms chunks join without clicks. It covers 8, 16, 24 and
//! 48 kHz in any direction.

use crate::MediaError;
use crate::num;

/// Taps per unit of the larger of the up and down factors. 48 gives a
/// transition band under a tenth of the lower Nyquist, and a Blackman window
/// keeps the stop band below -70 dB.
const TAPS_PER_FACTOR: usize = 48;

/// The rates this resampler converts between.
const RATES: [u32; 4] = [8000, 16_000, 24_000, 48_000];

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// A streaming resampler from one rate to another.
#[derive(Debug, Clone)]
pub struct Resampler {
    up: usize,
    down: usize,
    /// The filter split into `up` phases of `taps` coefficients each.
    phases: Vec<Vec<f32>>,
    taps: usize,
    /// The last `taps - 1` input samples (zeros at the start).
    history: Vec<f32>,
    /// Outputs produced so far.
    produced: u64,
    /// Inputs consumed so far.
    consumed: u64,
}

impl Resampler {
    /// A resampler from `from` Hz to `to` Hz.
    ///
    /// # Errors
    /// [`MediaError::UnsupportedRate`] unless both are 8, 16, 24 or 48 kHz.
    pub fn new(from: u32, to: u32) -> Result<Self, MediaError> {
        if !RATES.contains(&from) || !RATES.contains(&to) {
            return Err(MediaError::UnsupportedRate { from, to });
        }
        let g = gcd(from, to);
        let up = usize::try_from(to / g).map_err(|_| MediaError::UnsupportedRate { from, to })?;
        let down =
            usize::try_from(from / g).map_err(|_| MediaError::UnsupportedRate { from, to })?;
        if up == 1 && down == 1 {
            return Ok(Self {
                up,
                down,
                phases: vec![vec![1.0]],
                taps: 1,
                history: Vec::new(),
                produced: 0,
                consumed: 0,
            });
        }
        // An odd length keeps the filter's delay a whole number of samples.
        let length = TAPS_PER_FACTOR * up.max(down) + 1;
        let center = num::count(length - 1) / 2.0;
        // Cut off at 90% of the lower Nyquist, on the upsampled rate.
        let cutoff = 0.45 / num::count(up.max(down));
        let gain = num::count(up);
        let filter: Vec<f64> = (0..length)
            .map(|n| {
                let x = num::count(n) - center;
                let sinc = if x == 0.0 {
                    2.0 * cutoff
                } else {
                    (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
                };
                let phase = 2.0 * std::f64::consts::PI * num::count(n) / num::count(length - 1);
                let blackman = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
                sinc * blackman * gain
            })
            .collect();
        let taps = length.div_ceil(up);
        let phases = (0..up)
            .map(|p| {
                (0..taps)
                    .map(|k| filter.get(p + k * up).copied().map_or(0.0, num::narrow))
                    .collect()
            })
            .collect();
        Ok(Self {
            up,
            down,
            phases,
            taps,
            history: vec![0.0; taps - 1],
            produced: 0,
            consumed: 0,
        })
    }

    /// Convert the next chunk. Over a whole stream the output length is the
    /// input length times the ratio, rounded up.
    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        if self.up == 1 && self.down == 1 {
            return input.to_vec();
        }
        let mut buffer = std::mem::take(&mut self.history);
        buffer.extend(input.iter().map(|s| f32::from(*s)));
        let total = self.consumed + input.len() as u64;
        // The global input index of buffer[0]; negative for the zeros the
        // stream starts with.
        let first = i128::from(total) - i128::try_from(buffer.len()).unwrap_or(0);
        let (up, down) = (self.up as u64, self.down as u64);
        let mut out = Vec::with_capacity(input.len() * self.up / self.down + 1);
        loop {
            let position = self.produced * down;
            let index = position / up;
            if index >= total {
                break;
            }
            let phase = usize::try_from(position % up).unwrap_or(0);
            let newest = usize::try_from(i128::from(index) - first).unwrap_or(0);
            let mut acc = 0.0_f32;
            for (k, h) in self.phases[phase].iter().enumerate() {
                if let Some(x) = newest.checked_sub(k).and_then(|i| buffer.get(i)) {
                    acc += h * x;
                }
            }
            out.push(num::sample(acc));
            self.produced += 1;
        }
        self.consumed = total;
        let keep = self.taps - 1;
        let drop = buffer.len().saturating_sub(keep);
        buffer.drain(..drop);
        self.history = buffer;
        out
    }

    /// The filter delay, in output samples.
    #[must_use]
    pub fn delay(&self) -> usize {
        (TAPS_PER_FACTOR * self.up.max(self.down) / 2) / self.down
    }
}
