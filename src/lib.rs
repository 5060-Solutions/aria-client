//! Exportable Aria voice client core.
//!
//! [`AriaClient`] wraps `aria-sip` (TLS/TCP/UDP SIP signaling, digest auth, RFC 5626
//! outbound connections, blind/attended REFER, hold/resume, DTMF, and `X-Aria-*` flow
//! headers) and `aria-media` (SDES-SRTP, jitter buffer, codecs, echo cancellation)
//! behind an app-agnostic async API with a 16 kHz PCM audio bridge ([`CallAudio`]).
//!
//! Desktop softphones, mobile native bridges (`CallKit` / `ConnectionService`), staff
//! apps, CLI dialers, and test harnesses can embed the same client crate without tying
//! core signaling or media to any UI framework.

mod audio;
mod client;
mod external;
mod sdp;
mod types;

pub use aria_media::MediaStats;
pub use audio::{AudioSink, CallAudio, FRAME_MS, FRAME_SAMPLES, InboundAudio, SAMPLE_RATE_HZ};
pub use client::AriaClient;
pub use external::ExternalCall;
pub use types::{
    AccountSpec, Apm, AudioCodec, CallDirection, CallInfo, CallProgress, CallState, ClientConfig,
    ClientError, ClientEvent, EndReason, FlowInfo, ListenerSpec, MediaSecurity, PbxFlavor,
    RegistrationState, SipTransport,
};
