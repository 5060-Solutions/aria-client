//! Public data types, configuration, events, and errors for [`crate::AriaClient`].

use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// PBX behavior preset for an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PbxFlavor {
    /// Aria Cloud PBX (`X-Aria-*` flow headers on verified TLS legs, Aria transfer conventions).
    #[default]
    Aria,
    /// Any standard RFC 3261 SIP PBX (Asterisk, `FreeSWITCH`, 3CX, etc.).
    Generic,
}

impl From<PbxFlavor> for aria_sip::PbxKind {
    fn from(value: PbxFlavor) -> Self {
        match value {
            PbxFlavor::Aria => Self::Aria,
            PbxFlavor::Generic => Self::Generic,
        }
    }
}

/// SIP signaling transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SipTransport {
    /// SIP over TLS (`sips:`).
    #[default]
    Tls,
    /// SIP over TCP.
    Tcp,
    /// SIP over UDP.
    Udp,
}

impl From<SipTransport> for aria_sip::Transport {
    fn from(value: SipTransport) -> Self {
        match value {
            SipTransport::Tls => Self::Tls,
            SipTransport::Tcp => Self::Tcp,
            SipTransport::Udp => Self::Udp,
        }
    }
}

/// SRTP policy for calls placed or answered by the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaSecurity {
    /// Refuse calls without SDES-SRTP keys (recommended for TLS accounts).
    #[default]
    Required,
    /// Accept SRTP if offered, or plain RTP if not. Calls placed offer plain RTP.
    Optional,
    /// Encrypt whenever the far end can: calls placed offer SRTP keys beside plain
    /// RTP. Over signaling that would show the keys (UDP, TCP) this is `Optional`.
    Preferred,
}

impl From<MediaSecurity> for aria_media::SrtpPolicy {
    fn from(value: MediaSecurity) -> Self {
        match value {
            MediaSecurity::Required => Self::Required,
            MediaSecurity::Optional => Self::Optional,
            MediaSecurity::Preferred => Self::Preferred,
        }
    }
}

/// Acoustic echo cancellation and noise suppression mode on inbound media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Apm {
    /// Leave off when the OS hardware audio stack (e.g. iOS `CallKit` / Android) already runs AEC.
    #[default]
    Off,
    /// Run WebRTC AEC3 + noise suppression inside `aria-media` (useful for desktop/raw streams).
    Client,
}

impl From<Apm> for aria_media::ApmMode {
    fn from(value: Apm) -> Self {
        match value {
            Apm::Off => Self::Off,
            Apm::Client => Self::TelephonyAgent,
        }
    }
}

/// Optional SIP socket listener configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenerSpec {
    /// Transport protocol.
    pub transport: SipTransport,
    /// Local address (`port = 0` picks an ephemeral port).
    pub addr: SocketAddr,
}

/// Configuration for [`crate::AriaClient::start`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConfig {
    /// SIP `User-Agent` header value.
    pub user_agent: String,
    /// Optional explicit IP advertised in SDP (`None` picks a local interface IP).
    pub media_ip: Option<IpAddr>,
    /// Inclusive UDP RTP/RTCP port range.
    pub rtp_ports: (u16, u16),
    /// Media encryption requirement.
    pub srtp: MediaSecurity,
    /// Echo cancellation mode inside `aria-media`.
    pub apm: Apm,
    /// Local SIP listeners (leave empty for outbound TLS-only client accounts).
    pub listeners: Vec<ListenerSpec>,
    /// Registration/keepalive interval in seconds (`0` uses stack default).
    pub keepalive_secs: u64,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            user_agent: format!("aria-client/{}", env!("CARGO_PKG_VERSION")),
            media_ip: None,
            rtp_ports: (40_000, 40_999),
            srtp: MediaSecurity::Required,
            apm: Apm::Off,
            listeners: Vec::new(),
            keepalive_secs: 25,
        }
    }
}

/// SIP account registration parameters. `Debug` redacts `password`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSpec {
    /// Human-readable label or venue identifier for logs.
    pub label: String,
    /// Registrar URI (e.g. `sips:venue.ariaroute.com`).
    pub registrar: String,
    /// Optional outbound proxy URI (e.g. `sips:sip.ariaroute.com:5061`).
    pub outbound_proxy: Option<String>,
    /// Extension / SIP username.
    pub user: String,
    /// SIP password / secret.
    pub password: String,
    /// Transport used to reach the registrar or proxy.
    pub transport: SipTransport,
    /// PBX preset.
    pub pbx: PbxFlavor,
    /// Registration expiry in seconds.
    pub expires_secs: u32,
    /// Optional PEM CA certificate(s) trusting a private-CA PBX.
    pub ca_pem: Option<String>,
    /// Trusted source CIDRs for non-TLS transports.
    pub trusted_sources: Vec<String>,
}

impl fmt::Debug for AccountSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountSpec")
            .field("label", &self.label)
            .field("registrar", &self.registrar)
            .field("outbound_proxy", &self.outbound_proxy)
            .field("user", &self.user)
            .field("password", &"[REDACTED]")
            .field("transport", &self.transport)
            .field("pbx", &self.pbx)
            .field("expires_secs", &self.expires_secs)
            .finish_non_exhaustive()
    }
}

/// Registration status for an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationState {
    /// Registering with the PBX.
    Registering,
    /// Registered until `expires_secs`.
    Registered {
        /// Granted registration lifetime in seconds.
        expires_secs: u32,
    },
    /// Registration failed (`reason` summarizes why without secrets).
    Failed {
        /// Failure category (`auth_rejected`, `rejected:NNN`, `timeout`, `transport`, `bad_config`).
        reason: String,
    },
    /// Account unregistered and removed.
    Unregistered,
}

/// The audio codec of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioCodec {
    /// Opus, 48 kHz.
    Opus,
    /// G.722, 16 kHz.
    G722,
    /// G.711 μ-law, 8 kHz.
    Pcmu,
    /// G.711 A-law, 8 kHz.
    Pcma,
    /// G.729, 8 kHz (never negotiated today).
    G729,
}

impl From<aria_media::Codec> for AudioCodec {
    fn from(value: aria_media::Codec) -> Self {
        match value {
            aria_media::Codec::Opus => Self::Opus,
            aria_media::Codec::G722 => Self::G722,
            aria_media::Codec::Pcmu => Self::Pcmu,
            aria_media::Codec::Pcma => Self::Pcma,
            aria_media::Codec::G729 => Self::G729,
        }
    }
}

/// What is known of a call placed here before it is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallProgress {
    /// Nothing yet, or the call is past this.
    #[default]
    None,
    /// The far end rings and sends no audio meanwhile: the app plays its own ringback.
    Ringing,
    /// The far end already sends audio (its own ringback, an announcement).
    /// [`crate::AriaClient::take_audio`] has it; the microphone stays closed until the
    /// call is answered.
    EarlyMedia,
}

/// Call direction relative to this client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    /// Call received from the PBX.
    Inbound,
    /// Call placed by this client.
    Outbound,
}

/// Call lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    /// Outbound INVITE sent; awaiting 200 OK.
    Dialing,
    /// Inbound INVITE received; awaiting local `answer` or `decline`.
    Incoming,
    /// Established and exchanging audio.
    Active,
    /// Held locally (`sendonly`) or by remote (`recvonly`/`inactive`).
    Held,
    /// Call terminated.
    Ended,
}

/// Why a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// Remote party sent BYE.
    RemoteHangup,
    /// Local user hung up or declined.
    LocalHangup,
    /// Remote rejected the INVITE.
    Rejected {
        /// SIP final status code.
        status: u16,
    },
    /// Request timed out.
    Timeout,
    /// 200 OK was never `ACKed`.
    AckTimeout,
    /// RFC 4028 session timer expired.
    SessionExpired,
    /// Call transferred via REFER.
    Transferred,
    /// Media setup failed.
    MediaFailed,
}

impl From<aria_sip::SipEnd> for EndReason {
    fn from(value: aria_sip::SipEnd) -> Self {
        match value {
            aria_sip::SipEnd::RemoteHangup => Self::RemoteHangup,
            aria_sip::SipEnd::LocalHangup => Self::LocalHangup,
            aria_sip::SipEnd::Rejected { status } => Self::Rejected { status },
            aria_sip::SipEnd::Timeout => Self::Timeout,
            aria_sip::SipEnd::AckTimeout => Self::AckTimeout,
            aria_sip::SipEnd::SessionExpired => Self::SessionExpired,
            aria_sip::SipEnd::Transferred => Self::Transferred,
        }
    }
}

/// Aria `X-Aria-*` flow context extracted on verified TLS accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowInfo {
    /// Verified lookup caller name, if provided by Aria.
    pub caller_name: Option<String>,
    /// Collected DTMF digits prior to handoff.
    pub collected_digits: Option<String>,
    /// Flow step variables.
    pub variables: BTreeMap<String, String>,
}

/// Snapshot of an active or incoming call for UIs and native bridges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallInfo {
    /// Client-scoped call identifier.
    pub call_id: u64,
    /// Account identifier.
    pub account_id: u64,
    /// Call direction.
    pub direction: CallDirection,
    /// Current lifecycle state.
    pub state: CallState,
    /// Remote party SIP URI.
    pub remote_uri: String,
    /// Remote display name hint, if present.
    pub remote_display: Option<String>,
    /// Destination SIP URI.
    pub to_uri: String,
    /// Whether outbound microphone audio is muted locally.
    pub muted: bool,
    /// Whether we placed the call on hold.
    pub local_hold: bool,
    /// Whether the remote peer placed the call on hold.
    pub remote_hold: bool,
    /// How far a call placed here has come, before it is answered.
    pub progress: CallProgress,
    /// The codec, once there is media.
    pub codec: Option<AudioCodec>,
    /// Whether the media runs over SRTP, once there is media.
    pub encrypted: Option<bool>,
    /// Aria flow context (if available).
    pub flow: FlowInfo,
}

/// Asynchronous events emitted by [`crate::AriaClient`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientEvent {
    /// Account registration state changed.
    RegistrationChanged {
        /// Account identifier.
        account_id: u64,
        /// New state.
        state: RegistrationState,
    },
    /// New incoming call awaiting `answer` or `decline`.
    IncomingCall {
        /// Initial call snapshot.
        call: CallInfo,
    },
    /// Existing call changed state (`Dialing`, `Active`, `Held`).
    CallUpdated {
        /// Updated call snapshot.
        call: CallInfo,
    },
    /// Call terminated.
    CallEnded {
        /// Call identifier.
        call_id: u64,
        /// End reason.
        reason: EndReason,
    },
    /// Outbound or inbound DTMF digit observed.
    DtmfReceived {
        /// Call identifier.
        call_id: u64,
        /// Digit (`0-9`, `*`, `#`, `A-D`).
        digit: char,
    },
    /// Transfer (`REFER`) progress status from `sipfrag`.
    TransferProgress {
        /// Call identifier.
        call_id: u64,
        /// SIP status code (e.g. `100`, `180`, `200`).
        status: u16,
    },
    /// Transfer (`REFER`) was refused.
    TransferRefused {
        /// Call identifier.
        call_id: u64,
        /// SIP rejection code.
        status: u16,
    },
    /// Non-fatal runtime diagnostic message.
    Error {
        /// Error summary.
        message: String,
    },
}

/// Errors returned by [`crate::AriaClient`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Invalid URI, IP, or account configuration.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    /// Unknown account or call identifier, or invalid call state transition.
    #[error("invalid state: {0}")]
    InvalidState(String),
    /// SIP signaling error.
    #[error("SIP error: {0}")]
    Sip(String),
    /// Media/SDP/RTP setup or control error.
    #[error("media error: {0}")]
    Media(String),
    /// Background client actor stopped.
    #[error("client runtime closed")]
    Closed,
}
