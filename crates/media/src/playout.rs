//! The agent's outbound audio: a queue of utterances played 20 ms at a time,
//! which a barge-in flushes at once.
//!
//! The voice service pushes synthesized audio per utterance; the call's media
//! task pulls one frame every 20 ms. Both hold the same [`Playout`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::frame::{FRAME_SAMPLES, PIPELINE_RATE};
use crate::resample::Resampler;
use crate::{MediaError, g711, num, wav};

/// Audio to play, in one of the formats speech providers produce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioChunk {
    /// G.711 μ-law bytes at 8 kHz.
    Mulaw8k(Vec<u8>),
    /// Linear PCM at 8 kHz.
    Pcm8k(Vec<i16>),
    /// Linear PCM at 16 kHz.
    Pcm16k(Vec<i16>),
    /// Linear PCM at 48 kHz.
    Pcm48k(Vec<i16>),
}

/// The utterance id the in-agent bridge relays the other leg's audio under. A flush
/// drops what is queued of it but never marks it flushed: the relay goes on.
pub const BRIDGE_UTTERANCE: u64 = u64::MAX;

/// What a flush threw away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlushReport {
    /// The utterance that was playing, if one was.
    pub utterance: Option<u64>,
    /// How much of it the caller heard, ms.
    pub played_ms: u32,
    /// How much of it was still queued, ms.
    pub dropped_ms: u32,
}

/// One queued run of audio: an utterance, or a canned prompt (`None`).
#[derive(Debug)]
struct Segment {
    utterance: Option<u64>,
    samples: VecDeque<i16>,
}

#[derive(Debug, Default)]
struct State {
    queue: VecDeque<Segment>,
    /// Samples played per utterance.
    played: HashMap<u64, u64>,
    /// Utterances flushed: their late audio is dropped.
    flushed: HashSet<u64>,
    /// Utterances whose last audio has been pushed.
    finished: HashSet<u64>,
    /// Each utterance's resampler, keyed by its source rate.
    resamplers: HashMap<u64, (u32, Resampler)>,
    /// The utterance the last frame came from.
    current: Option<u64>,
}

/// The outbound queue for one call. Clones share it.
#[derive(Debug, Clone, Default)]
pub struct Playout {
    state: Arc<Mutex<State>>,
}

fn to_pipeline(
    resamplers: &mut HashMap<u64, (u32, Resampler)>,
    utterance: Option<u64>,
    chunk: AudioChunk,
) -> Vec<i16> {
    let (rate, pcm) = match chunk {
        AudioChunk::Mulaw8k(bytes) => (8000, bytes.into_iter().map(g711::ulaw_decode).collect()),
        AudioChunk::Pcm8k(pcm) => (8000, pcm),
        AudioChunk::Pcm16k(pcm) => return pcm,
        AudioChunk::Pcm48k(pcm) => (48_000, pcm),
    };
    let fresh = || Resampler::new(rate, PIPELINE_RATE).ok();
    match utterance {
        Some(id) => {
            if resamplers.get(&id).is_none_or(|(r, _)| *r != rate)
                && let Some(r) = fresh()
            {
                resamplers.insert(id, (rate, r));
            }
            resamplers
                .get_mut(&id)
                .map_or_default(|(_, r)| r.process(&pcm))
        }
        None => fresh().map_or_default(|mut r| r.process(&pcm)),
    }
}

/// Drops `id`'s late audio from now on; never the bridge's relay.
fn mark_flushed(state: &mut State, id: u64) {
    if id != BRIDGE_UTTERANCE {
        state.flushed.insert(id);
        state.resamplers.remove(&id);
    }
}

impl Playout {
    /// An empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue audio for `utterance`, after anything already queued. Audio for
    /// an utterance that was flushed is dropped.
    pub fn push(&self, utterance: u64, audio: AudioChunk) {
        let mut state = self.lock();
        if state.flushed.contains(&utterance) {
            return;
        }
        let pcm = to_pipeline(&mut state.resamplers, Some(utterance), audio);
        match state.queue.back_mut() {
            Some(segment) if segment.utterance == Some(utterance) => segment.samples.extend(pcm),
            _ => state.queue.push_back(Segment {
                utterance: Some(utterance),
                samples: pcm.into(),
            }),
        }
    }

    /// Drop the oldest audio queued for `utterance` down to `keep_ms`, if more than
    /// `max_ms` waits. For live audio: a microphone that delivered a burst after a
    /// stall would otherwise be heard that much later for the rest of the call.
    /// Returns how much was dropped, ms.
    #[must_use]
    pub fn trim_backlog(&self, utterance: u64, max_ms: u32, keep_ms: u32) -> u32 {
        let samples = |ms: u32| {
            usize::try_from(u64::from(ms) * u64::from(PIPELINE_RATE) / 1_000).unwrap_or(usize::MAX)
        };
        let mut state = self.lock();
        let queued: usize = state
            .queue
            .iter()
            .filter(|s| s.utterance == Some(utterance))
            .map(|s| s.samples.len())
            .sum();
        if queued <= samples(max_ms) {
            return 0;
        }
        let excess = queued.saturating_sub(samples(keep_ms));
        let mut left = excess;
        for segment in state
            .queue
            .iter_mut()
            .filter(|s| s.utterance == Some(utterance))
        {
            let take = left.min(segment.samples.len());
            segment.samples.drain(..take);
            left -= take;
        }
        state
            .queue
            .retain(|s| s.utterance != Some(utterance) || !s.samples.is_empty());
        num::millis(excess as u64, PIPELINE_RATE)
    }

    /// Mark `utterance` complete, so its last partial frame is padded and
    /// played rather than held for more.
    pub fn finish(&self, utterance: u64) {
        self.lock().finished.insert(utterance);
    }

    /// Drop everything queued, now. The next frame is silence, so the caller
    /// hears at most the frame already sent.
    #[must_use = "the report says what the caller heard"]
    pub fn flush(&self) -> FlushReport {
        let mut state = self.lock();
        let playing = state
            .queue
            .front()
            .and_then(|s| s.utterance)
            .or(state.current);
        let mut dropped = 0u64;
        for segment in std::mem::take(&mut state.queue) {
            if let Some(id) = segment.utterance {
                if Some(id) == playing {
                    dropped += segment.samples.len() as u64;
                }
                mark_flushed(&mut state, id);
            }
        }
        if let Some(id) = playing {
            mark_flushed(&mut state, id);
        }
        let played = playing
            .and_then(|id| state.played.get(&id).copied())
            .unwrap_or(0);
        FlushReport {
            utterance: playing,
            played_ms: num::millis(played, PIPELINE_RATE),
            dropped_ms: num::millis(dropped, PIPELINE_RATE),
        }
    }

    /// Ends `utterance` at `at_ms` of it (a word boundary): what is queued past it is
    /// dropped, and so is its late audio; other utterances keep their place. A
    /// boundary already played past drops only what is left.
    pub fn trim(&self, utterance: u64, at_ms: u32) {
        if utterance == BRIDGE_UTTERANCE {
            return;
        }
        let mut state = self.lock();
        let played = state.played.get(&utterance).copied().unwrap_or(0);
        let end = u64::from(at_ms) * u64::from(PIPELINE_RATE) / 1_000;
        let mut keep = usize::try_from(end.saturating_sub(played)).unwrap_or(usize::MAX);
        for segment in state
            .queue
            .iter_mut()
            .filter(|s| s.utterance == Some(utterance))
        {
            let k = keep.min(segment.samples.len());
            segment.samples.truncate(k);
            keep -= k;
        }
        state
            .queue
            .retain(|s| s.utterance != Some(utterance) || !s.samples.is_empty());
        state.finished.insert(utterance);
        state.flushed.insert(utterance);
        state.resamplers.remove(&utterance);
    }

    /// How much of `utterance` has been played, ms.
    #[must_use]
    pub fn played_ms(&self, utterance: u64) -> u32 {
        let played = self.lock().played.get(&utterance).copied().unwrap_or(0);
        num::millis(played, PIPELINE_RATE)
    }

    /// Whether there is audio queued.
    #[must_use]
    pub fn is_speaking(&self) -> bool {
        self.lock().queue.iter().any(|s| !s.samples.is_empty())
    }

    /// Queue a canned prompt (a WAV file: μ-law, A-law or 16-bit PCM at a
    /// supported rate), which needs no speech synthesis.
    ///
    /// # Errors
    /// [`MediaError::Wav`] or [`MediaError::UnsupportedRate`] for a file it
    /// cannot play.
    pub fn play_canned(&self, wav: &[u8]) -> Result<(), MediaError> {
        let parsed = wav::parse(wav)?;
        let pcm = if parsed.rate == PIPELINE_RATE {
            parsed.samples
        } else {
            Resampler::new(parsed.rate, PIPELINE_RATE)?.process(&parsed.samples)
        };
        self.lock().queue.push_back(Segment {
            utterance: None,
            samples: pcm.into(),
        });
        Ok(())
    }

    /// The next 20 ms to send, or `None` when there is nothing to play.
    ///
    /// The call's media task calls this every 20 ms.
    #[must_use]
    pub fn next_frame(&self) -> Option<[i16; FRAME_SAMPLES]> {
        let mut state = self.lock();
        let state = &mut *state;
        let mut frame = [0i16; FRAME_SAMPLES];
        let mut filled = 0;
        while filled < FRAME_SAMPLES {
            let more_queued = state.queue.len() > 1;
            let Some(segment) = state.queue.front_mut() else {
                break;
            };
            let complete = segment
                .utterance
                .is_none_or(|id| state.finished.contains(&id));
            if segment.samples.len() < FRAME_SAMPLES - filled
                && !complete
                && !more_queued
                && filled == 0
            {
                // Still streaming: wait for the rest rather than play a stub.
                return None;
            }
            let take = segment.samples.len().min(FRAME_SAMPLES - filled);
            for (slot, sample) in frame[filled..filled + take]
                .iter_mut()
                .zip(segment.samples.drain(..take))
            {
                *slot = sample;
            }
            filled += take;
            if let Some(id) = segment.utterance {
                *state.played.entry(id).or_default() += take as u64;
            }
            state.current = segment.utterance;
            if segment.samples.is_empty() {
                state.queue.pop_front();
                // An utterance's partial frame is padded, not joined to the
                // next one.
                if filled > 0 {
                    break;
                }
            }
        }
        (filled > 0).then_some(frame)
    }
}
