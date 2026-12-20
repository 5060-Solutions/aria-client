//! How the voice host runs media, and what a call reports.

use std::net::{IpAddr, SocketAddr};

use crate::{PortPool, SrtpPolicy};

/// The jitter buffer targets: the controller's call is 40 ms, between 20 and
/// 120, because the far end is a PBX one hop away and every millisecond here
/// is response time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitterTargets {
    /// Starting delay, ms.
    pub target_ms: u32,
    /// Least delay, ms.
    pub min_ms: u32,
    /// Most delay, ms.
    pub max_ms: u32,
}

impl Default for JitterTargets {
    fn default() -> Self {
        Self {
            target_ms: 40,
            min_ms: 20,
            max_ms: 120,
        }
    }
}

/// Echo cancellation and noise suppression on the inbound leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApmMode {
    /// None: the inbound audio is used as it arrives.
    Off,
    /// WebRTC APM per call: AEC3 against the agent's own audio, moderate
    /// noise suppression and a fixed 3 dB gain, at 16 kHz.
    #[default]
    TelephonyAgent,
}

/// The voice host's media settings.
#[derive(Debug, Clone)]
pub struct MediaConfig {
    /// The address put in SDP.
    pub public_ip: IpAddr,
    /// The RTP ports.
    pub ports: PortPool,
    /// The jitter buffer.
    pub jitter: JitterTargets,
    /// Echo cancellation.
    pub apm: ApmMode,
    /// Whether SRTP is required.
    pub srtp: SrtpPolicy,
}

/// One call's media counters.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaStats {
    /// RTP packets accepted.
    pub packets_in: u64,
    /// RTP packets sent.
    pub packets_out: u64,
    /// Packets concealed as lost.
    pub packets_lost: u64,
    /// Packets that failed SRTP authentication.
    pub dropped_unauthenticated: u64,
    /// SRTP replays dropped.
    pub dropped_replayed: u64,
    /// Packets from an untrusted source.
    pub dropped_source: u64,
    /// Malformed datagrams.
    pub dropped_malformed: u64,
    /// Observed jitter, ms.
    pub jitter_ms: f64,
    /// The jitter buffer's current delay, ms.
    pub jitter_delay_ms: u32,
    /// Packets in the jitter buffer.
    pub jitter_depth: usize,
    /// Where media is coming from, once learned.
    pub latched: Option<SocketAddr>,
    /// The echo canceller's echo return loss enhancement, dB.
    pub erle_db: Option<f64>,
    /// DTMF digits received.
    pub digits: u32,
    /// Inbound frames dropped because the consumer fell a second behind.
    pub frames_dropped: u64,
}
