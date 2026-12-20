//! Registration: one REGISTER dialog per account, digest auth, refresh at half the
//! granted lifetime, 423 Interval Too Brief, backoff after a failure, and
//! unregistration.
//!
//! Ported from 5060-Solutions/aria@e2f1b1d `src-tauri/src/sip/state/registration.rs`
//! (the state machine: a fixed Call-ID and From tag per registration, `CSeq` counting
//! up, a bounded number of auth attempts per cycle, refresh before expiry). The
//! adaptation: sans-IO on `Instant`, many accounts in one stack (each with its own
//! Contact user and `+sip.instance`), stale-nonce handling, a pre-emptive
//! `Authorization` on refresh, and backoff instead of the softphone's UI-driven retry.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::auth::Challenge;
use crate::builder::{self, Request};
use crate::message::{Message, name_addr};
use crate::transaction::{ClientEvent, ClientRequest, Owner};
use crate::{AccountConfig, AccountId, Peer, RegFailure, SipEvent, SipStack, Transport};

const BACKOFF_SECS: [u64; 5] = [30, 60, 120, 240, 300];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Registering,
    Registered,
    Failed,
    Unregistering,
}

#[derive(Debug)]
pub(crate) struct Registration {
    pub cfg: AccountConfig,
    pub transport: Transport,
    pub peer: Option<Peer>,
    pub contact_user: String,
    instance: String,
    call_id: String,
    from_tag: String,
    cseq: u32,
    state: State,
    challenge: Option<Challenge>,
    /// In this cycle: answered a challenge already / answered a stale one already.
    retried: bool,
    stale_retried: bool,
    expires: u32,
    interval_retries: u8,
    failures: usize,
    refresh_at: Option<Instant>,
    retry_at: Option<Instant>,
    pub keepalive_at: Option<Instant>,
    pub options_failures: u8,
    pub options_in_flight: bool,
    pub pong_deadline: Option<Instant>,
    /// The stream connection the last 2xx arrived on: the registration's flow.
    pub flow: Option<crate::ConnId>,
    /// When the flow was last lost (a second loss soon after backs off).
    flow_lost_at: Option<Instant>,
    /// Since when the REGISTER has been waiting for its connection (`Output::Connect`).
    pub awaiting_flow: Option<Instant>,
    /// The realm of the registrar's last challenge, and whether it offered qop.
    registrar_realm: Option<(String, bool)>,
}

/// A flow lost again within this long of the last loss backs off instead of
/// reconnecting at once.
const FLOW_FLAP: Duration = Duration::from_secs(30);

/// How long a REGISTER waits for its connection (`Output::Connect`) before the
/// registration fails as a transport error (the runtime's connect and TLS timeouts are
/// 10 s each).
pub(crate) const FLOW_WAIT: Duration = Duration::from_secs(25);

/// The shortest registration lifetime the agent accepts.
const MIN_GRANT: u32 = 60;

fn user_ok(user: &str) -> bool {
    (1..=64).contains(&user.len())
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.!~*'()&=+$,".contains(c))
}

fn venue_ok(venue: &str) -> bool {
    (1..=64).contains(&venue.len())
        && venue
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_. ".contains(c))
}

impl Registration {
    /// Whether `peer` may send this account unsolicited requests. Trust is bound to the
    /// account's transport: over UDP or TCP, the source address must be a trusted
    /// network (or, with none configured, the next hop); over TLS, the request must
    /// arrive on the agent's own verified connection to the configured server.
    pub(crate) fn trusts(&self, peer: &Peer) -> bool {
        if peer.transport != self.transport {
            return false;
        }
        if self.transport == Transport::Tls {
            let name = self.cfg.tls_name();
            // Once registered over a flow, only that connection.
            let on_flow = self.flow.is_none_or(|f| peer.conn == Some(f));
            return on_flow
                && peer.server_name.as_deref() == Some(name.as_str())
                && self.peer.as_ref().is_some_and(|p| p.addr == peer.addr);
        }
        self.trusts_ip(crate::account::canonical(peer.addr.ip()))
    }

    /// The address half of [`Registration::trusts`] (for a UDP or TCP account).
    pub(crate) fn trusts_ip(&self, ip: IpAddr) -> bool {
        if self.cfg.trusted_sources.is_empty() {
            self.peer
                .as_ref()
                .is_some_and(|p| crate::account::canonical(p.addr.ip()) == ip)
        } else {
            self.cfg.trusted_sources.iter().any(|n| n.contains(ip))
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        [
            self.refresh_at,
            self.retry_at,
            self.keepalive_at,
            self.pong_deadline,
            self.awaiting_flow.map(|t| t + FLOW_WAIT),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.state == State::Registered
    }

    /// `sip:user@domain` (or `sips:`).
    pub(crate) fn aor(&self) -> String {
        let scheme = if self.cfg.registrar.is_sips() {
            "sips"
        } else {
            "sip"
        };
        format!("{scheme}:{}@{}", self.cfg.user, self.cfg.registrar.host)
    }

    pub(crate) fn contact_uri(&self, local: SocketAddr) -> String {
        // `;ob` (RFC 5626 §5.4): requests for this registration come back over the
        // flow that carried it.
        if self.transport == Transport::Tls && self.cfg.registrar.is_sips() {
            format!("sips:{}@{local};ob", self.contact_user)
        } else {
            format!(
                "sip:{}@{local};transport={};ob",
                self.contact_user,
                self.transport.param()
            )
        }
    }

    fn register_uri(&self) -> String {
        let mut r = self.cfg.registrar.clone();
        r.user = None;
        r.to_string()
    }
}

fn next_hop(cfg: &AccountConfig, transport: Transport) -> Option<Peer> {
    let addr = cfg.next_hop.or_else(|| {
        let uri = cfg.next_hop_uri();
        let default = if transport == Transport::Tls {
            5061
        } else {
            5060
        };
        uri.ip()
            .map(|ip| SocketAddr::new(ip, uri.port.unwrap_or(default)))
    })?;
    let mut peer = Peer::new(addr, transport);
    if transport == Transport::Tls {
        peer.server_name = Some(cfg.tls_name());
    }
    Some(peer)
}

impl SipStack {
    pub(crate) fn registration_add(&mut self, id: AccountId, cfg: AccountConfig, now: Instant) {
        let transport = cfg.effective_transport();
        if transport != cfg.transport {
            tracing::warn!(venue = %cfg.venue, "sip: a sips: registrar is always reached over TLS");
        }
        if cfg.pbx == crate::PbxKind::Aria && !transport.is_reliable() {
            tracing::warn!(venue = %cfg.venue, "sip: an Aria account over UDP: its X-Aria-* headers will not be read (UDP sources can be spoofed)");
        }
        if !user_ok(&cfg.user) || !venue_ok(&cfg.venue) {
            tracing::warn!(account = %id, "sip: an account user or venue that cannot be sent was refused");
            self.emit(SipEvent::RegistrationFailed {
                account: id,
                reason: RegFailure::BadConfig,
            });
            return;
        }
        let peer = next_hop(&cfg, transport);
        // 48 random bits, and never the same as another account's.
        let contact_user = loop {
            let candidate = format!("{}-{}", cfg.user, self.ids.hex(6));
            if !self.accounts.values().any(|a| a.contact_user == candidate) {
                break candidate;
            }
        };
        let reg = Registration {
            transport,
            peer,
            contact_user,
            instance: self.ids.uuid(),
            call_id: self.ids.call_id(),
            from_tag: self.ids.tag(),
            cseq: 0,
            state: State::Registering,
            challenge: None,
            retried: false,
            stale_retried: false,
            expires: cfg.expires.max(1),
            interval_retries: 0,
            failures: 0,
            refresh_at: None,
            retry_at: None,
            keepalive_at: None,
            options_failures: 0,
            options_in_flight: false,
            pong_deadline: None,
            registrar_realm: None,
            flow: None,
            flow_lost_at: None,
            awaiting_flow: None,
            cfg,
        };
        tracing::info!(venue = %reg.cfg.venue, account = %id, "sip: registering");
        self.accounts.insert(id, reg);
        self.send_register(id, now);
    }

    pub(crate) fn registration_remove(&mut self, id: AccountId, now: Instant) {
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        if reg.state == State::Unregistering {
            return;
        }
        let was_registered = reg.state == State::Registered;
        reg.state = State::Unregistering;
        reg.refresh_at = None;
        reg.retry_at = None;
        reg.keepalive_at = None;
        reg.pong_deadline = None;
        if was_registered {
            reg.retried = false;
            reg.stale_retried = false;
            self.send_register(id, now);
        } else {
            self.accounts.remove(&id);
            self.emit(SipEvent::Unregistered { account: id });
        }
    }

    /// Sends a REGISTER for the account's current state (Expires 0 when unregistering).
    pub(crate) fn send_register(&mut self, id: AccountId, now: Instant) {
        let Some(reg) = self.accounts.get(&id) else {
            return;
        };
        let Some(peer) = reg.peer.clone() else {
            tracing::warn!(venue = %reg.cfg.venue, "sip: no resolved next hop for the registrar");
            self.fail_registration(id, RegFailure::Transport, now);
            return;
        };
        // Over a stream, the flow first: its own local address goes in Via and Contact.
        if self.connect_first
            && peer.transport.is_reliable()
            && reg.state != State::Unregistering
            && !self.flow_locals.contains_key(&crate::flow_key(&peer))
        {
            if let Some(reg) = self.accounts.get_mut(&id) {
                reg.awaiting_flow = Some(now);
            }
            if self.connecting.insert(crate::flow_key(&peer)) {
                self.out.push(crate::Output::Connect { to: peer });
            }
            return;
        }
        let local = self.local_to(&peer);
        let (via, branch) = self.via_to(&peer);
        let cnonce = self.ids.hex(8);
        let ua = self.cfg.user_agent.clone();
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        reg.cseq += 1;
        let expires = if reg.state == State::Unregistering {
            0
        } else {
            reg.expires
        };
        let uri = reg.register_uri();
        let aor = reg.aor();
        let contact = format!(
            "<{}>;+sip.instance=\"<urn:uuid:{}>\";reg-id=1",
            reg.contact_uri(local),
            reg.instance
        );
        let from = format!("<{aor}>;tag={}", reg.from_tag);
        let to = format!("<{aor}>");
        let cseq = format!("{} REGISTER", reg.cseq);
        let expires_s = expires.to_string();
        let auth = match reg.challenge.as_mut() {
            Some(ch) => ch.answer(&reg.cfg.user, &reg.cfg.password, "REGISTER", &uri, cnonce),
            None => None,
        };
        let mut req = Request::new("REGISTER", &uri)
            .header("Via", &via)
            .header("Max-Forwards", "70")
            .header("From", &from)
            .header("To", &to)
            .header("Call-ID", &reg.call_id)
            .header("CSeq", &cseq)
            .header("Contact", &contact)
            .header("Expires", &expires_s)
            .header("Allow", builder::ALLOW)
            .header("Supported", "replaces, timer, outbound")
            .header("User-Agent", &ua);
        if let Some((name, value)) = &auth {
            req = req.header(name, value);
        }
        let text = req.finish(None);
        self.tx.start_client(
            &branch,
            "REGISTER",
            ClientRequest {
                owner: Owner::Register(id),
                peer: peer.clone(),
                bytes: text.clone().into(),
                invite: None,
            },
            now,
        );
        self.send(peer, text);
    }

    fn fail_registration(&mut self, id: AccountId, reason: RegFailure, now: Instant) {
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        if reg.state == State::Unregistering {
            self.accounts.remove(&id);
            self.emit(SipEvent::Unregistered { account: id });
            return;
        }
        reg.state = State::Failed;
        reg.refresh_at = None;
        reg.keepalive_at = None;
        reg.pong_deadline = None;
        let step = BACKOFF_SECS.get(reg.failures).copied().unwrap_or(300);
        reg.failures += 1;
        reg.retry_at = (!self.draining).then(|| now + Duration::from_secs(step));
        tracing::warn!(venue = %reg.cfg.venue, ?reason, retry_in = step, "sip: registration failed");
        self.emit(SipEvent::RegistrationFailed {
            account: id,
            reason,
        });
    }

    /// Starts a new REGISTER cycle (refresh, retry, or after a dead flow).
    pub(crate) fn reregister(&mut self, id: AccountId, now: Instant) {
        if let Some(reg) = self.accounts.get_mut(&id) {
            reg.retried = false;
            reg.stale_retried = false;
            reg.interval_retries = 0;
            reg.refresh_at = None;
            reg.retry_at = None;
            if reg.state != State::Registered {
                reg.state = State::Registering;
            }
        }
        self.send_register(id, now);
    }

    pub(crate) fn registration_event(&mut self, id: AccountId, event: ClientEvent, now: Instant) {
        let msg = match event {
            ClientEvent::Provisional(_) | ClientEvent::Retransmitted2xx => return,
            ClientEvent::Timeout => return self.fail_registration(id, RegFailure::Timeout, now),
            ClientEvent::TransportError => {
                return self.fail_registration(id, RegFailure::Transport, now);
            }
            ClientEvent::Final(msg) => msg,
        };
        let code = msg.code().unwrap_or(500);
        match code {
            200..=299 => self.registered(id, &msg, now),
            401 | 407 => self.challenged(id, &msg, code == 407, now),
            423 => {
                let min = msg
                    .header("Min-Expires")
                    .and_then(|v| v.trim().parse::<u32>().ok());
                let Some(reg) = self.accounts.get_mut(&id) else {
                    return;
                };
                match min {
                    Some(min) if reg.interval_retries < 2 && min > reg.expires && min <= 86_400 => {
                        reg.interval_retries += 1;
                        reg.expires = min;
                        self.send_register(id, now);
                    }
                    _ => self.fail_registration(id, RegFailure::Rejected { status: 423 }, now),
                }
            }
            _ => self.fail_registration(id, RegFailure::Rejected { status: code }, now),
        }
    }

    fn registered(&mut self, id: AccountId, msg: &Message, now: Instant) {
        let keepalive = self.cfg.keepalive;
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        if reg.state == State::Unregistering {
            self.accounts.remove(&id);
            tracing::info!(account = %id, "sip: unregistered");
            self.emit(SipEvent::Unregistered { account: id });
            return;
        }
        let ours = msg
            .values("Contact")
            .into_iter()
            .filter_map(name_addr)
            .find(|c| c.uri.contains(&format!("{}@", reg.contact_user)))
            .and_then(|c| c.param("expires").and_then(|e| e.parse::<u32>().ok()));
        let granted = ours
            .or_else(|| msg.header("Expires").and_then(|e| e.trim().parse().ok()))
            .unwrap_or(reg.expires);
        // A grant under a minute would have the agent refresh every few hundred ms.
        let granted = granted.max(MIN_GRANT);
        reg.state = State::Registered;
        reg.failures = 0;
        reg.retried = false;
        reg.stale_retried = false;
        reg.interval_retries = 0;
        reg.retry_at = None;
        reg.refresh_at = Some(now + Duration::from_millis(u64::from(granted) * 500));
        if reg.keepalive_at.is_none() && reg.pong_deadline.is_none() && !reg.options_in_flight {
            reg.keepalive_at = Some(now + keepalive);
        }
        tracing::info!(venue = %reg.cfg.venue, expires = granted, "sip: registered");
        self.emit(SipEvent::Registered {
            account: id,
            expires: granted,
        });
    }

    fn challenged(&mut self, id: AccountId, msg: &Message, proxy: bool, now: Instant) {
        let header = if proxy {
            "Proxy-Authenticate"
        } else {
            "WWW-Authenticate"
        };
        let challenge = msg
            .headers_named(header)
            .find_map(|v| Challenge::parse(v, proxy));
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        let Some(challenge) = challenge else {
            return self.fail_registration(id, RegFailure::AuthRejected, now);
        };
        let retry = if !reg.retried {
            reg.retried = true;
            true
        } else if challenge.stale() && !reg.stale_retried {
            reg.stale_retried = true;
            true
        } else {
            false
        };
        if !retry {
            reg.challenge = None;
            return self.fail_registration(id, RegFailure::AuthRejected, now);
        }
        reg.registrar_realm = challenge.realm().map(|r| (r, challenge.has_qop()));
        reg.challenge = Some(challenge);
        self.send_register(id, now);
    }

    pub(crate) fn registration_timers(&mut self, now: Instant) {
        let due: Vec<(AccountId, &'static str)> = self
            .accounts
            .iter()
            .flat_map(|(id, r)| {
                let mut v = Vec::new();
                if r.refresh_at.is_some_and(|t| t <= now) || r.retry_at.is_some_and(|t| t <= now) {
                    v.push((*id, "register"));
                }
                if r.pong_deadline.is_some_and(|t| t <= now) {
                    v.push((*id, "pong"));
                }
                if r.keepalive_at.is_some_and(|t| t <= now) {
                    v.push((*id, "keepalive"));
                }
                if r.awaiting_flow.is_some_and(|t| t + FLOW_WAIT <= now) {
                    v.push((*id, "flow"));
                }
                v
            })
            .collect();
        for (id, what) in due {
            match what {
                "register" => self.reregister(id, now),
                "pong" => self.flow_dead(id, now),
                "flow" => self.flow_never_came(id, now),
                _ => self.send_keepalive(id, now),
            }
        }
    }

    /// The flow to the registrar is dead (three unanswered OPTIONS, or no pong):
    /// report it and register again at once.
    pub(crate) fn flow_dead(&mut self, id: AccountId, now: Instant) {
        let keepalive = self.cfg.keepalive;
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        reg.options_failures = 0;
        reg.pong_deadline = None;
        reg.options_in_flight = false;
        reg.keepalive_at = Some(now + keepalive);
        tracing::warn!(venue = %reg.cfg.venue, "sip: keepalives unanswered, re-registering");
        self.emit(SipEvent::OptionsFailed { account: id });
        self.reregister(id, now);
    }

    pub(crate) fn account_basis(&self, id: AccountId) -> Option<(String, Peer, Transport)> {
        let reg = self.accounts.get(&id)?;
        Some((reg.aor(), reg.peer.clone()?, reg.transport))
    }

    /// Answers a challenge for an in-call request (consult INVITE) with an account's
    /// credentials.
    pub(crate) fn answer_challenge(
        &mut self,
        id: AccountId,
        challenge: &mut Challenge,
        method: &str,
        uri: &str,
    ) -> Option<(&'static str, String)> {
        let cnonce = self.ids.hex(8);
        let reg = self.accounts.get(&id)?;
        // Only the registrar's own realm (or, if it never challenged, its domain), and
        // never a downgrade to RFC 2069 once it has offered qop: a challenge from
        // elsewhere would get a crackable digest of the password.
        let (allowed, qop) = reg
            .registrar_realm
            .clone()
            .unwrap_or_else(|| (reg.cfg.registrar.host.clone(), false));
        if challenge.realm().as_deref() != Some(allowed.as_str()) || (qop && !challenge.has_qop()) {
            tracing::warn!(account = %id, "sip: a challenge for another realm, or without qop, was not answered");
            return None;
        }
        challenge.answer(&reg.cfg.user, &reg.cfg.password, method, uri, cnonce)
    }

    /// The contact header value for an account (for INVITE and 200 OK).
    /// A stream connection closed. An account whose registration flow it carried
    /// registers again at once (RFC 5626 §4.4.1) or, if its flow was lost moments
    /// ago too, after the usual backoff.
    pub(crate) fn flow_closed(&mut self, peer: &Peer, now: Instant) {
        let Some(conn) = peer.conn else { return };
        let lost: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|(_, r)| r.flow == Some(conn))
            .map(|(id, _)| *id)
            .collect();
        // Several accounts on one flow (every venue on one PBX) spread their
        // re-registrations over 0-2 s instead of arriving in one burst (RFC 5626 §4.5).
        let herd = lost.len() > 1;
        for id in lost {
            let jitter = Duration::from_millis(self.ids.u64() % 2_000);
            let Some(reg) = self.accounts.get_mut(&id) else {
                continue;
            };
            reg.flow = None;
            reg.pong_deadline = None;
            let again_soon = reg
                .flow_lost_at
                .is_some_and(|t| now.saturating_duration_since(t) < FLOW_FLAP);
            reg.flow_lost_at = Some(now);
            if reg.state == State::Unregistering {
                continue;
            }
            tracing::warn!(venue = %reg.cfg.venue, "sip: the registration's connection closed");
            if again_soon {
                self.fail_registration(id, RegFailure::Transport, now);
            } else if herd {
                reg.retry_at = Some(now + jitter);
            } else {
                self.reregister(id, now);
            }
        }
    }

    pub(crate) fn account_contact(&self, id: AccountId) -> Option<String> {
        let reg = self.accounts.get(&id)?;
        let local = reg
            .peer
            .as_ref()
            .map_or_else(|| self.local(reg.transport), |p| self.local_to(p));
        Some(format!("<{}>", reg.contact_uri(local)))
    }

    /// A registration's connection was never reported up or failed: give it up (a
    /// later retry asks for a new one).
    fn flow_never_came(&mut self, id: AccountId, now: Instant) {
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        reg.awaiting_flow = None;
        if let Some(peer) = reg.peer.as_ref() {
            self.connecting.remove(&crate::flow_key(peer));
        }
        tracing::warn!(account = %id, "sip: the registration's connection never came up");
        self.fail_registration(id, RegFailure::Transport, now);
    }

    /// The connection a registration was waiting for could not be opened.
    pub(crate) fn connect_failed(&mut self, key: &crate::FlowKey, now: Instant) {
        let waiting: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|(_, r)| {
                r.awaiting_flow.is_some()
                    && r.peer.as_ref().map(crate::flow_key).as_ref() == Some(key)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            if let Some(r) = self.accounts.get_mut(&id) {
                r.awaiting_flow = None;
            }
            self.fail_registration(id, RegFailure::Transport, now);
        }
    }
}
