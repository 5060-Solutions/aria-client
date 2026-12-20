//! Call media for Regular's voice agent.
//!
//! The sans-IO parts are always built: SDP offer and answer with SDES keys
//! ([`answer_sdp`], [`offer_sdp`], [`accept_answer`]), the outbound
//! [`Playout`] queue, [`Resampler`], the [`EnergyVad`], the
//! [`EchoReturnEstimator`], the [`BargeInDetector`], in-band [`dtmf`],
//! G.711 and WAV for prompts, and the [`PortPool`].
//!
//! The media path itself (`start`, `CallMedia`: RTP and SRTP, jitter, codecs,
//! RFC 4733 and echo cancellation, one tokio task per call) runs on
//! rtp-engine's headless stream, behind the `engine` feature.
//!
//! Everything runs at 16 kHz in 20 ms frames between the codec and the
//! speech providers.

#[cfg(feature = "engine")]
mod aec;
mod bargein;
mod codec;
mod config;
pub mod dtmf;
mod echo;
mod error;
mod frame;
pub mod g711;
mod num;
mod playout;
mod ports;
mod recorder;
mod resample;
mod sdp;
#[cfg(feature = "engine")]
mod session;
mod vad;
pub mod wav;

pub use bargein::{BargeIn, BargeInCause, BargeInConfig, BargeInDetector, is_backchannel};
pub use codec::Codec;
pub use config::{ApmMode, JitterTargets, MediaConfig, MediaStats};
pub use echo::{EchoPathTracker, EchoReturnEstimator, EchoView};
pub use error::MediaError;
pub use frame::{FRAME_MS, FRAME_SAMPLES, InFrame, MediaIn, PIPELINE_RATE, level_db};
pub use playout::{AudioChunk, BRIDGE_UTTERANCE, FlushReport, Playout};
pub use ports::{DEFAULT_PORTS, PortLease, PortPool};
pub use recorder::CallRecorder;
pub use resample::Resampler;
pub use sdp::{
    KeyMaterial, LocalMedia, Negotiated, PendingOffer, SdpError, SrtpKeys, SrtpPolicy,
    accept_answer, answer_sdp, offer_sdp,
};
pub use vad::{EnergyVad, Vad};

#[cfg(feature = "engine")]
pub use aec::{Cleaned, EchoCanceller};
#[cfg(feature = "engine")]
pub use session::{CallMedia, start};
