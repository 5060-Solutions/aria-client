//! Sans-IO SIP transactions (RFC 3261 §17, with RFC 6026's Accepted state) on
//! [`Instant`]s: retransmission (Timers A, E, G and the 2xx retransmission of §13.3.1.4),
//! timeouts (B, F, H, the 2xx ACK wait) and the wait states (D, I, J, K). On a stream
//! nothing is retransmitted and the wait states are zero.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::Bytes;

use crate::message::Message;
use crate::{AccountId, CallId, Peer};

pub(crate) const T1: Duration = Duration::from_millis(500);
pub(crate) const T2: Duration = Duration::from_secs(4);
pub(crate) const T4: Duration = Duration::from_secs(5);
/// 64*T1: Timers B, F, H and J.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(32);
/// How long an INVITE may stay in Proceeding with no final response (Timer C, §16.6).
const TIMER_C: Duration = Duration::from_secs(180);

/// What a client transaction belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    Register(AccountId),
    Options(AccountId),
    Invite(CallId),
    ReInvite(CallId),
    Update(CallId),
    Bye(CallId),
    Cancel(CallId),
    Refer(CallId),
    Info(CallId),
}

/// What the stack needs to build the ACK for a non-2xx final response to an INVITE.
#[derive(Debug, Clone)]
pub(crate) struct AckBasis {
    pub uri: String,
    pub via: String,
    pub from: String,
    pub call_id: String,
    pub cseq: u32,
    pub routes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientState {
    Trying,
    Proceeding,
    /// INVITE got a 2xx (RFC 6026): absorb retransmitted 2xx for the TU's ACK.
    Accepted,
    Completed,
}

#[derive(Debug)]
pub(crate) struct ClientTx {
    pub owner: Owner,
    pub peer: Peer,
    invite: Option<AckBasis>,
    bytes: Bytes,
    state: ClientState,
    interval: Duration,
    retx_at: Option<Instant>,
    timeout_at: Option<Instant>,
    end_at: Option<Instant>,
    ack: Option<Bytes>,
}

/// What a response or timer means to the transaction's owner.
#[derive(Debug, Clone)]
pub(crate) enum ClientEvent {
    Provisional(Message),
    Final(Message),
    /// A 2xx to an INVITE seen again: resend the ACK.
    Retransmitted2xx,
    Timeout,
    TransportError,
}

/// A request starting a client transaction.
#[derive(Debug)]
pub(crate) struct ClientRequest {
    pub owner: Owner,
    pub peer: Peer,
    pub bytes: Bytes,
    /// For an INVITE: what the ACK to a non-2xx final needs.
    pub invite: Option<AckBasis>,
}

/// Bytes to send.
#[derive(Debug, Clone)]
pub(crate) struct Send {
    pub to: Peer,
    pub bytes: Bytes,
}

#[derive(Debug)]
pub(crate) struct ServerTx {
    pub peer: Peer,
    invite: bool,
    last: Option<Bytes>,
    code: Option<u16>,
    interval: Duration,
    retx_at: Option<Instant>,
    /// Accepted (a 2xx to an INVITE): when to give up waiting for the ACK.
    ack_deadline: Option<Instant>,
    end_at: Option<Instant>,
    pub call: Option<CallId>,
}

/// How an incoming request relates to the server transactions.
#[derive(Debug)]
pub(crate) enum ServerMatch {
    /// A new request: the stack handles it.
    New(String),
    /// A retransmission: resend the last response, if there is one.
    Retransmission(Option<Send>),
    /// The ACK for a non-2xx final: absorbed here.
    Absorbed,
}

/// A server-side timer result.
#[derive(Debug)]
pub(crate) enum ServerEvent {
    /// No ACK for a 2xx within 64*T1.
    AckTimeout(Option<CallId>),
}

#[derive(Debug, Default)]
pub(crate) struct Transactions {
    client: HashMap<String, ClientTx>,
    server: HashMap<String, ServerTx>,
}

fn client_key(branch: &str, method: &str) -> String {
    format!("{branch}|{method}")
}

/// The server transaction key: branch, sent-by and method class (§17.2.3).
pub(crate) fn server_key(msg: &Message) -> Option<String> {
    let via = msg.top_via()?;
    let method = msg.method()?;
    let class = match method {
        "INVITE" | "ACK" => "INVITE",
        other => other,
    };
    let branch = if via.branch.is_empty() {
        // RFC 2543 peers: fall back to Call-ID and CSeq number.
        format!("{}:{}", msg.call_id()?, msg.cseq()?.0)
    } else {
        via.branch
    };
    Some(format!(
        "{branch}|{}|{class}",
        via.sent_by.to_ascii_lowercase()
    ))
}

fn ack_for(basis: &AckBasis, response: &Message) -> Bytes {
    let mut text = format!(
        "ACK {} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {} ACK\r\n",
        basis.uri,
        basis.via,
        basis.from,
        response.header("To").unwrap_or_default(),
        basis.call_id,
        basis.cseq
    );
    for r in &basis.routes {
        text.push_str("Route: ");
        text.push_str(r);
        text.push_str("\r\n");
    }
    text.push_str("Content-Length: 0\r\n\r\n");
    Bytes::from(text)
}

impl Transactions {
    pub(crate) fn len(&self) -> usize {
        self.client.len() + self.server.len()
    }

    /// Starts a client transaction; the caller sends `req.bytes` once now.
    pub(crate) fn start_client(
        &mut self,
        branch: &str,
        method: &str,
        req: ClientRequest,
        now: Instant,
    ) {
        let reliable = req.peer.transport.is_reliable();
        let tx = ClientTx {
            owner: req.owner,
            peer: req.peer,
            invite: req.invite,
            bytes: req.bytes,
            state: ClientState::Trying,
            interval: T1,
            retx_at: (!reliable).then(|| now + T1),
            timeout_at: Some(now + TIMEOUT),
            end_at: None,
            ack: None,
        };
        self.client.insert(client_key(branch, method), tx);
    }

    /// Matches a response to its client transaction.
    pub(crate) fn on_response(
        &mut self,
        msg: &Message,
        from: &Peer,
        now: Instant,
    ) -> Option<(Owner, ClientEvent, Vec<Send>)> {
        let code = msg.code()?;
        let branch = msg.top_via()?.branch;
        let (_, method) = msg.cseq()?;
        let tx = self.client.get_mut(&client_key(&branch, &method))?;
        // Only from where the request went: the same address and transport, and over
        // TLS the connection verified for the same name.
        let same_flow = tx.peer.transport == from.transport
            && tx.peer.addr.ip() == from.addr.ip()
            && (tx.peer.transport != crate::Transport::Tls
                || tx.peer.server_name == from.server_name);
        if !same_flow {
            return None;
        }
        let reliable = tx.peer.transport.is_reliable();
        let mut sends = Vec::new();
        let event = if tx.invite.is_some() {
            match (tx.state, code) {
                (ClientState::Trying | ClientState::Proceeding, 100..=199) => {
                    tx.state = ClientState::Proceeding;
                    tx.retx_at = None;
                    tx.timeout_at = Some(now + TIMER_C);
                    Some(ClientEvent::Provisional(msg.clone()))
                }
                (ClientState::Trying | ClientState::Proceeding, 200..=299) => {
                    tx.state = ClientState::Accepted;
                    tx.retx_at = None;
                    tx.timeout_at = None;
                    tx.end_at = Some(now + TIMEOUT);
                    Some(ClientEvent::Final(msg.clone()))
                }
                (ClientState::Trying | ClientState::Proceeding, _) => {
                    let ack = tx.invite.as_ref().map(|b| ack_for(b, msg));
                    if let Some(ack) = &ack {
                        sends.push(Send {
                            to: tx.peer.clone(),
                            bytes: ack.clone(),
                        });
                    }
                    tx.ack = ack;
                    tx.state = ClientState::Completed;
                    tx.retx_at = None;
                    tx.timeout_at = None;
                    tx.end_at = Some(if reliable { now } else { now + TIMEOUT });
                    Some(ClientEvent::Final(msg.clone()))
                }
                (ClientState::Accepted, 200..=299) => Some(ClientEvent::Retransmitted2xx),
                (ClientState::Completed, 300..) => {
                    if let Some(ack) = &tx.ack {
                        sends.push(Send {
                            to: tx.peer.clone(),
                            bytes: ack.clone(),
                        });
                    }
                    None
                }
                _ => None,
            }
        } else {
            match (tx.state, code) {
                (ClientState::Trying | ClientState::Proceeding, 100..=199) => {
                    tx.state = ClientState::Proceeding;
                    if tx.retx_at.is_some() {
                        tx.interval = T2;
                    }
                    Some(ClientEvent::Provisional(msg.clone()))
                }
                (ClientState::Trying | ClientState::Proceeding, _) => {
                    tx.state = ClientState::Completed;
                    tx.retx_at = None;
                    tx.timeout_at = None;
                    tx.end_at = Some(if reliable { now } else { now + T4 });
                    Some(ClientEvent::Final(msg.clone()))
                }
                _ => None,
            }
        };
        let owner = tx.owner;
        event.map(|e| (owner, e, sends))
    }

    /// Points every transaction that would send on connection `conn` (now closed)
    /// somewhere else, or nowhere.
    pub(crate) fn retarget(
        &mut self,
        conn: crate::ConnId,
        mut to: impl FnMut(&Peer) -> Option<Peer>,
    ) {
        for tx in self.client.values_mut() {
            if tx.peer.conn == Some(conn) {
                tx.peer.conn = None;
            }
        }
        for tx in self.server.values_mut() {
            // No account to retarget to: keep the dead connection, so the runtime
            // reports the send failed instead of dialling the peer's source port.
            if tx.peer.conn == Some(conn)
                && let Some(p) = to(&tx.peer)
            {
                tx.peer = p;
            }
        }
    }

    /// Connections the open transactions would send on.
    pub(crate) fn conns(&self) -> impl Iterator<Item = crate::ConnId> + '_ {
        self.client
            .values()
            .map(|t| &t.peer)
            .chain(self.server.values().map(|t| &t.peer))
            .filter_map(|p| p.conn)
    }

    /// Fails every unfinished client transaction to `peer` (a connection that could not
    /// be made or was lost).
    pub(crate) fn fail_peer(&mut self, peer: &Peer) -> Vec<(Owner, ClientEvent)> {
        let mut out = Vec::new();
        self.client.retain(|_, tx| {
            let same = tx.peer.addr == peer.addr && tx.peer.transport == peer.transport;
            if same && matches!(tx.state, ClientState::Trying | ClientState::Proceeding) {
                out.push((tx.owner, ClientEvent::TransportError));
                false
            } else {
                true
            }
        });
        out
    }

    /// Classifies an incoming request against the server transactions.
    pub(crate) fn match_request(&mut self, msg: &Message, now: Instant) -> Option<ServerMatch> {
        let key = server_key(msg)?;
        let is_ack = msg.method() == Some("ACK");
        let Some(tx) = self.server.get_mut(&key) else {
            return Some(ServerMatch::New(key));
        };
        if is_ack {
            if tx.invite && tx.code.is_some_and(|c| c >= 300) {
                tx.retx_at = None;
                tx.end_at = Some(if tx.peer.transport.is_reliable() {
                    now
                } else {
                    now + T4
                });
                return Some(ServerMatch::Absorbed);
            }
            // An ACK for a 2xx that reused the INVITE's branch: the dialog's business.
            return Some(ServerMatch::New(format!("{key}|ack")));
        }
        let resend = tx.last.clone().map(|bytes| Send {
            to: tx.peer.clone(),
            bytes,
        });
        Some(ServerMatch::Retransmission(resend))
    }

    pub(crate) fn open_server(
        &mut self,
        key: &str,
        peer: Peer,
        invite: bool,
        call: Option<CallId>,
    ) {
        self.server.insert(
            key.to_owned(),
            ServerTx {
                peer,
                invite,
                last: None,
                code: None,
                interval: T1,
                retx_at: None,
                ack_deadline: None,
                end_at: None,
                call,
            },
        );
    }

    pub(crate) fn server(&self, key: &str) -> Option<&ServerTx> {
        self.server.get(key)
    }

    pub(crate) fn server_mut(&mut self, key: &str) -> Option<&mut ServerTx> {
        self.server.get_mut(key)
    }

    /// The transaction an incoming CANCEL targets: the INVITE with the same branch.
    pub(crate) fn invite_key_for_cancel(cancel_key: &str) -> Option<String> {
        let base = cancel_key.strip_suffix("|CANCEL")?;
        Some(format!("{base}|INVITE"))
    }

    /// Records and returns a response for a server transaction.
    pub(crate) fn respond(
        &mut self,
        key: &str,
        code: u16,
        bytes: Bytes,
        now: Instant,
    ) -> Option<Send> {
        let tx = self.server.get_mut(key)?;
        if tx.code.is_some_and(|c| c >= 200) {
            return None;
        }
        let reliable = tx.peer.transport.is_reliable();
        tx.last = Some(bytes.clone());
        if code >= 200 {
            tx.code = Some(code);
            tx.interval = T1;
            if tx.invite {
                tx.retx_at = (!reliable).then(|| now + T1);
                if code < 300 {
                    tx.ack_deadline = Some(now + TIMEOUT);
                } else {
                    tx.end_at = Some(now + TIMEOUT);
                }
            } else {
                tx.end_at = Some(if reliable { now } else { now + TIMEOUT });
            }
        }
        Some(Send {
            to: tx.peer.clone(),
            bytes,
        })
    }

    /// The ACK for a 2xx arrived: stop retransmitting.
    pub(crate) fn acked(&mut self, key: &str, now: Instant) {
        if let Some(tx) = self.server.get_mut(key) {
            tx.retx_at = None;
            tx.ack_deadline = None;
            tx.end_at = Some(now);
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let client = self
            .client
            .values()
            .flat_map(|t| [t.retx_at, t.timeout_at, t.end_at])
            .flatten();
        let server = self
            .server
            .values()
            .flat_map(|t| [t.retx_at, t.ack_deadline, t.end_at])
            .flatten();
        client.chain(server).min()
    }

    /// Fires due timers.
    pub(crate) fn on_timer(
        &mut self,
        now: Instant,
    ) -> (Vec<Send>, Vec<(Owner, ClientEvent)>, Vec<ServerEvent>) {
        let mut sends = Vec::new();
        let mut client_events = Vec::new();
        let mut server_events = Vec::new();
        self.client.retain(|_, tx| {
            if tx.end_at.is_some_and(|t| t <= now) {
                return false;
            }
            if tx.timeout_at.is_some_and(|t| t <= now) {
                client_events.push((tx.owner, ClientEvent::Timeout));
                return false;
            }
            if let Some(at) = tx.retx_at
                && at <= now
            {
                sends.push(Send {
                    to: tx.peer.clone(),
                    bytes: tx.bytes.clone(),
                });
                tx.interval = if tx.invite.is_some() {
                    tx.interval * 2
                } else if tx.state == ClientState::Proceeding {
                    T2
                } else {
                    (tx.interval * 2).min(T2)
                };
                tx.retx_at = Some(now + tx.interval);
            }
            true
        });
        self.server.retain(|_, tx| {
            if tx.end_at.is_some_and(|t| t <= now) {
                return false;
            }
            if tx.ack_deadline.is_some_and(|t| t <= now) {
                server_events.push(ServerEvent::AckTimeout(tx.call));
                return false;
            }
            if let (Some(at), Some(bytes)) = (tx.retx_at, &tx.last)
                && at <= now
            {
                sends.push(Send {
                    to: tx.peer.clone(),
                    bytes: bytes.clone(),
                });
                tx.interval = (tx.interval * 2).min(T2);
                tx.retx_at = Some(now + tx.interval);
            }
            true
        });
        (sends, client_events, server_events)
    }
}
