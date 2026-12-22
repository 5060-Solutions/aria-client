//! Bidirectional 16 kHz PCM audio bridge for an active call.
//!
//! Apps attach their native audio engine (`cpal` on desktop, `AVAudioEngine`/`CallKit`
//! on iOS, `AAudio` on Android, or headless buffers/WAV in tests) to [`CallAudio`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aria_media::{AudioChunk, BRIDGE_UTTERANCE, CallMedia, MediaIn, MediaStats, Playout};
use tokio::sync::{mpsc, watch};

use crate::types::AudioCodec;

/// Sample rate of the [`CallAudio`] PCM interface (16 kHz).
pub const SAMPLE_RATE_HZ: u32 = aria_media::PIPELINE_RATE;
/// Samples per 20 ms PCM frame at [`SAMPLE_RATE_HZ`].
pub const FRAME_SAMPLES: usize = aria_media::FRAME_SAMPLES;
/// Frame duration in milliseconds.
pub const FRAME_MS: u32 = aria_media::FRAME_MS;

/// Inbound audio and media events delivered from the remote peer.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundAudio {
    /// Next 20 ms of 16 kHz mono linear PCM from the remote peer.
    Pcm16k(Box<[i16; FRAME_SAMPLES]>),
    /// Telephony DTMF digit received via RFC 4733 or in-band tone detection.
    Dtmf(char),
    /// No RTP packets received for `for_ms` milliseconds.
    SilenceTimeout {
        /// Elapsed milliseconds since the last RTP packet.
        for_ms: u32,
    },
}

/// Cloneable handle for pushing microphone audio and reading call media state.
#[derive(Clone)]
pub struct AudioSink {
    playout: Playout,
    muted: Arc<AtomicBool>,
    stats: watch::Receiver<MediaStats>,
}

impl AudioSink {
    /// Queues 16 kHz mono linear PCM frames for transmission to the remote peer.
    /// Does nothing while locally muted.
    pub fn send_pcm16k(&self, samples: &[i16]) {
        if self.muted.load(Ordering::Acquire) || samples.is_empty() {
            return;
        }
        self.playout
            .push(BRIDGE_UTTERANCE, AudioChunk::Pcm16k(samples.to_vec()));
    }

    /// Queues live microphone audio, never letting it lag: when more than `max_ms`
    /// waits to be sent, the oldest is dropped down to `keep_ms`. Does nothing while
    /// locally muted.
    pub fn send_live_pcm16k(&self, samples: &[i16], max_ms: u32, keep_ms: u32) {
        self.send_pcm16k(samples);
        let dropped = self.playout.trim_backlog(BRIDGE_UTTERANCE, max_ms, keep_ms);
        if dropped > 0 {
            tracing::debug!(dropped_ms = dropped, "microphone audio was late");
        }
    }

    /// Queues 8 kHz G.711 μ-law bytes for transmission to the remote peer.
    /// Does nothing while locally muted.
    pub fn send_mulaw8k(&self, bytes: &[u8]) {
        if self.muted.load(Ordering::Acquire) || bytes.is_empty() {
            return;
        }
        self.playout
            .push(BRIDGE_UTTERANCE, AudioChunk::Mulaw8k(bytes.to_vec()));
    }

    /// Mutes or unmutes outbound microphone audio.
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    /// Returns whether outbound microphone audio is muted.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    /// Latest RTP/SRTP and jitter statistics.
    #[must_use]
    pub fn stats(&self) -> MediaStats {
        self.stats.borrow().clone()
    }
}

/// Receiver and transmitter pair for one active call.
pub struct CallAudio {
    /// Inbound 20 ms PCM frames, DTMF events, and RTP silence notices.
    pub rx: mpsc::Receiver<InboundAudio>,
    /// Outbound audio sink and mute control.
    pub sink: AudioSink,
}

/// Owns the running [`CallMedia`] task and forwards inbound frames to [`CallAudio::rx`].
pub(crate) struct ActiveMedia {
    media: CallMedia,
    muted: Arc<AtomicBool>,
    forwarder: tokio::task::JoinHandle<()>,
}

impl ActiveMedia {
    /// Starts forwarding frames from `media` and returns `(Self, CallAudio)` for the caller.
    pub(crate) fn attach(
        mut media: CallMedia,
        muted: Arc<AtomicBool>,
        dtmf_tx: mpsc::UnboundedSender<char>,
    ) -> (Self, CallAudio) {
        let sink = AudioSink {
            playout: media.playout.clone(),
            muted: Arc::clone(&muted),
            stats: media.stats.clone(),
        };
        let (_dummy_tx, dummy_rx) = mpsc::channel(1);
        let mut frames = std::mem::replace(&mut media.frames, dummy_rx);
        let (tx, rx) = mpsc::channel(64);
        let forwarder = tokio::spawn(async move {
            while let Some(item) = frames.recv().await {
                let mapped = match item {
                    MediaIn::Frame(f) => InboundAudio::Pcm16k(f.pcm16k),
                    MediaIn::Dtmf(digit) => {
                        let _ = dtmf_tx.send(digit);
                        InboundAudio::Dtmf(digit)
                    }
                    MediaIn::NoRtp { for_ms } => InboundAudio::SilenceTimeout { for_ms },
                };
                let _ = tx.try_send(mapped);
            }
        });
        let handle = Self {
            media,
            muted,
            forwarder,
        };
        (handle, CallAudio { rx, sink })
    }

    /// The codec in use, and whether the media is encrypted.
    pub(crate) fn describe(&self) -> (AudioCodec, bool) {
        (self.media.codec().into(), self.media.is_encrypted())
    }

    pub(crate) fn send_dtmf(&self, digit: char) -> Result<(), aria_media::MediaError> {
        self.media.send_dtmf(digit)
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    pub(crate) async fn stop(self) {
        self.forwarder.abort();
        let _ = self.forwarder.await;
        self.media.stop().await;
    }
}
