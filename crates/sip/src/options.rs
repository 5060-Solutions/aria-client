//! Keepalives and OPTIONS: an OPTIONS to the registrar every interval on UDP (three
//! unanswered in a row mean a dead flow), an RFC 5626 double-CRLF ping on a stream
//! (no pong within 10 s means a dead flow), and answering the PBX's own OPTIONS.

use std::time::Instant;

use crate::builder::{self, Request};
use crate::message::Message;
use crate::transaction::{ClientEvent, ClientRequest, Owner};
use crate::{AccountId, Peer, Reply, SipStack, Transport};

use std::time::Duration;

const PONG_WAIT: Duration = Duration::from_secs(10);
const OPTIONS_FAILURES: u8 = 3;

impl SipStack {
    pub(crate) fn send_keepalive(&mut self, id: AccountId, now: Instant) {
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        reg.keepalive_at = None;
        if !reg.is_registered() {
            return;
        }
        let Some(mut peer) = reg.peer.clone() else {
            return;
        };
        if reg.transport.is_reliable() {
            // On the flow itself: a ping over a fresh connection would prove nothing.
            peer.conn = reg.flow;
            reg.pong_deadline = Some(now + PONG_WAIT);
            self.keepalive(peer, &b"\r\n\r\n"[..]);
            return;
        }
        reg.options_in_flight = true;
        let transport = reg.transport;
        let aor = reg.aor();
        let mut uri = reg.cfg.registrar.clone();
        uri.user = None;
        let uri = uri.to_string();
        let (via, branch) = self.via(transport);
        let tag = self.ids.tag();
        let call_id = self.ids.call_id();
        let ua = self.cfg.user_agent.clone();
        let text = Request::new("OPTIONS", &uri)
            .header("Via", &via)
            .header("Max-Forwards", "70")
            .header("From", &format!("<{aor}>;tag={tag}"))
            .header("To", &format!("<{uri}>"))
            .header("Call-ID", &call_id)
            .header("CSeq", "1 OPTIONS")
            .header("User-Agent", &ua)
            .finish(None);
        self.tx.start_client(
            &branch,
            "OPTIONS",
            ClientRequest {
                owner: Owner::Options(id),
                peer: peer.clone(),
                bytes: text.clone().into(),
                invite: None,
            },
            now,
        );
        self.send(peer, text);
    }

    pub(crate) fn options_event(&mut self, id: AccountId, event: &ClientEvent, now: Instant) {
        let keepalive = self.cfg.keepalive;
        let Some(reg) = self.accounts.get_mut(&id) else {
            return;
        };
        match event {
            ClientEvent::Provisional(_) | ClientEvent::Retransmitted2xx => {}
            // Any final response, even 405, proves the flow is alive.
            ClientEvent::Final(_) => {
                reg.options_in_flight = false;
                reg.options_failures = 0;
                if reg.is_registered() {
                    reg.keepalive_at = Some(now + keepalive);
                }
            }
            ClientEvent::Timeout | ClientEvent::TransportError => {
                reg.options_in_flight = false;
                reg.options_failures += 1;
                if reg.options_failures >= OPTIONS_FAILURES {
                    self.flow_dead(id, now);
                } else if reg.is_registered() {
                    reg.keepalive_at = Some(now + keepalive);
                }
            }
        }
    }

    /// CR/LF only: a ping (answer it) or a pong (the flow is alive).
    pub(crate) fn keepalive_bytes(&mut self, bytes: &[u8], from: &Peer, now: Instant) {
        if from.transport == Transport::Udp {
            return;
        }
        if bytes.len() >= 4 {
            self.send(from.clone(), &b"\r\n"[..]);
            return;
        }
        let keepalive = self.cfg.keepalive;
        for reg in self.accounts.values_mut() {
            let on_flow = match reg.flow {
                Some(flow) => from.conn == Some(flow),
                None => reg.peer.as_ref().is_some_and(|p| p.same_flow(from)),
            };
            if reg.pong_deadline.is_some() && on_flow {
                reg.pong_deadline = None;
                reg.keepalive_at = Some(now + keepalive);
            }
        }
    }

    pub(crate) fn answer_options(&mut self, key: &str, msg: &Message, now: Instant) {
        let reply = Reply::new(200)
            .header("Allow", builder::ALLOW)
            .header("Accept", "application/sdp")
            .header("Supported", builder::SUPPORTED);
        self.respond_with(key, msg, reply, now);
    }
}
