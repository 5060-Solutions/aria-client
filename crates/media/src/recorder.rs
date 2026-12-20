//! Mixed mono 8 kHz PCM call recorder, producing a browser-playable WAV.

use std::collections::VecDeque;

use crate::{AudioChunk, g711, wav};

/// Recorded sample rate (8 kHz: 16 KB/s in 16-bit PCM WAV).
pub const RECORD_RATE: u32 = 8_000;
/// Maximum recorded samples (30 minutes at 8 kHz).
const MAX_SAMPLES: usize = (RECORD_RATE as usize) * 60 * 30;
/// Maximum queued outbound samples (30 seconds at 8 kHz) before dropping oldest.
const MAX_OUTBOUND_QUEUE: usize = (RECORD_RATE as usize) * 30;

/// Records mixed inbound and outbound call audio at 8 kHz mono 16-bit PCM.
#[derive(Debug, Default)]
pub struct CallRecorder {
    enabled: bool,
    paused: bool,
    discarded: bool,
    samples: Vec<i16>,
    outbound: VecDeque<i16>,
}

impl CallRecorder {
    /// Creates a recorder (`enabled = true` when the venue chose `RecordingMode::Audio`).
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            paused: false,
            discarded: false,
            samples: Vec::new(),
            outbound: VecDeque::new(),
        }
    }

    /// Whether recording is currently active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && !self.discarded && !self.paused
    }

    /// Pauses recording (e.g. while bridged to a human) and clears unplayed outbound audio.
    pub fn pause(&mut self) {
        self.paused = true;
        self.outbound.clear();
    }

    /// Resumes recording after a pause.
    pub fn resume(&mut self) {
        self.paused = false;
    }

    /// Clears queued unplayed outbound audio (after barge-in / flush).
    pub fn flush_outbound(&mut self) {
        self.outbound.clear();
    }

    /// Discards all recorded audio and permanently stops recording for this call (opt-out).
    pub fn discard(&mut self) {
        self.discarded = true;
        self.enabled = false;
        self.samples.clear();
        self.outbound.clear();
    }

    /// Queues an outbound audio chunk (agent speech or canned prompt) to be mixed with
    /// incoming frames as they arrive.
    pub fn push_outbound(&mut self, chunk: &AudioChunk) {
        if !self.is_active() {
            return;
        }
        match chunk {
            AudioChunk::Mulaw8k(bytes) => {
                for b in bytes {
                    self.push_out_sample(g711::ulaw_decode(*b));
                }
            }
            AudioChunk::Pcm8k(pcm) => {
                for s in pcm {
                    self.push_out_sample(*s);
                }
            }
            AudioChunk::Pcm16k(pcm) => Self::downsample_push(&mut self.outbound, pcm, 2),
            AudioChunk::Pcm48k(pcm) => Self::downsample_push(&mut self.outbound, pcm, 6),
        }
    }

    fn downsample_push(outbound: &mut VecDeque<i16>, pcm: &[i16], factor: usize) {
        let denom = i32::try_from(factor).unwrap_or(1);
        for frame in pcm.chunks_exact(factor) {
            let sum: i32 = frame.iter().map(|s| i32::from(*s)).sum();
            let avg = i16::try_from(sum / denom).unwrap_or(0);
            if outbound.len() >= MAX_OUTBOUND_QUEUE {
                let _ = outbound.pop_front();
            }
            outbound.push_back(avg);
        }
    }

    fn push_out_sample(&mut self, sample: i16) {
        if self.outbound.len() >= MAX_OUTBOUND_QUEUE {
            let _ = self.outbound.pop_front();
        }
        self.outbound.push_back(sample);
    }

    /// Records one inbound 16 kHz PCM frame, downsampled to 8 kHz and mixed with any
    /// concurrently playing outbound audio.
    pub fn push_inbound_16k(&mut self, pcm16k: &[i16]) {
        if !self.is_active() || self.samples.len() >= MAX_SAMPLES {
            return;
        }
        let (pairs, _) = pcm16k.as_chunks::<2>();
        for pair in pairs {
            if self.samples.len() >= MAX_SAMPLES {
                break;
            }
            let inbound =
                i16::try_from(i32::midpoint(i32::from(pair[0]), i32::from(pair[1]))).unwrap_or(0);
            let outbound = self.outbound.pop_front().unwrap_or(0);
            self.samples.push(inbound.saturating_add(outbound));
        }
    }

    /// Encodes the recorded audio as a mono 8 kHz 16-bit PCM WAV file, or `None` if
    /// recording was disabled, discarded, or captured no samples.
    pub fn take_wav(&mut self) -> Option<Vec<u8>> {
        if !self.enabled || self.discarded || self.samples.is_empty() {
            self.samples.clear();
            self.outbound.clear();
            return None;
        }
        let samples = std::mem::take(&mut self.samples);
        self.outbound.clear();
        Some(wav::encode_pcm16(RECORD_RATE, &samples))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_inbound_and_outbound_into_valid_wav() {
        let mut rec = CallRecorder::new(true);
        rec.push_outbound(&AudioChunk::Pcm16k(vec![1000; 320]));
        rec.push_inbound_16k(&[500; 320]);
        let wav_bytes = rec.take_wav().unwrap();
        let parsed = wav::parse(&wav_bytes).unwrap();
        assert_eq!(parsed.rate, RECORD_RATE);
        assert_eq!(parsed.samples.len(), 160);
        assert!(parsed.samples.iter().all(|&s| s == 1500));
    }

    #[test]
    fn pause_and_discard_stop_recording() {
        let mut rec = CallRecorder::new(true);
        rec.push_inbound_16k(&[100; 320]);
        rec.pause();
        rec.push_inbound_16k(&[200; 320]);
        rec.resume();
        rec.push_inbound_16k(&[300; 320]);
        let wav_bytes = rec.take_wav().unwrap();
        let parsed = wav::parse(&wav_bytes).unwrap();
        assert_eq!(parsed.samples.len(), 320);
        assert_eq!(parsed.samples[0], 100);
        assert_eq!(parsed.samples[160], 300);

        let mut opted_out = CallRecorder::new(true);
        opted_out.push_inbound_16k(&[100; 320]);
        opted_out.discard();
        opted_out.push_inbound_16k(&[200; 320]);
        assert!(opted_out.take_wav().is_none());
    }
}
