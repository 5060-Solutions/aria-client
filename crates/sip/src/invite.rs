//! Calls: INVITE as UAS (the PBX calls the agent) and as UAC (the agent's consult
//! call), CANCEL both ways, the 2xx/ACK handshake, re-INVITE and UPDATE offers both
//! ways (hold and resume, 491 glare with backoff), BYE in every state, session timers
//! and INFO DTMF.
//!
//! In-dialog requests go to the peer the dialog was made with, addressed by the route
//! set and remote target (RFC 3261 §12.2, `crate::route_set`).

use std::time::{Duration, Instant};

use bytes::Bytes;

use crate::route_set::{self, Role};

use crate::auth::Challenge;
use crate::builder::{self, Request};
use crate::dtmf_info::{self, InfoDtmf};
use crate::message::Message;
use crate::refer::ReferState;
use crate::sdp_bridge;
use crate::session_timer::{self, MIN_SE, Refresher, SessionTimer};
use crate::transaction::{AckBasis, ClientEvent, ClientRequest, Owner};
use crate::{
    AccountId, CallId, FlowHeaders, InviteInfo, PbxKind, Peer, Reply, SipEnd, SipError, SipEvent,
    SipStack, Uri, check_headers,
};

/// How long an incoming INVITE may wait for [`crate::Command::Answer`].
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// A `Session-Expires` request: the interval and, if named, the refresher.
type SessionRequest = Option<(u32, Option<Refresher>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallState {
    /// UAS: the INVITE is in, not yet answered.
    Incoming,
    /// UAS: 200 sent, waiting for the ACK.
    Answered,
    /// UAC: INVITE sent, nothing back yet.
    Calling,
    /// UAC: a provisional response came back.
    Early,
    Confirmed,
    /// BYE sent.
    Terminating,
}

/// Whether the agent wants its ringing INVITE cancelled, and has sent the CANCEL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cancel {
    No,
    Wanted,
    Sent,
}

impl Cancel {
    fn want(&mut self) {
        if *self == Self::No {
            *self = Self::Wanted;
        }
    }

    fn wanted(self) -> bool {
        self != Self::No
    }
}

/// An offer from the far end waiting for the media crate's answer.
#[derive(Debug, Clone)]
pub(crate) struct PendingOffer {
    key: String,
    req: Message,
    invite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OfferKind {
    /// Hold or resume: report the answer.
    Media,
    /// A session refresh carrying the current SDP: nothing to report.
    Refresh,
}

#[derive(Debug, Clone)]
pub(crate) struct OurOffer {
    sdp: String,
    kind: OfferKind,
}

/// The agent's own INVITE (UAC), kept for CANCEL and the authenticated retry.
#[derive(Debug, Clone)]
struct Uac {
    target: String,
    via: String,
    cseq: u32,
    sdp: String,
    headers: Vec<(String, String)>,
    auth_tried: bool,
}

#[derive(Debug)]
pub(crate) struct Call {
    pub account: AccountId,
    /// The agent made the dialog (and so owns its Call-ID).
    pub uac: bool,
    pub state: CallState,
    pub sip_call_id: String,
    pub local_tag: String,
    pub remote_tag: Option<String>,
    /// The agent's From in its requests (with its tag).
    pub local_hdr: String,
    /// The far end's To in the agent's requests (with its tag once known).
    pub remote_hdr: String,
    pub remote_target: String,
    pub route_set: Vec<String>,
    pub peer: Peer,
    local_cseq: u32,
    remote_cseq: u32,
    invite_key: Option<String>,
    invite_req: Option<Message>,
    uas_se: SessionRequest,
    /// Waiting for the ACK of a 2xx: (`CSeq` number, server transaction).
    ack_wait: Option<(u32, String)>,
    pending_offer: Option<PendingOffer>,
    our_offer: Option<OurOffer>,
    glare_retry: Option<(Instant, OurOffer)>,
    local_sdp: Option<String>,
    pub timer: Option<SessionTimer>,
    pub refer: ReferState,
    pub transferring: bool,
    bye_after_ack: Option<Vec<(String, String)>>,
    cancel: Cancel,
    uac_invite: Option<Uac>,
    /// UAS: refuse the INVITE (480) if it is not answered by then.
    answer_by: Option<Instant>,
    ack_bytes: Option<Bytes>,
    remote_allows_update: bool,
}

impl Call {
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let timer = self
            .timer
            .as_ref()
            .and_then(|t| [t.refresh_at, t.expire_at].into_iter().flatten().min());
        let answer = (self.state == CallState::Incoming)
            .then_some(self.answer_by)
            .flatten();
        [timer, self.glare_retry.as_ref().map(|(t, _)| *t), answer]
            .into_iter()
            .flatten()
            .min()
    }

    pub(crate) fn is_confirmed(&self) -> bool {
        self.state == CallState::Confirmed
    }
}

/// Where the agent sends a request (or an ACK) in a call.
///
/// Over TCP or TLS that is the account's current registration flow: the PBX expects
/// requests for this registration on it (RFC 5626), and the connection the INVITE
/// came in on may be long gone. Without a flow yet (one is being re-registered), it is
/// the account's next hop, with no connection, so the runtime reuses or opens one to
/// the registrar or proxy (never the PBX's ephemeral source port). Over UDP it is the
/// dialog's peer.
fn flow_target(
    accounts: &std::collections::BTreeMap<AccountId, crate::registration::Registration>,
    c: &Call,
) -> Peer {
    if c.peer.transport.is_reliable()
        && let Some(reg) = accounts.get(&c.account)
        && let Some(next_hop) = &reg.peer
    {
        let mut peer = next_hop.clone();
        peer.conn = reg.flow;
        return peer;
    }
    c.peer.clone()
}

fn record_routes(msg: &Message) -> Vec<String> {
    msg.headers_named("Record-Route")
        .map(str::to_owned)
        .collect()
}

impl SipStack {
    pub(crate) fn find_dialog(&self, msg: &Message) -> Option<CallId> {
        let call_id = msg.call_id()?;
        let to_tag = msg.to()?.tag().map(str::to_owned)?;
        let from_tag = msg.from()?.tag().map(str::to_owned);
        self.calls
            .iter()
            .find(|(_, c)| {
                c.sip_call_id == call_id
                    && c.local_tag == to_tag
                    && c.remote_tag.as_deref() == from_tag.as_deref()
            })
            .map(|(id, _)| *id)
    }

    fn end_call(&mut self, call: CallId, reason: SipEnd) {
        if self.calls.remove(&call).is_some() {
            tracing::info!(%call, ?reason, "sip: call ended");
            self.emit(SipEvent::Ended { call, reason });
        }
    }

    // ---- UAS ----

    /// Refuses an INVITE the agent cannot take (capacity, extensions, session
    /// interval, no SDP offer); otherwise returns its session timer request and offer.
    fn admit_invite(
        &mut self,
        key: &str,
        msg: &Message,
        account: AccountId,
        now: Instant,
    ) -> Option<(SessionRequest, String)> {
        let venue_calls = self.calls.values().filter(|c| c.account == account).count();
        if self.calls.len() >= self.cfg.limits.max_calls
            || venue_calls >= self.cfg.limits.max_calls_per_account
        {
            self.respond(key, msg, 486, now);
            return None;
        }
        let unsupported: Vec<String> = msg
            .headers_named("Require")
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|o| {
                !o.is_empty()
                    && !["timer", "replaces"]
                        .iter()
                        .any(|k| o.eq_ignore_ascii_case(k))
            })
            .map(str::to_owned)
            .collect();
        if !unsupported.is_empty() {
            let list = unsupported.join(", ");
            self.respond_with(key, msg, Reply::new(420).header("Unsupported", &list), now);
            return None;
        }
        let se = session_timer::parse(msg);
        if se.is_some_and(|(secs, _)| secs < MIN_SE) {
            let min = MIN_SE.to_string();
            self.respond_with(key, msg, Reply::new(422).header("Min-SE", &min), now);
            return None;
        }
        let Some(sdp) = sdp_bridge::from_body(msg.content_type().as_deref(), &msg.body) else {
            // No offer (or not SDP): the agent cannot make one up here.
            self.respond(key, msg, 488, now);
            return None;
        };
        Some((se, sdp))
    }

    /// An INVITE the stack has routed to `account` (reached as `user`) from a source
    /// that account trusts.
    pub(crate) fn on_invite(
        &mut self,
        key: &str,
        msg: &Message,
        from: &Peer,
        account: AccountId,
        user: String,
        now: Instant,
    ) {
        if self.draining {
            self.respond_with(key, msg, Reply::new(503).header("Retry-After", "30"), now);
            return;
        }
        let Some((se, sdp)) = self.admit_invite(key, msg, account, now) else {
            return;
        };
        let (Some(from_hdr), Some(to_hdr), Some(call_id), Some((cseq, _))) = (
            msg.from(),
            msg.to(),
            msg.call_id().map(str::to_owned),
            msg.cseq(),
        ) else {
            self.respond(key, msg, 400, now);
            return;
        };
        if from_hdr.tag().is_none() {
            self.respond(key, msg, 400, now);
            return;
        }
        let call = self.new_call_id();
        let local_tag = self.ids.tag();
        let history = crate::flow_headers::history_info(msg);
        let info = InviteInfo {
            sip_call_id: call_id.clone(),
            from_uri: from_hdr.uri.clone(),
            from_display: from_hdr.display.clone(),
            to_uri: to_hdr.uri.clone(),
            request_user: user,
            diversion: crate::flow_headers::diversion(msg, &history),
            history_info: history,
            // Only an Aria account's INVITEs, from its own transport-bound source
            // (routing has checked that), carry flow headers anyone may believe.
            // Only an Aria account over a connection-oriented transport (routing has
            // bound the source to it) carries flow headers anyone may believe: UDP
            // source addresses can be spoofed.
            flow: if self
                .accounts
                .get(&account)
                .is_some_and(|a| a.cfg.pbx == PbxKind::Aria && a.transport.is_reliable())
            {
                FlowHeaders::parse(msg)
            } else {
                FlowHeaders::default()
            },
            sdp,
        };
        let remote_target = msg
            .contact()
            .map_or_else(|| from_hdr.uri.clone(), |c| c.uri);
        let c = Call {
            account,
            uac: false,
            state: CallState::Incoming,
            sip_call_id: call_id,
            local_hdr: format!("{};tag={local_tag}", msg.header("To").unwrap_or_default()),
            remote_hdr: msg.header("From").unwrap_or_default().to_owned(),
            local_tag,
            remote_tag: from_hdr.tag().map(str::to_owned),
            remote_target,
            route_set: route_set::from_record_route(&record_routes(msg), Role::Uas),
            peer: from.clone(),
            local_cseq: 0,
            remote_cseq: cseq,
            invite_key: Some(key.to_owned()),
            invite_req: Some(msg.clone()),
            uas_se: se,
            ack_wait: None,
            pending_offer: None,
            our_offer: None,
            glare_retry: None,
            local_sdp: None,
            timer: None,
            refer: ReferState::Idle,
            transferring: false,
            bye_after_ack: None,
            cancel: Cancel::No,
            uac_invite: None,
            answer_by: Some(now + ANSWER_WITHIN),
            ack_bytes: None,
            remote_allows_update: msg.lists("Allow", "UPDATE"),
        };
        if let Some(tx) = self.tx.server_mut(key) {
            tx.call = Some(call);
        }
        self.calls.insert(call, c);
        self.respond(key, msg, 100, now);
        tracing::info!(%call, %account, "sip: incoming call");
        self.emit(SipEvent::Incoming {
            call,
            account,
            info: Box::new(info),
        });
    }

    pub(crate) fn on_cancel(&mut self, key: &str, msg: &Message, from: Peer, now: Instant) {
        let Some(invite_key) = crate::transaction::Transactions::invite_key_for_cancel(key) else {
            return;
        };
        let same_flow = self
            .tx
            .server(&invite_key)
            .is_some_and(|t| t.peer.same_flow(&from));
        if !same_flow {
            // An orphan CANCEL: 481, statelessly, within the source's budget.
            match self.trusting(&from).first().copied() {
                Some(account) => {
                    if self.allow(&from, account, now) {
                        self.respond_stateless(&from, msg, 481);
                    }
                }
                None => self.refuse(&from),
            }
            return;
        }
        if self.tx.len() >= self.cfg.limits.max_transactions {
            return;
        }
        self.tx.open_server(key, from, false, None);
        self.respond(key, msg, 200, now);
        let ringing = self
            .calls
            .iter()
            .find(|(_, c)| {
                c.state == CallState::Incoming && c.invite_key.as_deref() == Some(&invite_key)
            })
            .map(|(id, c)| (*id, c.local_tag.clone(), c.invite_req.clone()));
        if let Some((call, tag, Some(req))) = ringing {
            self.respond_with(&invite_key, &req, Reply::new(487).tag(&tag), now);
            self.calls.remove(&call);
            self.emit(SipEvent::Cancelled { call });
        }
    }

    /// Whether an in-dialog request from `from` may be for `call`: the dialog's own
    /// flow, or a source its account trusts.
    pub(crate) fn dialog_peer_ok(&self, call: CallId, from: &Peer) -> bool {
        self.calls.get(&call).is_some_and(|c| {
            c.peer.same_flow(from)
                || self
                    .accounts
                    .get(&c.account)
                    .is_some_and(|a| a.trusts(from))
        })
    }

    pub(crate) fn on_ack(&mut self, msg: &Message, from: &Peer, now: Instant) {
        let Some(call) = self.find_dialog(msg) else {
            return;
        };
        if !self.dialog_peer_ok(call, from) {
            return;
        }
        let cseq = msg.cseq().map(|(n, _)| n);
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let Some((want, key)) = c.ack_wait.clone() else {
            return;
        };
        if cseq != Some(want) {
            return;
        }
        c.ack_wait = None;
        if c.state == CallState::Answered {
            c.state = CallState::Confirmed;
        }
        let bye = c.bye_after_ack.take();
        self.tx.acked(&key, now);
        if let Some(headers) = bye {
            self.send_bye(call, &headers, now);
        }
    }

    pub(crate) fn ack_timeout(&mut self, call: CallId, now: Instant) {
        if self.calls.contains_key(&call) {
            self.send_bye(call, &[], now);
            self.end_call(call, SipEnd::AckTimeout);
        }
    }

    pub(crate) fn in_dialog_request(
        &mut self,
        call: CallId,
        key: &str,
        msg: &Message,
        from: Peer,
        now: Instant,
    ) {
        let method = msg.method().unwrap_or_default().to_owned();
        self.tx
            .open_server(key, from, method == "INVITE", Some(call));
        let cseq = msg.cseq().map_or(0, |(n, _)| n);
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if cseq <= c.remote_cseq {
            self.respond(key, msg, 500, now);
            return;
        }
        c.remote_cseq = cseq;
        match method.as_str() {
            "BYE" => {
                if let Some(p) = c.pending_offer.take() {
                    self.respond_with(&p.key, &p.req, Reply::new(487), now);
                }
                self.respond(key, msg, 200, now);
                self.end_call(call, SipEnd::RemoteHangup);
            }
            "INVITE" | "UPDATE" => self.incoming_offer(call, key, msg, method == "INVITE", now),
            "INFO" => {
                let parsed = dtmf_info::parse(
                    msg.content_type().as_deref(),
                    msg.body_str().unwrap_or_default(),
                );
                match parsed {
                    InfoDtmf::Digit(digit) => {
                        self.respond(key, msg, 200, now);
                        self.emit(SipEvent::Dtmf { call, digit });
                    }
                    InfoDtmf::Bad => self.respond(key, msg, 400, now),
                    InfoDtmf::Unsupported => self.respond(key, msg, 415, now),
                }
            }
            "NOTIFY" => self.refer_notify(call, key, msg, now),
            "OPTIONS" => self.answer_options(key, msg, now),
            "REFER" => {
                // The agent is never transferred by the far end.
                self.respond_with(
                    key,
                    msg,
                    Reply::new(405).header("Allow", builder::ALLOW),
                    now,
                );
            }
            _ => {
                self.respond_with(
                    key,
                    msg,
                    Reply::new(501).header("Allow", builder::ALLOW),
                    now,
                );
            }
        }
    }

    fn incoming_offer(
        &mut self,
        call: CallId,
        key: &str,
        msg: &Message,
        invite: bool,
        now: Instant,
    ) {
        let contact = self
            .calls
            .get(&call)
            .and_then(|c| self.account_contact(c.account));
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if c.state != CallState::Confirmed || c.our_offer.is_some() || c.glare_retry.is_some() {
            self.respond(key, msg, 491, now);
            return;
        }
        if c.pending_offer.is_some() {
            self.respond_with(key, msg, Reply::new(500).header("Retry-After", "1"), now);
            return;
        }
        if let Some(target) = msg.contact() {
            c.remote_target = target.uri;
        }
        if let (Some(t), Some((secs, _))) = (c.timer.as_mut(), session_timer::parse(msg)) {
            t.interval = secs.max(MIN_SE);
            t.restart(now);
        } else if let Some(t) = c.timer.as_mut() {
            t.restart(now);
        }
        let se = c.timer.as_ref().map(SessionTimer::header);
        let contact = contact.unwrap_or_default();
        match sdp_bridge::from_body(msg.content_type().as_deref(), &msg.body) {
            Some(sdp) => {
                c.pending_offer = Some(PendingOffer {
                    key: key.to_owned(),
                    req: msg.clone(),
                    invite,
                });
                self.emit(SipEvent::ReInvite { call, sdp });
            }
            None if invite => {
                // An offerless re-INVITE (a refresh): offer the current SDP; the ACK
                // carries the answer.
                let Some(sdp) = c.local_sdp.clone() else {
                    self.respond(key, msg, 488, now);
                    return;
                };
                let cseq = msg.cseq().map_or(0, |(n, _)| n);
                c.ack_wait = Some((cseq, key.to_owned()));
                let mut reply = Reply::new(200)
                    .header("Contact", &contact)
                    .header("Allow", builder::ALLOW)
                    .header("Supported", builder::SUPPORTED);
                if let Some(se) = &se {
                    reply = reply.header("Session-Expires", se);
                }
                self.respond_with(key, msg, reply.body(sdp_bridge::CONTENT_TYPE, &sdp), now);
            }
            None => {
                let mut reply = Reply::new(200);
                if let Some(se) = &se {
                    reply = reply.header("Session-Expires", se);
                }
                self.respond_with(key, msg, reply, now);
            }
        }
    }

    pub(crate) fn answer(&mut self, call: CallId, sdp: &str, now: Instant) -> Result<(), SipError> {
        if !sdp_bridge::carriable(sdp) {
            return Err(SipError::InvalidState("the SDP cannot be sent"));
        }
        let account = self.calls.get(&call).ok_or(SipError::UnknownCall)?.account;
        let contact = self.account_contact(account).unwrap_or_default();
        let c = self.calls.get_mut(&call).ok_or(SipError::UnknownCall)?;
        if c.state == CallState::Incoming {
            let (Some(key), Some(req)) = (c.invite_key.clone(), c.invite_req.clone()) else {
                return Err(SipError::InvalidState("no INVITE to answer"));
            };
            let remote_timer = req.lists("Supported", "timer");
            c.timer = c.uas_se.map(|(secs, r)| {
                let refresher = r.unwrap_or(if remote_timer {
                    Refresher::Uac
                } else {
                    Refresher::Uas
                });
                SessionTimer::new(secs, refresher, refresher == Refresher::Uas, now)
            });
            let se = c.timer.as_ref().map(SessionTimer::header);
            let tag = c.local_tag.clone();
            c.state = CallState::Answered;
            c.ack_wait = Some((c.remote_cseq, key.clone()));
            c.local_sdp = Some(sdp.to_owned());
            let mut reply = Reply::new(200)
                .tag(&tag)
                .header("Contact", &contact)
                .header("Allow", builder::ALLOW)
                .header("Supported", builder::SUPPORTED);
            if let Some(se) = &se {
                reply = reply.header("Session-Expires", se);
                if remote_timer {
                    reply = reply.header("Require", "timer");
                }
            }
            self.respond_with(&key, &req, reply.body(sdp_bridge::CONTENT_TYPE, sdp), now);
            tracing::info!(%call, "sip: answered");
            return Ok(());
        }
        let Some(offer) = c.pending_offer.take() else {
            return Err(SipError::InvalidState("nothing to answer"));
        };
        c.local_sdp = Some(sdp.to_owned());
        if offer.invite {
            let cseq = offer.req.cseq().map_or(0, |(n, _)| n);
            c.ack_wait = Some((cseq, offer.key.clone()));
        }
        let se = c.timer.as_ref().map(SessionTimer::header);
        let mut reply = Reply::new(200)
            .header("Contact", &contact)
            .header("Allow", builder::ALLOW)
            .header("Supported", builder::SUPPORTED);
        if let Some(se) = &se {
            reply = reply.header("Session-Expires", se);
        }
        self.respond_with(
            &offer.key,
            &offer.req,
            reply.body(sdp_bridge::CONTENT_TYPE, sdp),
            now,
        );
        Ok(())
    }

    pub(crate) fn reject(&mut self, call: CallId, code: u16, now: Instant) -> Result<(), SipError> {
        if !(300..=699).contains(&code) {
            return Err(SipError::BadStatus(code));
        }
        let c = self.calls.get_mut(&call).ok_or(SipError::UnknownCall)?;
        if c.state == CallState::Incoming {
            let (Some(key), Some(req)) = (c.invite_key.clone(), c.invite_req.clone()) else {
                return Err(SipError::InvalidState("no INVITE to refuse"));
            };
            let tag = c.local_tag.clone();
            self.calls.remove(&call);
            self.respond_with(&key, &req, Reply::new(code).tag(&tag), now);
            tracing::info!(%call, code, "sip: refused");
            return Ok(());
        }
        let Some(offer) = c.pending_offer.take() else {
            return Err(SipError::InvalidState("nothing to refuse"));
        };
        self.respond(&offer.key, &offer.req, code, now);
        Ok(())
    }

    pub(crate) fn hangup(
        &mut self,
        call: CallId,
        headers: &[(String, String)],
        now: Instant,
    ) -> Result<(), SipError> {
        check_headers(headers)?;
        let c = self.calls.get_mut(&call).ok_or(SipError::UnknownCall)?;
        match c.state {
            CallState::Incoming => {
                let (Some(key), Some(req)) = (c.invite_key.clone(), c.invite_req.clone()) else {
                    return Err(SipError::InvalidState("no INVITE"));
                };
                let tag = c.local_tag.clone();
                self.respond_with(&key, &req, Reply::new(480).tag(&tag), now);
                self.end_call(call, SipEnd::LocalHangup);
            }
            CallState::Answered => c.bye_after_ack = Some(headers.to_vec()),
            CallState::Calling => c.cancel.want(),
            CallState::Early => {
                c.cancel.want();
                self.send_cancel(call, now);
            }
            CallState::Confirmed => self.send_bye(call, headers, now),
            CallState::Terminating => {}
        }
        Ok(())
    }

    pub(crate) fn send_bye(&mut self, call: CallId, headers: &[(String, String)], now: Instant) {
        if let Some(c) = self.calls.get_mut(&call) {
            if c.state == CallState::Terminating {
                return;
            }
            c.state = CallState::Terminating;
            if let Some(p) = c.pending_offer.take() {
                self.respond(&p.key, &p.req, 487, now);
            }
        }
        let extra: Vec<(String, String)> = headers.to_vec();
        self.dialog_request(call, "BYE", &extra, None, Owner::Bye(call), now);
    }

    pub(crate) fn bye_event(&mut self, call: CallId, event: &ClientEvent) {
        if matches!(event, ClientEvent::Provisional(_)) {
            return;
        }
        if matches!(event, ClientEvent::Timeout | ClientEvent::TransportError) {
            // The far end may not know: say so before the call is reported over.
            self.emit(SipEvent::RequestFailed {
                call,
                method: "BYE".to_owned(),
            });
        }
        let transferred = self.calls.get(&call).is_some_and(|c| c.transferring);
        self.end_call(
            call,
            if transferred {
                SipEnd::Transferred
            } else {
                SipEnd::LocalHangup
            },
        );
    }

    /// Sends an in-dialog request. `invite` gives the transaction an ACK basis.
    pub(crate) fn dialog_request(
        &mut self,
        call: CallId,
        method: &str,
        extra: &[(String, String)],
        body: Option<(&str, &str)>,
        owner: Owner,
        now: Instant,
    ) {
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        let peer = c.peer.clone();
        let account = c.account;
        let (via, branch) = self.via_to(&peer);
        let contact = self.account_contact(account);
        let ua = self.cfg.user_agent.clone();
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        c.local_cseq += 1;
        let cseq = c.local_cseq;
        let addressing = route_set::address_in_dialog(&c.route_set, &c.remote_target);
        let cseq_value = format!("{cseq} {method}");
        let mut req = Request::new(method, &addressing.request_uri)
            .header("Via", &via)
            .header("Max-Forwards", "70")
            .header("From", &c.local_hdr)
            .header("To", &c.remote_hdr)
            .header("Call-ID", &c.sip_call_id)
            .header("CSeq", &cseq_value);
        for r in &addressing.routes {
            req = req.header("Route", r);
        }
        // A REFER can establish a dialog usage (its implicit subscription, RFC 3515),
        // so it needs a Contact too (RFC 3261 §8.1.1.8); PJSIP refuses one without.
        if matches!(method, "INVITE" | "UPDATE" | "REFER")
            && let Some(contact) = &contact
        {
            req = req.header("Contact", contact);
        }
        if matches!(method, "INVITE" | "UPDATE") {
            req = req
                .header("Allow", builder::ALLOW)
                .header("Supported", builder::SUPPORTED);
        }
        req = req.header("User-Agent", &ua);
        req = req.headers(extra.iter().map(|(n, v)| (n.as_str(), v.as_str())));
        let text = req.finish(body);
        let basis = (method == "INVITE").then(|| AckBasis {
            uri: addressing.request_uri.clone(),
            via: via.clone(),
            from: c.local_hdr.clone(),
            call_id: c.sip_call_id.clone(),
            cseq,
            routes: addressing.routes.clone(),
        });
        let peer = flow_target(&self.accounts, c);
        self.tx.start_client(
            &branch,
            method,
            ClientRequest {
                owner,
                peer: peer.clone(),
                bytes: Bytes::from(text.clone()),
                invite: basis,
            },
            now,
        );
        self.send(peer, text);
    }

    /// The ACK for a 2xx to the agent's INVITE or re-INVITE (§13.2.2.4).
    fn send_ack(&mut self, call: CallId, cseq: u32) {
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        let peer = c.peer.clone();
        let (via, _) = self.via_to(&peer);
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let addressing = route_set::address_in_dialog(&c.route_set, &c.remote_target);
        let mut req = Request::new("ACK", &addressing.request_uri)
            .header("Via", &via)
            .header("Max-Forwards", "70")
            .header("From", &c.local_hdr)
            .header("To", &c.remote_hdr)
            .header("Call-ID", &c.sip_call_id)
            .header("CSeq", &format!("{cseq} ACK"));
        for r in &addressing.routes {
            req = req.header("Route", r);
        }
        let bytes = Bytes::from(req.finish(None));
        c.ack_bytes = Some(bytes.clone());
        let peer = flow_target(&self.accounts, c);
        self.send(peer, bytes);
    }

    fn resend_ack(&mut self, call: CallId) {
        if let Some(c) = self.calls.get(&call)
            && let Some(ack) = c.ack_bytes.clone()
        {
            let peer = flow_target(&self.accounts, c);
            self.send(peer, ack);
        }
    }

    // ---- UAC ----

    pub(crate) fn invite(
        &mut self,
        account: AccountId,
        target: &Uri,
        sdp: &str,
        headers: &[(String, String)],
        now: Instant,
    ) -> Result<CallId, SipError> {
        if self.draining {
            return Err(SipError::Draining);
        }
        let (aor, peer, transport) = self
            .account_basis(account)
            .ok_or(SipError::UnknownAccount)?;
        if target.is_sips() && transport != crate::Transport::Tls {
            return Err(SipError::InsecureTarget);
        }
        check_headers(headers)?;
        if !sdp_bridge::carriable(sdp) {
            return Err(SipError::InvalidState("the SDP cannot be sent"));
        }
        let venue_calls = self.calls.values().filter(|c| c.account == account).count();
        if self.calls.len() >= self.cfg.limits.max_calls
            || venue_calls >= self.cfg.limits.max_calls_per_account
        {
            return Err(SipError::TooManyCalls);
        }
        let call = self.new_call_id();
        let local_tag = self.ids.tag();
        let call_id = self.ids.call_id();
        let target_s = target.to_string();
        let c = Call {
            account,
            uac: true,
            state: CallState::Calling,
            sip_call_id: call_id,
            local_hdr: format!("<{aor}>;tag={local_tag}"),
            remote_hdr: format!("<{target_s}>"),
            local_tag,
            remote_tag: None,
            remote_target: target_s.clone(),
            route_set: Vec::new(),
            peer,
            local_cseq: 0,
            remote_cseq: 0,
            invite_key: None,
            invite_req: None,
            uas_se: None,
            ack_wait: None,
            pending_offer: None,
            our_offer: None,
            glare_retry: None,
            local_sdp: Some(sdp.to_owned()),
            timer: None,
            refer: ReferState::Idle,
            transferring: false,
            bye_after_ack: None,
            cancel: Cancel::No,
            answer_by: None,
            uac_invite: Some(Uac {
                target: target_s,
                via: String::new(),
                cseq: 0,
                sdp: sdp.to_owned(),
                headers: headers.to_vec(),
                auth_tried: false,
            }),
            ack_bytes: None,
            remote_allows_update: false,
        };
        self.calls.insert(call, c);
        self.emit(SipEvent::Dialing { call, account });
        self.send_uac_invite(call, None, now);
        tracing::info!(%call, %account, "sip: dialing");
        Ok(call)
    }

    fn send_uac_invite(
        &mut self,
        call: CallId,
        auth: Option<&(&'static str, String)>,
        now: Instant,
    ) {
        let Some(c) = self.calls.get(&call) else {
            return;
        };
        let (peer, account) = (c.peer.clone(), c.account);
        let (via, branch) = self.via_to(&peer);
        let contact = self.account_contact(account).unwrap_or_default();
        let ua = self.cfg.user_agent.clone();
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let Some(uac) = c.uac_invite.as_mut() else {
            return;
        };
        c.local_cseq += 1;
        uac.cseq = c.local_cseq;
        uac.via.clone_from(&via);
        let cseq_value = format!("{} INVITE", uac.cseq);
        let mut req = Request::new("INVITE", &uac.target)
            .header("Via", &via)
            .header("Max-Forwards", "70")
            .header("From", &c.local_hdr)
            .header("To", &c.remote_hdr)
            .header("Call-ID", &c.sip_call_id)
            .header("CSeq", &cseq_value)
            .header("Contact", &contact)
            .header("Allow", builder::ALLOW)
            .header("Supported", builder::SUPPORTED)
            .header("User-Agent", &ua);
        if let Some((name, value)) = auth {
            req = req.header(name, value);
        }
        req = req.headers(uac.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())));
        let text = req.finish(Some((sdp_bridge::CONTENT_TYPE, &uac.sdp)));
        let basis = AckBasis {
            uri: uac.target.clone(),
            via,
            from: c.local_hdr.clone(),
            call_id: c.sip_call_id.clone(),
            cseq: uac.cseq,
            routes: Vec::new(),
        };
        let peer = flow_target(&self.accounts, c);
        self.tx.start_client(
            &branch,
            "INVITE",
            ClientRequest {
                owner: Owner::Invite(call),
                peer: peer.clone(),
                bytes: Bytes::from(text.clone()),
                invite: Some(basis),
            },
            now,
        );
        self.send(peer, text);
    }

    fn send_cancel(&mut self, call: CallId, now: Instant) {
        let ua = self.cfg.user_agent.clone();
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if c.cancel == Cancel::Sent {
            return;
        }
        let Some(uac) = c.uac_invite.as_ref() else {
            return;
        };
        c.cancel = Cancel::Sent;
        let branch = crate::message::via(&uac.via).map_or_default(|v| v.branch);
        let text = Request::new("CANCEL", &uac.target)
            .header("Via", &uac.via)
            .header("Max-Forwards", "70")
            .header("From", &c.local_hdr)
            .header("To", &format!("<{}>", uac.target))
            .header("Call-ID", &c.sip_call_id)
            .header("CSeq", &format!("{} CANCEL", uac.cseq))
            .header("User-Agent", &ua)
            .finish(None);
        let peer = flow_target(&self.accounts, c);
        self.tx.start_client(
            &branch,
            "CANCEL",
            ClientRequest {
                owner: Owner::Cancel(call),
                peer: peer.clone(),
                bytes: Bytes::from(text.clone()),
                invite: None,
            },
            now,
        );
        self.send(peer, text);
    }

    pub(crate) fn invite_event(&mut self, call: CallId, event: ClientEvent, now: Instant) {
        match event {
            ClientEvent::Provisional(msg) => {
                let Some(c) = self.calls.get_mut(&call) else {
                    return;
                };
                if msg.code().is_some_and(|code| code > 100)
                    && let Some(tag) = msg.to().and_then(|t| t.tag().map(str::to_owned))
                {
                    c.remote_tag = Some(tag);
                }
                if c.state == CallState::Calling {
                    c.state = CallState::Early;
                }
                if c.cancel.wanted() {
                    self.send_cancel(call, now);
                } else if let Some(status) = msg.code().filter(|code| *code > 100) {
                    let sdp = sdp_bridge::from_body(msg.content_type().as_deref(), &msg.body);
                    self.emit(SipEvent::Progress { call, status, sdp });
                }
            }
            ClientEvent::Final(msg) => self.invite_final(call, &msg, now),
            ClientEvent::Retransmitted2xx => self.resend_ack(call),
            ClientEvent::Timeout | ClientEvent::TransportError => {
                let cancelled = self.calls.get(&call).is_some_and(|c| c.cancel.wanted());
                self.end_call(
                    call,
                    if cancelled {
                        SipEnd::LocalHangup
                    } else {
                        SipEnd::Timeout
                    },
                );
            }
        }
    }

    fn invite_final(&mut self, call: CallId, msg: &Message, now: Instant) {
        let code = msg.code().unwrap_or(500);
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if (200..300).contains(&code) {
            c.remote_tag = msg.to().and_then(|t| t.tag().map(str::to_owned));
            msg.header("To")
                .unwrap_or_default()
                .clone_into(&mut c.remote_hdr);
            if let Some(contact) = msg.contact() {
                c.remote_target = contact.uri;
            }
            c.route_set = route_set::from_record_route(&record_routes(msg), Role::Uac);
            c.remote_allows_update = msg.lists("Allow", "UPDATE");
            c.timer = session_timer::parse(msg).map(|(secs, r)| {
                let r = r.unwrap_or(Refresher::Uac);
                SessionTimer::new(secs.max(MIN_SE), r, r == Refresher::Uac, now)
            });
            let cseq = msg.cseq().map_or(0, |(n, _)| n);
            let cancelled = c.cancel.wanted();
            c.state = CallState::Confirmed;
            self.send_ack(call, cseq);
            if cancelled {
                self.send_bye(call, &[], now);
            } else {
                let sdp = sdp_bridge::from_body(msg.content_type().as_deref(), &msg.body)
                    .unwrap_or_default();
                self.emit(SipEvent::Answered { call, sdp });
            }
            return;
        }
        let account = c.account;
        let cancelled = c.cancel.wanted();
        if (code == 401 || code == 407)
            && c.uac_invite.as_ref().is_some_and(|u| !u.auth_tried)
            && !cancelled
        {
            let header = if code == 407 {
                "Proxy-Authenticate"
            } else {
                "WWW-Authenticate"
            };
            let challenge = msg
                .headers_named(header)
                .find_map(|v| Challenge::parse(v, code == 407));
            let target = c.uac_invite.as_ref().map_or_default(|u| u.target.clone());
            if let Some(u) = c.uac_invite.as_mut() {
                u.auth_tried = true;
            }
            if let Some(mut challenge) = challenge
                && let Some(auth) =
                    self.answer_challenge(account, &mut challenge, "INVITE", &target)
            {
                self.send_uac_invite(call, Some(&auth), now);
                return;
            }
        }
        self.end_call(
            call,
            if cancelled {
                SipEnd::LocalHangup
            } else {
                SipEnd::Rejected { status: code }
            },
        );
    }

    // ---- offers the agent makes ----

    pub(crate) fn reinvite(
        &mut self,
        call: CallId,
        sdp: String,
        now: Instant,
    ) -> Result<(), SipError> {
        if !sdp_bridge::carriable(&sdp) {
            return Err(SipError::InvalidState("the SDP cannot be sent"));
        }
        let c = self.calls.get(&call).ok_or(SipError::UnknownCall)?;
        if !c.is_confirmed() {
            return Err(SipError::InvalidState("the call is not established"));
        }
        if c.our_offer.is_some() || c.pending_offer.is_some() || c.glare_retry.is_some() {
            return Err(SipError::InvalidState("an offer is in progress"));
        }
        self.send_offer(
            call,
            OurOffer {
                sdp,
                kind: OfferKind::Media,
            },
            now,
        );
        Ok(())
    }

    fn send_offer(&mut self, call: CallId, offer: OurOffer, now: Instant) {
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let mut extra = Vec::new();
        if let Some(t) = &c.timer {
            extra.push((
                "Session-Expires".to_owned(),
                format!("{};refresher=uac", t.interval),
            ));
        }
        let sdp = offer.sdp.clone();
        c.our_offer = Some(offer);
        self.dialog_request(
            call,
            "INVITE",
            &extra,
            Some((sdp_bridge::CONTENT_TYPE, &sdp)),
            Owner::ReInvite(call),
            now,
        );
    }

    pub(crate) fn reinvite_event(&mut self, call: CallId, event: ClientEvent, now: Instant) {
        let msg = match event {
            ClientEvent::Provisional(_) => return,
            ClientEvent::Retransmitted2xx => return self.resend_ack(call),
            ClientEvent::Timeout | ClientEvent::TransportError => {
                if let Some(c) = self.calls.get_mut(&call) {
                    c.our_offer = None;
                }
                self.emit(SipEvent::ReInviteRefused { call, status: 408 });
                self.send_bye(call, &[], now);
                return;
            }
            ClientEvent::Final(msg) => msg,
        };
        let code = msg.code().unwrap_or(500);
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        let Some(offer) = c.our_offer.take() else {
            return;
        };
        match code {
            200..=299 => {
                if let Some(contact) = msg.contact() {
                    c.remote_target = contact.uri;
                }
                if let Some(t) = c.timer.as_mut() {
                    t.restart(now);
                }
                c.local_sdp = Some(offer.sdp.clone());
                let cseq = msg.cseq().map_or(0, |(n, _)| n);
                self.send_ack(call, cseq);
                if offer.kind == OfferKind::Media {
                    let sdp = sdp_bridge::from_body(msg.content_type().as_deref(), &msg.body)
                        .unwrap_or_default();
                    self.emit(SipEvent::Answered { call, sdp });
                }
            }
            491 => {
                // RFC 3261 §14.1: the Call-ID's owner waits 2.1-4 s, the other 0-2 s.
                let span = if c.uac { (2_100, 1_900) } else { (0, 2_000) };
                let jitter = self.ids.u64() % span.1;
                let Some(c) = self.calls.get_mut(&call) else {
                    return;
                };
                c.glare_retry = Some((now + Duration::from_millis(span.0 + jitter), offer));
            }
            408 | 481 => {
                self.emit(SipEvent::ReInviteRefused { call, status: code });
                self.send_bye(call, &[], now);
            }
            _ => {
                if offer.kind == OfferKind::Media {
                    self.emit(SipEvent::ReInviteRefused { call, status: code });
                }
            }
        }
    }

    pub(crate) fn update_event(&mut self, call: CallId, event: &ClientEvent, now: Instant) {
        if matches!(event, ClientEvent::Timeout | ClientEvent::TransportError) {
            self.emit(SipEvent::RequestFailed {
                call,
                method: "UPDATE".to_owned(),
            });
            return;
        }
        if let ClientEvent::Final(msg) = event
            && msg.code().is_some_and(|c| (200..300).contains(&c))
            && let Some(t) = self.calls.get_mut(&call).and_then(|c| c.timer.as_mut())
        {
            t.restart(now);
        }
    }

    pub(crate) fn info_dtmf(
        &mut self,
        call: CallId,
        digit: char,
        now: Instant,
    ) -> Result<(), SipError> {
        let digit = dtmf_info::normalize(digit).ok_or(SipError::BadDigit(digit))?;
        let c = self.calls.get(&call).ok_or(SipError::UnknownCall)?;
        if !c.is_confirmed() {
            return Err(SipError::InvalidState("the call is not established"));
        }
        let body = dtmf_info::body(digit);
        self.dialog_request(
            call,
            "INFO",
            &[],
            Some(("application/dtmf-relay", &body)),
            Owner::Info(call),
            now,
        );
        Ok(())
    }

    pub(crate) fn call_timers(&mut self, now: Instant) {
        let ids: Vec<CallId> = self.calls.keys().copied().collect();
        for call in ids {
            let Some(c) = self.calls.get_mut(&call) else {
                continue;
            };
            if c.state == CallState::Incoming && c.answer_by.is_some_and(|t| t <= now) {
                // Nobody answered: refuse it rather than keep it for ever.
                let (key, req, tag) = (
                    c.invite_key.clone(),
                    c.invite_req.clone(),
                    c.local_tag.clone(),
                );
                if let (Some(key), Some(req)) = (key, req) {
                    self.respond_with(&key, &req, Reply::new(480).tag(&tag), now);
                }
                self.end_call(call, SipEnd::Timeout);
                continue;
            }
            if c.glare_retry.as_ref().is_some_and(|(t, _)| *t <= now) {
                if let Some((_, offer)) = c.glare_retry.take() {
                    self.send_offer(call, offer, now);
                }
                continue;
            }
            let Some(c) = self.calls.get_mut(&call) else {
                continue;
            };
            let Some(timer) = c.timer.as_mut() else {
                continue;
            };
            if timer.expire_at.is_some_and(|t| t <= now) {
                timer.expire_at = None;
                timer.refresh_at = None;
                tracing::info!(%call, "sip: session timer expired");
                self.send_bye(call, &[], now);
                self.end_call(call, SipEnd::SessionExpired);
                continue;
            }
            if timer.refresh_at.is_some_and(|t| t <= now) {
                timer.refresh_at = None;
                let header = format!("{};refresher=uac", timer.interval);
                if !c.is_confirmed() || c.our_offer.is_some() || c.pending_offer.is_some() {
                    continue;
                }
                if c.remote_allows_update {
                    self.dialog_request(
                        call,
                        "UPDATE",
                        &[("Session-Expires".to_owned(), header)],
                        None,
                        Owner::Update(call),
                        now,
                    );
                } else if let Some(sdp) = c.local_sdp.clone() {
                    self.send_offer(
                        call,
                        OurOffer {
                            sdp,
                            kind: OfferKind::Refresh,
                        },
                        now,
                    );
                }
            }
        }
    }
}
