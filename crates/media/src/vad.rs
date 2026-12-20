//! Voice activity detection: is this frame speech?
//!
//! The VAD only times barge-in and silence; the speech recognizer decides
//! when a turn ends.

use std::collections::VecDeque;

use crate::frame::level_db;

/// A voice activity detector over 16 kHz frames.
pub trait Vad: Send {
    /// The probability (0 to 1) that `pcm16k` is speech.
    fn speech_prob(&mut self, pcm16k: &[i16]) -> f32;
}

/// Frames of history the noise floor is taken from: 1.5 s.
const FLOOR_WINDOW: usize = 75;
/// Below this a frame is never speech, however quiet the line is.
const ABSOLUTE_FLOOR_DB: f32 = -55.0;
/// How far above the noise floor speech is centred, dB.
const SPEECH_MARGIN_DB: f32 = 10.0;

/// An energy VAD with an adaptive noise floor: the model-free fallback.
///
/// The floor is the 10th percentile of the last 1.5 s of frame levels, so the
/// pauses between words keep it at the line's noise while speech sits well
/// above it. Steady noise (traffic, a fan) becomes the floor within a few
/// frames.
#[derive(Debug, Clone, Default)]
pub struct EnergyVad {
    levels: VecDeque<f32>,
}

impl EnergyVad {
    /// A fresh detector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn floor(&self) -> f32 {
        let mut sorted: Vec<f32> = self.levels.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        sorted.get(sorted.len() / 10).copied().unwrap_or(-96.0)
    }
}

impl Vad for EnergyVad {
    fn speech_prob(&mut self, pcm16k: &[i16]) -> f32 {
        let level = level_db(pcm16k);
        self.levels.push_back(level);
        if self.levels.len() > FLOOR_WINDOW {
            self.levels.pop_front();
        }
        if level < ABSOLUTE_FLOOR_DB {
            return 0.0;
        }
        let snr = level - self.floor();
        1.0 / (1.0 + (-(snr - SPEECH_MARGIN_DB) / 2.0).exp())
    }
}
