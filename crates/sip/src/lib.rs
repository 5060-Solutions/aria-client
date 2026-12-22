//! Aria SIP user agent: registers as a SIP extension (Aria, Asterisk, `FreeSWITCH`, or any
//! RFC 3261 PBX), handles inbound/outbound calls, hold/resume, consult calls, and
//! blind/attended transfers.
//!
//! [`SipStack`] is sans-IO: bytes and timer ticks go in, bytes to send and
//! [`SipEvent`]s come out, on a clock the caller supplies. It does no DNS and opens no
//! sockets. [`runtime`] drives it over tokio UDP, TCP and TLS.
//!
//! Built on `aria-sip-core` (digest auth, `sipfrag`) with clean-room RFC 3261 route-set
//! and RFC 3263 target resolution. SDP is opaque here: `aria-media` owns offer/answer.

pub mod account;
mod auth;
mod builder;
mod dtmf_info;
pub mod flow_headers;
pub mod framing;
mod ids;
mod invite;
pub mod limits;
mod message;
mod options;
mod refer;
mod registration;
mod resolver;
mod route_set;
pub mod runtime;
pub mod sdp_bridge;
mod session_timer;
#[cfg(feature = "testing")]
pub mod testing;
mod transaction;

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bytes::Bytes;

pub use account::{AccountConfig, AccountId, IpNet, PbxKind, Scheme, Secret, Transport, Uri};
pub use flow_headers::{FlowHeaders, FlowResult, TransferLabel, aria_result_header};
pub use limits::{Limits, Stats};

use crate::ids::Ids;
use crate::invite::Call;
use crate::limits::RateLimiter;
use crate::message::{Message, ParseError};
use crate::registration::Registration;
use crate::transaction::{ClientEvent, Owner, ServerMatch, Transactions};

/// A local listening address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    /// The transport.
    pub transport: Transport,
    /// The address (port 0 lets the runtime pick, then it reports the real one).
    pub addr: SocketAddr,
}

/// How the stack is set up.
#[derive(Debug, Clone)]
pub struct StackConfig {
    /// The `User-Agent` / `Server` value.
    pub user_agent: String,
    /// The listening addresses, one per transport.
    pub local: Vec<Listener>,
    /// The IP to advertise in `Via` and `Contact` instead of the listener's (behind a
    /// static NAT). Only the IP: the port is always the transport's own listener's.
    pub public_addr: Option<std::net::IpAddr>,
    /// What the stack accepts.
    pub limits: Limits,
    /// The keepalive interval: OPTIONS on UDP, a double-CRLF ping on a stream.
    pub keepalive: Duration,
}

impl StackConfig {
    /// A configuration with the default limits and a 30 s keepalive.
    #[must_use]
    pub fn new(user_agent: &str, local: Vec<Listener>) -> Self {
        Self {
            user_agent: user_agent.to_owned(),
            local,
            public_addr: None,
            limits: Limits::default(),
            keepalive: Duration::from_secs(30),
        }
    }
}

/// A stream connection, numbered by the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnId(pub u64);

/// Where bytes came from or go to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Peer {
    /// The remote address.
    pub addr: SocketAddr,
    /// The transport.
    pub transport: Transport,
    /// The stream connection it arrived on, so the answer goes back on it.
    pub conn: Option<ConnId>,
    /// For an outgoing TLS connection, the name to verify the certificate against.
    pub server_name: Option<String>,
}

impl Peer {
    /// A peer with no connection and no TLS name.
    #[must_use]
    pub fn new(addr: SocketAddr, transport: Transport) -> Self {
        Self {
            addr,
            transport,
            conn: None,
            server_name: None,
        }
    }

    pub(crate) fn same_flow(&self, other: &Self) -> bool {
        self.addr == other.addr && self.transport == other.transport
    }
}

/// What the stack wants done. `Debug` shows a message's length, not its bytes.
#[derive(Clone, PartialEq)]
pub enum Output {
    /// Send these bytes.
    Send {
        /// To whom.
        to: Peer,
        /// The message (or a keepalive).
        bytes: Bytes,
    },
    /// Something happened.
    Event(SipEvent),
    /// Send a keepalive on exactly this connection. If the connection is gone, it is
    /// dropped (and the flow reported lost), never sent on another connection.
    Keepalive {
        /// The flow.
        to: Peer,
        /// The ping.
        bytes: Bytes,
    },
    /// Close this stream connection (its peer sent what it may not).
    Close {
        /// The connection.
        conn: ConnId,
    },
    /// Open a stream connection to `to` (or find the one open there) and report it
    /// with [`SipStack::on_connected`], or its failure with
    /// [`SipStack::on_transport_error`]. Only with [`SipStack::set_connect_first`]: a
    /// REGISTER over TCP or TLS then waits for its flow, so its `Via` and `Contact`
    /// can name the flow's own local address (RFC 5626).
    Connect {
        /// Where.
        to: Peer,
    },
}

/// A call in a [`SipStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallId(u64);

impl CallId {
    /// A call id from its number (for tests and logs; the stack numbers calls itself).
    #[must_use]
    pub const fn from_raw(n: u64) -> Self {
        Self(n)
    }

    /// The number.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "call-{}", self.0)
    }
}

/// What the voice service asks the stack to do. `Debug` leaves SDP out.
#[derive(Clone, PartialEq, Eq)]
pub enum Command {
    /// Answers an incoming INVITE (200 with this SDP), or a pending re-INVITE or UPDATE
    /// offer (see [`SipEvent::ReInvite`]).
    Answer {
        /// The call.
        call: CallId,
        /// The answer, from the media crate.
        sdp: String,
    },
    /// Refuses an incoming INVITE (or a pending re-offer) with a 3xx-6xx status, e.g.
    /// 488 when the media crate found no common codec.
    Reject {
        /// The call.
        call: CallId,
        /// The status.
        code: u16,
    },
    /// Ends the call in whatever state it is: 480 before an answer, CANCEL while an
    /// outgoing call rings, BYE once established (carrying `headers`, e.g.
    /// `X-Aria-Result`).
    Hangup {
        /// The call.
        call: CallId,
        /// Extra headers for the BYE.
        headers: Vec<(String, String)>,
    },
    /// re-INVITE with a hold offer (`sendonly`).
    Hold {
        /// The call.
        call: CallId,
        /// The offer.
        sdp: String,
    },
    /// re-INVITE with a resume offer (`sendrecv`).
    Resume {
        /// The call.
        call: CallId,
        /// The offer.
        sdp: String,
    },
    /// Places a call through an account (a consult call to a human).
    Invite {
        /// The account to call from.
        account: AccountId,
        /// Whom.
        target: Uri,
        /// The offer.
        sdp: String,
        /// Extra headers.
        headers: Vec<(String, String)>,
    },
    /// REFERs the call's far end to `target`; with `replaces`, attended transfer onto
    /// that (established) call's dialog.
    Refer {
        /// The call to transfer.
        call: CallId,
        /// The transfer target.
        target: Uri,
        /// The consult call to replace.
        replaces: Option<CallId>,
    },
    /// Sends one DTMF digit as SIP INFO (`application/dtmf-relay`).
    InfoDtmf {
        /// The call.
        call: CallId,
        /// `0-9`, `*`, `#` or `A-D`.
        digit: char,
    },
}

/// Why a registration failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegFailure {
    /// The credentials were refused.
    AuthRejected,
    /// A final status other than an auth challenge.
    Rejected {
        /// The status.
        status: u16,
    },
    /// No response.
    Timeout,
    /// The connection could not be made (including a TLS certificate that failed
    /// verification).
    Transport,
    /// The account's user or venue cannot be written into a header or a log line.
    BadConfig,
}

/// Why a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SipEnd {
    /// The far end hung up (BYE).
    RemoteHangup,
    /// The agent hung up ([`Command::Hangup`]).
    LocalHangup,
    /// An outgoing call was refused.
    Rejected {
        /// The status.
        status: u16,
    },
    /// No response to the INVITE.
    Timeout,
    /// The 200 to an incoming INVITE was never `ACKed`.
    AckTimeout,
    /// The session timer ran out (RFC 4028).
    SessionExpired,
    /// A REFER succeeded and the agent left the call.
    Transferred,
}

/// An incoming call. `Debug` leaves out the SDP (it may carry SRTP keys) and the
/// caller's details.
///
/// `from_*`, `diversion` and `history_info` come from headers a caller or a trunk can
/// set: they are hints, never identity. Only [`FlowHeaders`] from an Aria account are
/// read at all.
#[derive(Clone, PartialEq)]
pub struct InviteInfo {
    /// The SIP Call-ID.
    pub sip_call_id: String,
    /// The caller's URI.
    pub from_uri: String,
    /// The caller's display name.
    pub from_display: Option<String>,
    /// The `To` URI.
    pub to_uri: String,
    /// The Request-URI's user (the agent's contact user).
    pub request_user: String,
    /// The number the caller dialled before the PBX forwarded the call: the newest
    /// `Diversion` entry, else the first `History-Info` entry.
    pub diversion: Option<String>,
    /// Every `History-Info` URI, in order.
    pub history_info: Vec<String>,
    /// Aria's flow headers.
    pub flow: FlowHeaders,
    /// The offer, as received.
    pub sdp: String,
}

/// What happened. `Debug` leaves SDP and caller details out.
#[derive(Clone, PartialEq)]
pub enum SipEvent {
    /// The account is registered for `expires` seconds.
    Registered {
        /// The account.
        account: AccountId,
        /// The granted lifetime.
        expires: u32,
    },
    /// Registration failed; the stack retries with backoff.
    RegistrationFailed {
        /// The account.
        account: AccountId,
        /// Why.
        reason: RegFailure,
    },
    /// The account is unregistered and removed (after `remove_account` or `drain`).
    Unregistered {
        /// The account.
        account: AccountId,
    },
    /// An outgoing call was created by [`Command::Invite`].
    Dialing {
        /// The new call.
        call: CallId,
        /// The account it goes out on.
        account: AccountId,
    },
    /// An outgoing call is making progress: a provisional response above 100.
    Progress {
        /// The call.
        call: CallId,
        /// The status: 180 (it rings), 183 ...
        status: u16,
        /// The answer it carries, when the far end sends audio before it answers.
        sdp: Option<String>,
    },
    /// A call for an account. Answer it with [`Command::Answer`] or refuse it.
    Incoming {
        /// The call.
        call: CallId,
        /// The account it arrived on.
        account: AccountId,
        /// Its details.
        info: Box<InviteInfo>,
    },
    /// The caller gave up before an answer.
    Cancelled {
        /// The call.
        call: CallId,
    },
    /// An outgoing call, or a re-INVITE the agent sent, was answered.
    Answered {
        /// The call.
        call: CallId,
        /// The answer.
        sdp: String,
    },
    /// The call is over.
    Ended {
        /// The call.
        call: CallId,
        /// Why.
        reason: SipEnd,
    },
    /// The far end sent a new offer (re-INVITE or UPDATE). Answer it with
    /// [`Command::Answer`], or refuse it with [`Command::Reject`].
    ReInvite {
        /// The call.
        call: CallId,
        /// The offer.
        sdp: String,
    },
    /// A re-INVITE the agent sent was refused (the call goes on).
    ReInviteRefused {
        /// The call.
        call: CallId,
        /// The status.
        status: u16,
    },
    /// The PBX accepted a REFER (a 2xx, usually 202): it now owns the transfer, and
    /// its NOTIFYs follow.
    ReferAccepted {
        /// The call being transferred.
        call: CallId,
    },
    /// A NOTIFY for a REFER: the transfer target's progress (100, 180, 200, 486 ...).
    ReferProgress {
        /// The call being transferred.
        call: CallId,
        /// The status in the `sipfrag`.
        status: u16,
    },
    /// The REFER itself was refused (405, 403, 501 ...): bridge instead.
    ReferRefused {
        /// The call.
        call: CallId,
        /// The status.
        status: u16,
    },
    /// A DTMF digit arrived as SIP INFO.
    Dtmf {
        /// The call.
        call: CallId,
        /// The digit.
        digit: char,
    },
    /// A request the agent sent in a call got no final response (timeout, or the
    /// connection could not be made). For a BYE, the far end may not know the call
    /// ended; for INFO or UPDATE, it did not take effect.
    RequestFailed {
        /// The call.
        call: CallId,
        /// The method (`BYE`, `INFO`, `UPDATE`).
        method: String,
    },
    /// Three keepalives in a row went unanswered (or a stream ping got no pong); the
    /// stack re-registers.
    OptionsFailed {
        /// The account.
        account: AccountId,
    },
}

/// The length of an SDP body, for `Debug`.
struct Redacted(usize);

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

impl fmt::Debug for Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Send { to, bytes } => f
                .debug_struct("Send")
                .field("to", to)
                .field("bytes", &Redacted(bytes.len()))
                .finish(),
            Self::Event(e) => f.debug_tuple("Event").field(e).finish(),
            Self::Close { conn } => f.debug_struct("Close").field("conn", conn).finish(),
            Self::Connect { to } => f.debug_struct("Connect").field("to", to).finish(),
            Self::Keepalive { to, .. } => f
                .debug_struct("Keepalive")
                .field("to", to)
                .finish_non_exhaustive(),
        }
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answer { call, sdp } => f
                .debug_struct("Answer")
                .field("call", call)
                .field("sdp", &Redacted(sdp.len()))
                .finish(),
            Self::Reject { call, code } => f
                .debug_struct("Reject")
                .field("call", call)
                .field("code", code)
                .finish(),
            Self::Hangup { call, headers } => f
                .debug_struct("Hangup")
                .field("call", call)
                .field("headers", headers)
                .finish(),
            Self::Hold { call, sdp } => f
                .debug_struct("Hold")
                .field("call", call)
                .field("sdp", &Redacted(sdp.len()))
                .finish(),
            Self::Resume { call, sdp } => f
                .debug_struct("Resume")
                .field("call", call)
                .field("sdp", &Redacted(sdp.len()))
                .finish(),
            // A transfer or consult target is a staff or venue number: left out too.
            Self::Invite {
                account,
                sdp,
                headers,
                ..
            } => f
                .debug_struct("Invite")
                .field("account", account)
                .field("target", &"<redacted>")
                .field("sdp", &Redacted(sdp.len()))
                .field("headers", headers)
                .finish(),
            Self::Refer { call, replaces, .. } => f
                .debug_struct("Refer")
                .field("call", call)
                .field("target", &"<redacted>")
                .field("replaces", replaces)
                .finish(),
            Self::InfoDtmf { call, .. } => f
                .debug_struct("InfoDtmf")
                .field("call", call)
                .finish_non_exhaustive(),
        }
    }
}

impl fmt::Debug for InviteInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InviteInfo")
            .field("sip_call_id", &self.sip_call_id)
            .field("request_user", &self.request_user)
            .field("flow", &self.flow)
            .field("sdp", &Redacted(self.sdp.len()))
            .finish_non_exhaustive()
    }
}

impl SipEvent {
    /// The variant's name (for logs).
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Registered { .. } => "registered",
            Self::RegistrationFailed { .. } => "registration_failed",
            Self::Unregistered { .. } => "unregistered",
            Self::Dialing { .. } => "dialing",
            Self::Progress { .. } => "progress",
            Self::Incoming { .. } => "incoming",
            Self::Cancelled { .. } => "cancelled",
            Self::Answered { .. } => "answered",
            Self::Ended { .. } => "ended",
            Self::ReInvite { .. } => "reinvite",
            Self::ReInviteRefused { .. } => "reinvite_refused",
            Self::ReferAccepted { .. } => "refer_accepted",
            Self::ReferProgress { .. } => "refer_progress",
            Self::ReferRefused { .. } => "refer_refused",
            Self::Dtmf { .. } => "dtmf",
            Self::OptionsFailed { .. } => "options_failed",
            Self::RequestFailed { .. } => "request_failed",
        }
    }
}

impl fmt::Debug for SipEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registered { account, expires } => f
                .debug_struct("Registered")
                .field("account", account)
                .field("expires", expires)
                .finish(),
            Self::RegistrationFailed { account, reason } => f
                .debug_struct("RegistrationFailed")
                .field("account", account)
                .field("reason", reason)
                .finish(),
            Self::Unregistered { account } => f
                .debug_struct("Unregistered")
                .field("account", account)
                .finish(),
            Self::Dialing { call, account } => f
                .debug_struct("Dialing")
                .field("call", call)
                .field("account", account)
                .finish(),
            Self::Progress { call, status, sdp } => f
                .debug_struct("Progress")
                .field("call", call)
                .field("status", status)
                .field("sdp", &sdp.as_ref().map(|s| Redacted(s.len())))
                .finish(),
            Self::Incoming {
                call,
                account,
                info,
            } => f
                .debug_struct("Incoming")
                .field("call", call)
                .field("account", account)
                .field("info", info)
                .finish(),
            Self::Cancelled { call } => f.debug_struct("Cancelled").field("call", call).finish(),
            Self::Answered { call, sdp } => f
                .debug_struct("Answered")
                .field("call", call)
                .field("sdp", &Redacted(sdp.len()))
                .finish(),
            Self::Ended { call, reason } => f
                .debug_struct("Ended")
                .field("call", call)
                .field("reason", reason)
                .finish(),
            Self::ReInvite { call, sdp } => f
                .debug_struct("ReInvite")
                .field("call", call)
                .field("sdp", &Redacted(sdp.len()))
                .finish(),
            Self::ReInviteRefused { call, status } => f
                .debug_struct("ReInviteRefused")
                .field("call", call)
                .field("status", status)
                .finish(),
            Self::ReferAccepted { call } => {
                f.debug_struct("ReferAccepted").field("call", call).finish()
            }
            Self::ReferProgress { call, status } => f
                .debug_struct("ReferProgress")
                .field("call", call)
                .field("status", status)
                .finish(),
            Self::ReferRefused { call, status } => f
                .debug_struct("ReferRefused")
                .field("call", call)
                .field("status", status)
                .finish(),
            Self::Dtmf { call, .. } => f
                .debug_struct("Dtmf")
                .field("call", call)
                .finish_non_exhaustive(),
            Self::RequestFailed { call, method } => f
                .debug_struct("RequestFailed")
                .field("call", call)
                .field("method", method)
                .finish(),
            Self::OptionsFailed { account } => f
                .debug_struct("OptionsFailed")
                .field("account", account)
                .finish(),
        }
    }
}

/// A refused command or a runtime failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SipError {
    /// No such call.
    #[error("no such call")]
    UnknownCall,
    /// No such account.
    #[error("no such account")]
    UnknownAccount,
    /// The call is not in a state where the command makes sense.
    #[error("not possible now: {0}")]
    InvalidState(&'static str),
    /// A header name or value that cannot be sent (CR/LF, a reserved name ...).
    #[error("bad header: {0}")]
    BadHeader(String),
    /// A URI that cannot be sent.
    #[error("bad URI: {0}")]
    BadUri(String),
    /// A network that does not parse.
    #[error("bad network: {0}")]
    BadNetwork(String),
    /// A status outside 300-699 for a rejection.
    #[error("bad status for a rejection: {0}")]
    BadStatus(u16),
    /// A DTMF digit outside `0-9*#A-D`.
    #[error("bad DTMF digit: {0:?}")]
    BadDigit(char),
    /// A `sips:` target over an account that is not TLS.
    #[error("a sips: target needs a TLS account")]
    InsecureTarget,
    /// The stack is draining.
    #[error("draining")]
    Draining,
    /// The call limit is reached.
    #[error("too many calls")]
    TooManyCalls,
    /// A socket error in the runtime.
    #[error("i/o: {0}")]
    Io(String),
    /// TLS configuration.
    #[error("tls: {0}")]
    Tls(String),
    /// The next hop did not resolve.
    #[error("could not resolve {0}")]
    Resolve(String),
    /// The runtime has stopped.
    #[error("the SIP runtime has stopped")]
    Closed,
}

/// Whether `bytes` parse as one SIP message under `limits` (for corpus checks).
#[must_use]
pub fn message_parses(bytes: &[u8], limits: &Limits) -> bool {
    bytes.len() <= limits.max_stream_message && message::parse(bytes, limits).is_ok()
}

/// The sans-IO SIP stack.
pub struct SipStack {
    pub(crate) cfg: StackConfig,
    pub(crate) ids: Ids,
    pub(crate) tx: Transactions,
    rate: RateLimiter,
    stats: Stats,
    pub(crate) accounts: BTreeMap<AccountId, Registration>,
    pub(crate) calls: BTreeMap<CallId, Call>,
    next_account: u64,
    next_call: u64,
    pub(crate) draining: bool,
    out: Vec<Output>,
    next_sweep: Option<Instant>,
    /// Reliable flows: a REGISTER waits for its connection (see [`Output::Connect`]).
    connect_first: bool,
    /// Each open stream flow's own local address, by (address, transport, TLS name).
    pub(crate) flow_locals: BTreeMap<FlowKey, (ConnId, SocketAddr)>,
    /// Flows asked for and not yet reported.
    pub(crate) connecting: std::collections::BTreeSet<FlowKey>,
}

/// A stream flow: the peer's address, the transport and the TLS name verified.
pub(crate) type FlowKey = (SocketAddr, Transport, Option<String>);

pub(crate) fn flow_key(peer: &Peer) -> FlowKey {
    let name = (peer.transport == Transport::Tls)
        .then(|| peer.server_name.clone())
        .flatten();
    (peer.addr, peer.transport, name)
}

impl SipStack {
    /// A stack with no accounts. `rng_seed` seeds tags, branches and Call-IDs: use OS
    /// randomness in production.
    #[must_use]
    pub fn new(cfg: StackConfig, rng_seed: [u8; 32]) -> Self {
        Self {
            cfg,
            ids: Ids::new(rng_seed),
            tx: Transactions::default(),
            rate: RateLimiter::new(),
            stats: Stats::default(),
            accounts: BTreeMap::new(),
            calls: BTreeMap::new(),
            next_account: 1,
            next_call: 1,
            draining: false,
            out: Vec::new(),
            next_sweep: None,
            connect_first: false,
            flow_locals: BTreeMap::new(),
            connecting: std::collections::BTreeSet::new(),
        }
    }

    /// Makes a REGISTER over TCP or TLS wait for its connection, so that its `Via` and
    /// `Contact` carry the flow's own local address rather than a listener's or a
    /// default port (RFC 5626 §5: the `;ob` flow). The runtime turns this on and
    /// answers each [`Output::Connect`]; a sans-IO user that doesn't keeps the
    /// configured addresses.
    pub fn set_connect_first(&mut self, on: bool) {
        self.connect_first = on;
    }

    /// The stream connection the stack asked for (or any the runtime opened) is up:
    /// `peer` carries its id, and `local` is its own local address. Registrations
    /// waiting for it are sent.
    pub fn on_connected(&mut self, peer: &Peer, local: SocketAddr, now: Instant) -> Vec<Output> {
        let Some(conn) = peer.conn else {
            return self.take();
        };
        if !peer.transport.is_reliable() {
            return self.take();
        }
        let key = flow_key(peer);
        self.connecting.remove(&key);
        self.flow_locals.insert(key.clone(), (conn, local));
        let waiting: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|(_, r)| {
                r.awaiting_flow.is_some() && r.peer.as_ref().map(flow_key) == Some(key.clone())
            })
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            if let Some(r) = self.accounts.get_mut(&id) {
                r.awaiting_flow = None;
            }
            self.send_register(id, now);
        }
        self.take()
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &StackConfig {
        &self.cfg
    }

    /// Replaces a listener's address once the runtime has bound it (port 0).
    pub fn set_listener(&mut self, transport: Transport, addr: SocketAddr) {
        if let Some(l) = self.cfg.local.iter_mut().find(|l| l.transport == transport) {
            l.addr = addr;
        } else {
            self.cfg.local.push(Listener { transport, addr });
        }
    }

    /// Counters.
    #[must_use]
    pub fn stats(&self) -> Stats {
        Stats {
            rate_sources: self.rate.len(),
            transactions: self.tx.len(),
            calls: self.calls.len(),
            ..self.stats.clone()
        }
    }

    /// Adds an account and sends its first REGISTER.
    pub fn add_account(&mut self, acct: AccountConfig, now: Instant) -> (AccountId, Vec<Output>) {
        let id = AccountId(self.next_account);
        self.next_account += 1;
        self.registration_add(id, acct, now);
        (id, self.take())
    }

    /// Unregisters (`Expires: 0`) and then removes an account.
    pub fn remove_account(&mut self, id: AccountId, now: Instant) -> Vec<Output> {
        self.registration_remove(id, now);
        self.take()
    }

    /// Feeds one datagram (or one framed stream message, or a keepalive) from `from`.
    pub fn on_datagram(&mut self, bytes: &[u8], from: Peer, now: Instant) -> Vec<Output> {
        let max = if from.transport == Transport::Udp {
            self.cfg.limits.max_datagram
        } else {
            self.cfg.limits.max_stream_message
        };
        if bytes.len() > max {
            self.stats.oversized += 1;
            tracing::debug!(from = %from.addr, len = bytes.len(), "sip: oversized message dropped");
            return self.take();
        }
        if !bytes.is_empty() && bytes.iter().all(|b| *b == b'\r' || *b == b'\n') {
            self.keepalive_bytes(bytes, &from, now);
            return self.take();
        }
        match message::parse(bytes, &self.cfg.limits) {
            Ok(msg) => {
                tracing::trace!(
                    from = %from.addr,
                    start = %start_line(&msg),
                    call_id = msg.call_id().unwrap_or_default(),
                    "sip: received"
                );
                if msg.code().is_some() {
                    self.on_response(&msg, &from, now);
                } else {
                    self.on_request(&msg, from, now);
                }
            }
            Err(ParseError::TooManyHeaders | ParseError::LineTooLong) => {
                self.stats.limit_refusals += 1;
                tracing::debug!(from = %from.addr, "sip: message over a header limit dropped");
            }
            Err(ParseError::Malformed(why)) => {
                self.stats.parse_errors += 1;
                tracing::debug!(from = %from.addr, why, "sip: malformed message dropped");
            }
        }
        self.take()
    }

    /// A connection to `peer` failed or closed: fail what was waiting on it.
    pub fn on_transport_error(&mut self, peer: &Peer, now: Instant) -> Vec<Output> {
        for (owner, ev) in self.tx.fail_peer(peer) {
            self.client_event(owner, ev, now);
        }
        if peer.transport.is_reliable() {
            let key = flow_key(peer);
            if self.connecting.remove(&key) {
                self.connect_failed(&key, now);
            }
        }
        self.take()
    }

    /// A stream connection closed (either side). If it carried a registration, the
    /// account registers again over a new one.
    pub fn on_connection_closed(&mut self, peer: &Peer, now: Instant) -> Vec<Output> {
        if let Some(conn) = peer.conn {
            self.flow_locals.retain(|_, (c, _)| *c != conn);
            // Nothing the stack holds may name the dead connection any more: in-flight
            // requests and responses go to the next hop instead.
            let accounts = &self.accounts;
            self.tx.retarget(conn, |p| retarget_peer(accounts, p));
        }
        self.flow_closed(peer, now);
        self.take()
    }

    /// Where a send addressed to a connection that has closed should go instead: the
    /// matching account's current flow, else its next hop (the runtime opens a
    /// connection), or `None` when no account matches.
    #[must_use]
    pub fn retarget(&self, to: &Peer) -> Option<Peer> {
        retarget_peer(&self.accounts, to)
    }

    /// Stream connections a call, a transaction or a registration still depends on
    /// (the runtime does not idle them out).
    #[must_use]
    pub fn conns_in_use(&self) -> std::collections::BTreeSet<ConnId> {
        let calls = self.calls.values().filter_map(|c| c.peer.conn);
        let flows = self.accounts.values().filter_map(|a| a.flow);
        calls.chain(flows).chain(self.tx.conns()).collect()
    }

    /// Fires every timer due at `now`.
    pub fn on_timer(&mut self, now: Instant) -> Vec<Output> {
        let (sends, client, server) = self.tx.on_timer(now);
        for s in sends {
            self.send(s.to, s.bytes);
        }
        for (owner, ev) in client {
            self.client_event(owner, ev, now);
        }
        for ev in server {
            let transaction::ServerEvent::AckTimeout(call) = ev;
            if let Some(call) = call {
                self.ack_timeout(call, now);
            }
        }
        self.registration_timers(now);
        self.call_timers(now);
        if self.next_sweep.is_none_or(|t| t <= now) {
            self.rate.sweep(now);
            self.next_sweep = Some(now + Duration::from_secs(60));
        }
        self.take()
    }

    /// The earliest time [`SipStack::on_timer`] has work.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        let accounts = self
            .accounts
            .values()
            .filter_map(Registration::next_deadline);
        let calls = self.calls.values().filter_map(Call::next_deadline);
        [self.tx.next_deadline()]
            .into_iter()
            .flatten()
            .chain(accounts)
            .chain(calls)
            .min()
    }

    /// Runs a command.
    ///
    /// # Errors
    /// [`SipError`] when the call or account is unknown, the call is in the wrong
    /// state, or an argument cannot be sent.
    pub fn command(&mut self, cmd: Command, now: Instant) -> Result<Vec<Output>, SipError> {
        let result = match cmd {
            Command::Answer { call, sdp } => self.answer(call, &sdp, now),
            Command::Reject { call, code } => self.reject(call, code, now),
            Command::Hangup { call, headers } => self.hangup(call, &headers, now),
            Command::Hold { call, sdp } | Command::Resume { call, sdp } => {
                self.reinvite(call, sdp, now)
            }
            Command::Invite {
                account,
                target,
                sdp,
                headers,
            } => self
                .invite(account, &target, &sdp, &headers, now)
                .map(|_| ()),
            Command::Refer {
                call,
                target,
                replaces,
            } => self.refer(call, &target, replaces, now),
            Command::InfoDtmf { call, digit } => self.info_dtmf(call, digit, now),
        };
        match result {
            Ok(()) => Ok(self.take()),
            Err(e) => {
                self.out.clear();
                Err(e)
            }
        }
    }

    /// Places a call and returns its id (the same as [`Command::Invite`], which reports
    /// the id in [`SipEvent::Dialing`]).
    ///
    /// # Errors
    /// As [`SipStack::command`].
    pub fn place_call(
        &mut self,
        account: AccountId,
        target: &Uri,
        sdp: &str,
        headers: &[(String, String)],
        now: Instant,
    ) -> Result<(CallId, Vec<Output>), SipError> {
        match self.invite(account, target, sdp, headers, now) {
            Ok(call) => Ok((call, self.take())),
            Err(e) => {
                self.out.clear();
                Err(e)
            }
        }
    }

    /// Graceful drain: unregisters every account and refuses new INVITEs with 503.
    /// Calls in progress go on.
    pub fn drain(&mut self, now: Instant) -> Vec<Output> {
        self.draining = true;
        let ids: Vec<AccountId> = self.accounts.keys().copied().collect();
        for id in ids {
            self.registration_remove(id, now);
        }
        self.take()
    }

    /// Whether [`SipStack::drain`] has been called.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.draining
    }

    /// Calls still open.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls.len()
    }

    // ---- internals shared by the modules ----

    pub(crate) fn take(&mut self) -> Vec<Output> {
        std::mem::take(&mut self.out)
    }

    pub(crate) fn send(&mut self, to: Peer, bytes: impl Into<Bytes>) {
        self.out.push(Output::Send {
            to,
            bytes: bytes.into(),
        });
    }

    /// Queues a keepalive bound to its flow (see [`Output::Keepalive`]).
    pub(crate) fn keepalive(&mut self, to: Peer, bytes: impl Into<Bytes>) {
        self.out.push(Output::Keepalive {
            to,
            bytes: bytes.into(),
        });
    }

    pub(crate) fn emit(&mut self, event: SipEvent) {
        tracing::debug!(kind = event.kind(), "sip: event");
        self.out.push(Output::Event(event));
    }

    pub(crate) fn new_call_id(&mut self) -> CallId {
        let id = CallId(self.next_call);
        self.next_call += 1;
        id
    }

    /// The address to advertise for `transport`.
    pub(crate) fn local(&self, transport: Transport) -> SocketAddr {
        // Only this transport's own listener: another transport's port would send the
        // far end somewhere nothing of this transport listens. With none (a TLS-only
        // host, which refuses inbound TLS by design), the transport's default port.
        let default_port = if transport == Transport::Tls {
            5061
        } else {
            5060
        };
        let mut addr = self
            .cfg
            .local
            .iter()
            .find(|l| l.transport == transport)
            .map_or_else(
                || SocketAddr::from(([0, 0, 0, 0], default_port)),
                |l| l.addr,
            );
        if let Some(public) = self.cfg.public_addr {
            addr.set_ip(public);
        }
        if addr.port() == 0 {
            addr.set_port(default_port);
        }
        addr
    }

    /// The address to advertise on a request to `peer`: over a stream flow the
    /// stack knows, that connection's own local address (its IP replaced by
    /// `public_addr` when set), else [`SipStack::local`].
    pub(crate) fn local_to(&self, peer: &Peer) -> SocketAddr {
        if peer.transport.is_reliable()
            && let Some((_, local)) = self.flow_locals.get(&flow_key(peer))
        {
            let mut addr = *local;
            if let Some(public) = self.cfg.public_addr {
                addr.set_ip(public);
            }
            return addr;
        }
        self.local(peer.transport)
    }

    /// A fresh `Via` value and its branch.
    pub(crate) fn via(&mut self, transport: Transport) -> (String, String) {
        let local = self.local(transport);
        self.via_at(transport, local)
    }

    /// A fresh `Via` value for a request to `peer` (see [`SipStack::local_to`]).
    pub(crate) fn via_to(&mut self, peer: &Peer) -> (String, String) {
        let local = self.local_to(peer);
        self.via_at(peer.transport, local)
    }

    fn via_at(&mut self, transport: Transport, local: SocketAddr) -> (String, String) {
        let branch = self.ids.branch();
        (
            format!("SIP/2.0/{} {local};branch={branch};rport", transport.via()),
            branch,
        )
    }

    /// Responds within the server transaction `key` with a bare status.
    pub(crate) fn respond(&mut self, key: &str, req: &Message, code: u16, now: Instant) {
        self.respond_with(key, req, Reply::new(code), now);
    }

    /// Responds within the server transaction `key`.
    pub(crate) fn respond_with(
        &mut self,
        key: &str,
        req: &Message,
        reply: Reply<'_>,
        now: Instant,
    ) {
        let server = self.cfg.user_agent.clone();
        let mut headers = reply.extra;
        headers.push(("Server", &server));
        let text = builder::response(req, reply.code, reply.tag, &headers, reply.body);
        if let Some(s) = self.tx.respond(key, reply.code, Bytes::from(text), now) {
            self.send(s.to, s.bytes);
        }
    }

    fn on_response(&mut self, msg: &Message, from: &Peer, now: Instant) {
        let Some((owner, event, sends)) = self.tx.on_response(msg, from, now) else {
            tracing::trace!("sip: response matches no transaction on its flow");
            return;
        };
        for s in sends {
            self.send(s.to, s.bytes);
        }
        if let (Owner::Register(id), ClientEvent::Final(m)) = (&owner, &event)
            && m.code().is_some_and(|c| (200..300).contains(&c))
            && from.transport.is_reliable()
            && let Some(reg) = self.accounts.get_mut(id)
        {
            reg.flow = from.conn;
        }
        self.client_event(owner, event, now);
    }

    fn client_event(&mut self, owner: Owner, event: ClientEvent, now: Instant) {
        match owner {
            Owner::Register(id) => self.registration_event(id, event, now),
            Owner::Options(id) => self.options_event(id, &event, now),
            Owner::Invite(call) => self.invite_event(call, event, now),
            Owner::ReInvite(call) => self.reinvite_event(call, event, now),
            Owner::Update(call) => self.update_event(call, &event, now),
            Owner::Bye(call) => self.bye_event(call, &event),
            Owner::Cancel(_) => {}
            Owner::Info(call) => {
                if matches!(event, ClientEvent::Timeout | ClientEvent::TransportError) {
                    self.emit(SipEvent::RequestFailed {
                        call,
                        method: "INFO".to_owned(),
                    });
                }
            }
            Owner::Refer(call) => self.refer_event(call, &event),
        }
    }

    /// Accounts that trust `peer` (its address, transport and connection).
    pub(crate) fn trusting(&self, peer: &Peer) -> Vec<AccountId> {
        self.accounts
            .iter()
            .filter(|(_, a)| a.trusts(peer))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Whether the runtime should keep an inbound stream connection from `ip` over
    /// `transport`: only a TCP account can trust one (a TLS account trusts only its own
    /// verified connection out).
    #[must_use]
    pub fn accepts_stream_from(&self, ip: std::net::IpAddr, transport: Transport) -> bool {
        let ip = account::canonical(ip);
        transport == Transport::Tcp
            && self
                .accounts
                .values()
                .any(|a| a.transport == Transport::Tcp && a.trusts_ip(ip))
    }

    /// Drops a request from a source that may not send it; a stream it came on is
    /// closed.
    pub(crate) fn refuse(&mut self, from: &Peer) {
        self.stats.untrusted += 1;
        tracing::debug!(from = %from.addr, transport = from.transport.param(), "sip: request from an untrusted source dropped");
        if let (true, Some(conn)) = (from.transport.is_reliable(), from.conn) {
            self.out.push(Output::Close { conn });
        }
    }

    /// Takes a rate-limit token for `from` and `account`.
    pub(crate) fn allow(&mut self, from: &Peer, account: AccountId, now: Instant) -> bool {
        let ip = account::canonical(from.addr.ip());
        if self
            .rate
            .allow(ip, from.transport, account, &self.cfg.limits, now)
        {
            true
        } else {
            self.stats.rate_limited += 1;
            false
        }
    }

    /// Answers without a transaction (nothing is stored).
    pub(crate) fn respond_stateless(&mut self, to: &Peer, req: &Message, code: u16) {
        let server = self.cfg.user_agent.clone();
        let text = builder::response(req, code, None, &[("Server", &server)], None);
        self.send(to.clone(), text);
    }

    /// Which trusting account an out-of-dialog request is for.
    fn route(&self, msg: &Message, from: &Peer) -> Route {
        let trusting = self.trusting(from);
        let Some(first) = trusting.first().copied() else {
            return Route::Untrusted;
        };
        let Some((user, host)) = msg.request_uri().and_then(ruri_user_host) else {
            return Route::Unknown(first);
        };
        if let Some(id) = trusting.iter().find(|id| {
            self.accounts
                .get(id)
                .is_some_and(|a| a.contact_user == user)
        }) {
            return Route::To(*id, user);
        }
        // The bare extension (a PBX targeting the AOR): the user and the domain must
        // both match, and only one venue may.
        let local: Vec<String> = self
            .cfg
            .local
            .iter()
            .map(|l| self.local(l.transport).ip().to_string())
            .collect();
        let matches: Vec<AccountId> = trusting
            .iter()
            .copied()
            .filter(|id| {
                self.accounts.get(id).is_some_and(|a| {
                    let registrar = a
                        .cfg
                        .registrar
                        .host
                        .trim_start_matches('[')
                        .trim_end_matches(']');
                    a.cfg.user == user
                        && (registrar.eq_ignore_ascii_case(&host) || local.contains(&host))
                })
            })
            .collect();
        match matches.as_slice() {
            [one] => Route::To(*one, user),
            [] => Route::Unknown(first),
            _ => Route::Ambiguous(first),
        }
    }

    fn on_request(&mut self, msg: &Message, from: Peer, now: Instant) {
        let Some(found) = self.tx.match_request(msg, now) else {
            return;
        };
        let key = match found {
            ServerMatch::Retransmission(resend) => {
                if let Some(s) = resend {
                    self.send(s.to, s.bytes);
                }
                return;
            }
            ServerMatch::Absorbed => return,
            ServerMatch::New(key) => key,
        };
        if msg.method() == Some("ACK") {
            self.on_ack(msg, &from, now);
            return;
        }
        if msg.to().is_some_and(|t| t.tag().is_some()) {
            if let Some(call) = self.find_dialog(msg) {
                if !self.dialog_peer_ok(call, &from) {
                    self.refuse(&from);
                    return;
                }
                if self.tx.len() >= self.cfg.limits.max_transactions {
                    self.stats.limit_refusals += 1;
                    return;
                }
                self.in_dialog_request(call, &key, msg, from, now);
            } else {
                // No such dialog: 481, statelessly, within the source's budget.
                match self.trusting(&from).first().copied() {
                    Some(account) => {
                        if self.allow(&from, account, now) {
                            self.respond_stateless(&from, msg, 481);
                        }
                    }
                    None => self.refuse(&from),
                }
            }
            return;
        }
        if msg.method() == Some("CANCEL") {
            self.on_cancel(&key, msg, from, now);
            return;
        }
        let (account, user) = match self.route(msg, &from) {
            Route::Untrusted => return self.refuse(&from),
            Route::To(id, user) => (id, Some(user)),
            Route::Unknown(id) | Route::Ambiguous(id) => (id, None),
        };
        if !self.allow(&from, account, now) {
            return;
        }
        if self.tx.len() >= self.cfg.limits.max_transactions {
            self.stats.limit_refusals += 1;
            return;
        }
        let method = msg.method().unwrap_or_default().to_owned();
        self.tx
            .open_server(&key, from.clone(), method == "INVITE", None);
        match method.as_str() {
            "INVITE" => {
                if let Some(user) = user {
                    self.on_invite(&key, msg, &from, account, user, now);
                } else {
                    tracing::debug!(%account, "sip: INVITE for no single venue");
                    self.respond(&key, msg, 404, now);
                }
            }
            "OPTIONS" => self.answer_options(&key, msg, now),
            "NOTIFY" => {
                let mwi = msg
                    .header("Event")
                    .is_some_and(|e| e.trim().to_ascii_lowercase().starts_with("message-summary"));
                self.respond(&key, msg, if mwi { 200 } else { 489 }, now);
            }
            "BYE" | "INFO" | "UPDATE" | "PRACK" => {
                self.respond(&key, msg, 481, now);
            }
            "REGISTER" | "SUBSCRIBE" | "REFER" | "MESSAGE" | "PUBLISH" => {
                self.respond_with(
                    &key,
                    msg,
                    Reply::new(405).header("Allow", builder::ALLOW),
                    now,
                );
            }
            _ => self.respond_with(
                &key,
                msg,
                Reply::new(501).header("Allow", builder::ALLOW),
                now,
            ),
        }
    }
}

/// See [`SipStack::retarget`].
fn retarget_peer(accounts: &BTreeMap<AccountId, Registration>, to: &Peer) -> Option<Peer> {
    let ip = account::canonical(to.addr.ip());
    let reg = accounts.values().find(|a| {
        a.transport == to.transport
            && a.peer
                .as_ref()
                .is_some_and(|p| account::canonical(p.addr.ip()) == ip || a.trusts_ip(ip))
    })?;
    let mut peer = reg.peer.clone()?;
    peer.conn = reg.flow.filter(|f| Some(*f) != to.conn);
    Some(peer)
}

/// Where an out-of-dialog request goes.
enum Route {
    /// No account trusts the source.
    Untrusted,
    /// This account, reached as this user.
    To(AccountId, String),
    /// No account matches the Request-URI; the first trusting account pays for it.
    Unknown(AccountId),
    /// More than one venue matches: refused.
    Ambiguous(AccountId),
}

/// The user and host (no port, no parameters) of a Request-URI.
fn ruri_user_host(uri: &str) -> Option<(String, String)> {
    let (_, rest) = uri.split_once(':')?;
    let (user, host) = rest.split_once('@')?;
    let user = user.split(';').next()?;
    let host = host.split([';', '?']).next()?;
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?.to_owned(),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h).to_owned(),
    };
    (!user.is_empty() && !host.is_empty()).then(|| (user.to_owned(), host.to_ascii_lowercase()))
}

/// A response being prepared for [`SipStack::respond_with`].
pub(crate) struct Reply<'a> {
    code: u16,
    tag: Option<&'a str>,
    extra: Vec<(&'a str, &'a str)>,
    body: Option<(&'a str, &'a str)>,
}

impl<'a> Reply<'a> {
    pub(crate) fn new(code: u16) -> Self {
        Self {
            code,
            tag: None,
            extra: Vec::new(),
            body: None,
        }
    }

    /// Adds the agent's `To` tag (unless the request already has one).
    pub(crate) fn tag(mut self, tag: &'a str) -> Self {
        self.tag = Some(tag);
        self
    }

    pub(crate) fn header(mut self, name: &'a str, value: &'a str) -> Self {
        self.extra.push((name, value));
        self
    }

    pub(crate) fn body(mut self, content_type: &'a str, body: &'a str) -> Self {
        self.body = Some((content_type, body));
        self
    }
}

fn start_line(msg: &Message) -> String {
    match &msg.start {
        message::Start::Request { method, .. } => method.clone(),
        message::Start::Response { code, .. } => code.to_string(),
    }
}

/// Checks headers a caller asks to add to a request: header names the stack owns, and
/// anything that could break out of the header (CR, LF, other control characters).
pub(crate) fn check_headers(headers: &[(String, String)]) -> Result<(), SipError> {
    const RESERVED: [&str; 14] = [
        "via",
        "from",
        "to",
        "call-id",
        "cseq",
        "content-length",
        "content-type",
        "max-forwards",
        "contact",
        "route",
        "record-route",
        "authorization",
        "proxy-authorization",
        "replaces",
    ];
    for (name, value) in headers {
        let token_ok = name.len() > 1
            && name.len() <= 64
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !token_ok || RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(SipError::BadHeader(name.chars().take(64).collect()));
        }
        if value.len() > 2048 || value.chars().any(char::is_control) {
            return Err(SipError::BadHeader(name.clone()));
        }
    }
    Ok(())
}
