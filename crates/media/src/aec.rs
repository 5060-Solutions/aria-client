//! Echo cancellation for one call: WebRTC APM through rtp-engine, with the
//! agent's own outbound audio as the reference, at 16 kHz.
//!
//! # The caller is never suppressed
//!
//! AEC3 removes echo well, but it also removes the caller when it is unsure:
//! on a line with no echo at all, while it converges, and in double-talk it
//! cut the first half second of a caller talking over the agent by 30 to 80
//! dB. Speech recognition and barge-in must never lose that. So every frame,
//! the canceller's output is checked against the raw line, and the raw line
//! is used instead whenever the output cannot be trusted to hold the caller:
//!
//! - until the line is known to carry echo at all (and always on a line that
//!   does not), since there is nothing to cancel;
//! - whenever the raw line holds near-end speech, clearly above the echo the
//!   [`EchoPathTracker`] expects and above line noise (-55 dBFS), and the
//!   output has lost more than 6 dB of
//!   it: over-suppression. The raw line is then kept for 200 ms more, so a
//!   word is not chopped.
//!
//! The tracker learns the echo by correlation with the agent's own audio,
//! so the caller talking, from the first second of the call, cannot teach it
//! that the echo is louder than it is.

use std::collections::VecDeque;
use std::sync::Arc;

use rtp_engine::audio_proc::{CapturePath, RenderPath, VoiceProcessor, VoiceProcessorConfig};

use crate::frame::{FRAME_SAMPLES, PIPELINE_RATE};
use crate::{ApmMode, EchoPathTracker, level_db, num};

/// Nothing quieter than this counts as a caller, dBFS (the VAD's floor):
/// line noise in the agent's pauses is not a caller, and losing it to noise
/// suppression is the point.
const NEAR_END_FLOOR_DB: f32 = -55.0;
/// Over-suppression needs near-end this far above the residual echo, dB.
const OVER_SUPPRESSION_DB: f32 = 12.0;
/// And at least this share of the raw line, dB: a caller is a real part of
/// it (a quiet one under the echo is about -8 dB), where the shadow model's
/// error on pure echo is -15 dB or less.
const OVER_SUPPRESSION_SHARE_DB: f32 = -10.0;
/// And this loud, dBFS.
const OVER_SUPPRESSION_FLOOR_DB: f32 = -45.0;
/// Raw this far above the expected echo is a caller, dB: switch at once.
const ABOVE_ECHO_DB: f32 = 3.0;
/// Below that (a caller quieter than the echo), the model's evidence must
/// hold this many frames running (100 ms): its misses on pure echo, at the
/// agent's word onsets, last one to four.
const QUIET_PERSIST_FRAMES: u32 = 5;
/// AEC3 has converged once it reports this much echo return loss
/// enhancement, dB.
const CONVERGED_ERLE_DB: f64 = 6.0;
/// The output may lose this much of the near-end before it is
/// over-suppressing, dB. Small: while the caller talks, a little echo leaking
/// to recognition is far better than a word lost.
const MAX_LOSS_DB: f32 = 3.0;
/// An echo delay that moves more than this is a new echo path, ms.
const PATH_MOVED_MS: u32 = 5;
/// Frames the raw line is kept after over-suppression: 200 ms.
const HANGOVER_FRAMES: u32 = 10;

/// One 20 ms frame of the caller, as cleaned.
#[derive(Debug, Clone, PartialEq)]
pub struct Cleaned {
    /// What speech recognition and barge-in get.
    pub stt: Box<[i16; FRAME_SAMPLES]>,
    /// The same 20 ms as it arrived, before cancellation, time-aligned.
    pub raw: Box<[i16; FRAME_SAMPLES]>,
    /// The caller's evidence for barge-in, dBFS: what of the raw line the
    /// echo model does not explain (floored at -55 dBFS).
    pub level_db: f32,
    /// The echo a canceller would leave in this frame, dBFS (floored the same
    /// way): barge-in needs [`Self::level_db`] well above it.
    pub echo_return_db: f32,
    /// Whether [`Self::stt`] is the canceller's output (false: the raw line).
    pub cancelled: bool,
}

/// One call's echo canceller. Every call has its own: nothing is shared
/// between calls, so one call's echo path never shapes another's audio.
#[derive(Debug)]
pub struct EchoCanceller {
    processor: Arc<VoiceProcessor>,
    capture: CapturePath,
    render: RenderPath,
    /// The echo path, learned from the raw line.
    tracker: EchoPathTracker,

    /// Frames left to keep the raw line after over-suppression.
    hangover: u32,
    /// Whether AEC3 has converged on the current echo path.
    converged: bool,
    /// Consecutive frames of the model's near-end evidence.
    evidence_run: u32,
    /// The echo delay it converged on.
    converged_delay: Option<u32>,
    /// Raw input not yet matched to processed output (the canceller holds
    /// back up to 10 ms), so the two stay sample-aligned.
    pending: VecDeque<i16>,
    /// Aligned raw and processed audio not yet a whole frame.
    raw_out: VecDeque<i16>,
    processed_out: VecDeque<i16>,
}

fn to_f32(pcm: &[i16]) -> Vec<f32> {
    pcm.iter().map(|s| f32::from(*s) / 32_768.0).collect()
}

fn frame_of(samples: &mut VecDeque<i16>) -> Box<[i16; FRAME_SAMPLES]> {
    let mut frame = Box::new([0i16; FRAME_SAMPLES]);
    for (slot, sample) in frame.iter_mut().zip(samples.drain(..FRAME_SAMPLES)) {
        *slot = sample;
    }
    frame
}

impl EchoCanceller {
    /// A canceller in `mode` ([`ApmMode::Off`] passes audio through).
    #[must_use]
    pub fn new(mode: ApmMode) -> Self {
        let processor = match mode {
            ApmMode::Off => VoiceProcessor::disabled(),
            ApmMode::TelephonyAgent => VoiceProcessor::new(VoiceProcessorConfig::telephony_agent()),
        };
        Self {
            capture: processor.capture_path(PIPELINE_RATE),
            render: processor.render_path(PIPELINE_RATE),
            processor,
            tracker: EchoPathTracker::new(),
            hangover: 0,
            converged: false,
            evidence_run: 0,
            converged_delay: None,
            pending: VecDeque::new(),
            raw_out: VecDeque::new(),
            processed_out: VecDeque::new(),
        }
    }

    /// Whether cancellation is running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.processor.is_active()
    }

    /// Show the canceller what the agent is playing (16 kHz). Call it for
    /// every outbound frame, silent ones included.
    pub fn render(&mut self, pcm16k: &[i16]) {
        self.render.analyze(&to_f32(pcm16k));
        self.tracker.render(pcm16k);
    }

    /// Clean inbound 16 kHz audio, returning each 20 ms frame it completes
    /// (the canceller works in 10 ms frames and holds back up to one, so a
    /// call can complete none or two).
    pub fn capture(&mut self, pcm16k: &[i16]) -> Vec<Cleaned> {
        self.pending.extend(pcm16k);
        let input = to_f32(pcm16k);
        let processed = self.capture.process(&input);
        let take = processed.len().min(self.pending.len());
        self.raw_out.extend(self.pending.drain(..take));
        self.processed_out
            .extend(processed.iter().map(|s| num::sample(s * 32_768.0)));

        let mut frames = Vec::new();
        while self.raw_out.len() >= FRAME_SAMPLES && self.processed_out.len() >= FRAME_SAMPLES {
            let raw = frame_of(&mut self.raw_out);
            let processed = frame_of(&mut self.processed_out);
            frames.push(self.choose(raw, processed));
        }
        frames
    }

    /// Decide what STT gets for one aligned frame.
    fn choose(
        &mut self,
        raw: Box<[i16; FRAME_SAMPLES]>,
        processed: Box<[i16; FRAME_SAMPLES]>,
    ) -> Cleaned {
        let out_db = level_db(&processed[..]);
        let view = self.tracker.observe(&raw[..]);
        // The caller's share of the raw line, by the tracker's own echo model,
        // against the echo a canceller would leave; nothing below the floor
        // counts.
        let near_db = view.near_db.max(NEAR_END_FLOOR_DB);
        let residual_db = view.residual_db.max(NEAR_END_FLOOR_DB);

        // AEC3 suppresses hardest while it converges, so its output is not
        // used until it says it has, and again after the echo path moves.
        let delay = self.tracker.delay_ms();
        if self.converged
            && let (Some(now), Some(then)) = (delay, self.converged_delay)
            && now.abs_diff(then) > PATH_MOVED_MS
        {
            self.converged = false;
        }
        if !self.converged
            && self
                .processor
                .stats()
                .echo_return_loss_enhancement_db
                .is_some_and(|erle| erle >= CONVERGED_ERLE_DB)
        {
            self.converged = true;
            self.converged_delay = delay;
        }
        let trusted =
            self.processor.is_active() && view.echo_present == Some(true) && self.converged;
        let raw_db = level_db(&raw[..]);
        let evidence = trusted
            && near_db >= OVER_SUPPRESSION_FLOOR_DB
            && near_db >= raw_db + OVER_SUPPRESSION_SHARE_DB
            && near_db >= residual_db + OVER_SUPPRESSION_DB;
        self.evidence_run = if evidence { self.evidence_run + 1 } else { 0 };
        let caller_above_echo = raw_db >= view.echo_high_db + ABOVE_ECHO_DB;
        if evidence
            && out_db < near_db - MAX_LOSS_DB
            && (caller_above_echo || self.evidence_run >= QUIET_PERSIST_FRAMES)
        {
            self.hangover = HANGOVER_FRAMES;
        }
        let use_raw = !trusted || self.hangover > 0;
        self.hangover = self.hangover.saturating_sub(1);
        let stt = if use_raw { raw.clone() } else { processed };
        Cleaned {
            stt,
            raw,
            level_db: near_db,
            echo_return_db: residual_db,
            cancelled: !use_raw,
        }
    }

    /// Whether the line is known to carry no echo, so the raw line is used.
    #[must_use]
    pub fn bypassed(&self) -> bool {
        self.tracker.echo_present() == Some(false)
    }

    /// The canceller's echo return loss enhancement, dB, once it has one.
    #[must_use]
    pub fn erle_db(&self) -> Option<f64> {
        self.processor.stats().echo_return_loss_enhancement_db
    }
}
