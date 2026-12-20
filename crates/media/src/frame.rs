//! What the media path hands the voice service, 20 ms at a time.

use std::time::Instant;

/// Samples in one 20 ms frame at the pipeline's 16 kHz.
pub const FRAME_SAMPLES: usize = 320;
/// The pipeline's sample rate: what echo cancellation, the VAD and speech
/// recognition run at.
pub const PIPELINE_RATE: u32 = 16_000;
/// Frame duration.
pub const FRAME_MS: u32 = 20;

/// 20 ms of the caller, after echo cancellation, with what the media path
/// measured of it.
///
/// Stream every frame's [`Self::pcm16k`] to speech recognition, not only the
/// ones the VAD calls speech: it is chosen so that the caller is never
/// suppressed, so the onset of whatever they say is always in it.
#[derive(Debug, Clone, PartialEq)]
pub struct InFrame {
    /// The audio for speech recognition and barge-in, at 16 kHz: the echo
    /// canceller's output when that is known to keep the caller, otherwise
    /// the line as it arrived.
    pub pcm16k: Box<[i16; FRAME_SAMPLES]>,
    /// The same 20 ms as it arrived, before any processing, time-aligned
    /// with [`Self::pcm16k`].
    pub raw16k: Box<[i16; FRAME_SAMPLES]>,
    /// Whether [`Self::pcm16k`] is the echo canceller's output.
    pub cancelled: bool,
    /// The VAD's probability that this is speech (0 to 1).
    pub speech_prob: f32,
    /// The frame's level, dBFS.
    pub level_db: f32,
    /// The level the agent's own echo is expected at right now, dBFS: well
    /// below [`Self::level_db`] means the caller, not the echo.
    pub echo_return_db: f32,
    /// When the frame was complete.
    pub at: Instant,
}

/// What a call's media produces.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaIn {
    /// The next 20 ms of the caller.
    Frame(InFrame),
    /// A DTMF digit, from RFC 4733 or detected in-band, once per press.
    Dtmf(char),
    /// No RTP has arrived for this long. Repeats while it lasts.
    NoRtp {
        /// Milliseconds since the last packet.
        for_ms: u32,
    },
}

/// The RMS level of `pcm`, dBFS, floored at -96.
#[must_use]
pub fn level_db(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return -96.0;
    }
    let energy: f64 = pcm.iter().map(|s| f64::from(*s).powi(2)).sum();
    let rms = (energy / crate::num::count(pcm.len())).sqrt() / 32_768.0;
    crate::num::narrow((20.0 * rms.max(1e-12).log10()).max(-96.0))
}
