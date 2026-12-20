//! Barge-in: is the caller interrupting the agent?
//!
//! Sans-IO: fed frames and recognizer words, it says when to cut the agent
//! off. Barge-in fires while the agent is speaking when all of these hold:
//! the VAD has heard speech for at least 200 ms; that speech is at least
//! 6 dB above the expected echo; and either the recognizer has produced a
//! word that is not a backchannel, or the speech has gone on for 450 ms.
//!
//! A run of speech survives the short pauses between words (up to
//! [`BargeInConfig::gap_ms`]); the 200 ms counts speech frames, the 450 ms
//! counts time since the run began. Once the recognizer calls the run a
//! backchannel ("mm-hm"), only a later real word can fire it. A word that
//! arrives in the pause after a run long enough to count (recognition lags
//! the speech) still fires, for [`BargeInConfig::late_word_ms`].

use std::time::Instant;

use crate::frame::{FRAME_MS, InFrame};

/// The thresholds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BargeInConfig {
    /// Speech needed before anything fires, ms.
    pub min_speech_ms: u32,
    /// How far above the expected echo the caller must be, dB.
    pub margin_db: f32,
    /// Speech that fires without a recognized word, ms.
    pub sustained_ms: u32,
    /// The VAD probability that counts as speech.
    pub speech_prob: f32,
    /// A pause longer than this ends a run of speech, ms.
    pub gap_ms: u32,
    /// After a run long enough to count, a recognized word may still arrive this long
    /// into the pause (recognition lags the speech) and fire, ms. Speech after
    /// `gap_ms` starts a new run either way.
    pub late_word_ms: u32,
}

impl Default for BargeInConfig {
    fn default() -> Self {
        Self {
            min_speech_ms: 200,
            margin_db: 6.0,
            sustained_ms: 450,
            speech_prob: 0.5,
            gap_ms: 200,
            late_word_ms: 600,
        }
    }
}

/// Why barge-in fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BargeInCause {
    /// Speech plus a recognized word that was not a backchannel.
    Word,
    /// Speech long enough on its own.
    Sustained,
}

/// The caller interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BargeIn {
    /// When the interrupting speech began.
    pub speech_started: Instant,
    /// When the detector decided.
    pub at: Instant,
    /// Why.
    pub cause: BargeInCause,
}

/// The detector for one call.
#[derive(Debug, Clone)]
pub struct BargeInDetector {
    config: BargeInConfig,
    run_started: Option<Instant>,
    run_ms: u32,
    gap_ms: u32,
    words: u32,
    backchannel: bool,
    fired: bool,
}

impl BargeInDetector {
    /// A detector with these thresholds.
    #[must_use]
    pub fn new(config: BargeInConfig) -> Self {
        Self {
            config,
            run_started: None,
            run_ms: 0,
            gap_ms: 0,
            words: 0,
            backchannel: false,
            fired: false,
        }
    }

    fn end_run(&mut self) {
        self.run_started = None;
        self.run_ms = 0;
        self.gap_ms = 0;
        self.words = 0;
        self.backchannel = false;
    }

    /// Forget everything, for a new agent turn.
    pub fn reset(&mut self) {
        self.end_run();
        self.fired = false;
    }

    /// Feed the next frame, complete at `now`. Returns the barge-in once per
    /// agent turn; `agent_speaking` false re-arms it.
    pub fn on_frame(
        &mut self,
        frame: &InFrame,
        agent_speaking: bool,
        now: Instant,
    ) -> Option<BargeIn> {
        if !agent_speaking {
            self.reset();
            return None;
        }
        if self.fired {
            return None;
        }
        let speech = frame.speech_prob >= self.config.speech_prob
            && frame.level_db >= frame.echo_return_db + self.config.margin_db;
        if speech {
            if self.gap_ms > self.config.gap_ms {
                // Past the gap, only waiting for a late word: this is a new run.
                self.end_run();
            }
            self.run_started.get_or_insert(frame.at);
            self.run_ms += FRAME_MS;
            self.gap_ms = 0;
        } else if let Some(started) = self.run_started {
            self.gap_ms += FRAME_MS;
            let counts = self.run_ms >= self.config.min_speech_ms && !self.backchannel;
            let limit = if counts {
                self.config.late_word_ms.max(self.config.gap_ms)
            } else {
                self.config.gap_ms
            };
            if self.gap_ms > limit {
                self.end_run();
                return None;
            }
            // A recognized word lags the speech it came from: one that lands in the
            // pause right after a short answer ("yes") is still that run's word.
            if self.words == 0 || self.run_ms < self.config.min_speech_ms {
                return None;
            }
            self.fired = true;
            return Some(BargeIn {
                speech_started: started,
                at: now,
                cause: BargeInCause::Word,
            });
        }
        let started = self.run_started?;
        if self.run_ms < self.config.min_speech_ms {
            return None;
        }
        let lasted = now.saturating_duration_since(started).as_millis();
        let cause = if self.words > 0 {
            BargeInCause::Word
        } else if !self.backchannel && lasted >= u128::from(self.config.sustained_ms) {
            BargeInCause::Sustained
        } else {
            return None;
        };
        self.fired = true;
        Some(BargeIn {
            speech_started: started,
            at: now,
            cause,
        })
    }

    /// A word from the recognizer. Counts toward barge-in only during a run
    /// of speech, and only if it is not a backchannel.
    pub fn on_stt_word(&mut self, word: &str, is_backchannel: bool) {
        if self.run_started.is_none() || word.trim().is_empty() {
            return;
        }
        if is_backchannel {
            self.backchannel = true;
        } else {
            self.words += 1;
        }
    }
}

/// Words that mean "go on", not "stop".
const BACKCHANNELS: [&str; 18] = [
    "mm", "mmm", "mhm", "mm-hm", "mmhm", "hmm", "uh-huh", "uh", "huh", "yeah", "yes", "yep", "yup",
    "okay", "ok", "right", "sure", "alright",
];

/// Whether a final transcript is only a backchannel: one or two words, all
/// from the list ("mm-hm", "yeah", "okay", "right"...).
#[must_use]
pub fn is_backchannel(final_text: &str) -> bool {
    let cleaned: String = final_text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    (1..=2).contains(&words.len()) && words.iter().all(|w| BACKCHANNELS.contains(w))
}
