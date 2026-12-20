//! Transfer: REFER on the caller's dialog (RFC 3515), the implicit subscription's
//! NOTIFYs with `message/sipfrag` progress, and `Refer-To: <target?Replaces=...>` for
//! attended transfer onto the agent's consult call (RFC 3891).
//!
//! Ported from 5060-Solutions/aria@e2f1b1d `src-tauri/src/sip/builder.rs`
//! (`build_refer`, `build_refer_with_replaces`) and `transfer.rs` (NOTIFY handling and
//! the BYE after a successful transfer). The adaptation: the Replaces call-id and tags
//! are fully percent-encoded (the softphone left `@` bare), a REFER refused is reported
//! rather than retried, and the sequencing is sans-IO.

use std::time::Instant;

use aria_sip_core::parser::parse_sipfrag_status;

use crate::builder::escape_header_value;
use crate::message::Message;
use crate::transaction::{ClientEvent, Owner};
use crate::{CallId, SipError, SipEvent, SipStack, Transport, Uri};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReferState {
    Idle,
    /// REFER sent, no final response yet.
    Pending,
    /// 2xx to the REFER: NOTIFYs follow.
    Accepted,
}

impl SipStack {
    pub(crate) fn refer(
        &mut self,
        call: CallId,
        target: &Uri,
        replaces: Option<CallId>,
        now: Instant,
    ) -> Result<(), SipError> {
        let c = self.calls.get(&call).ok_or(SipError::UnknownCall)?;
        if !c.is_confirmed() {
            return Err(SipError::InvalidState("the call is not established"));
        }
        if c.refer != ReferState::Idle {
            return Err(SipError::InvalidState("a transfer is in progress"));
        }
        if target.is_sips() && c.peer.transport != Transport::Tls {
            return Err(SipError::InsecureTarget);
        }
        let account = c.account;
        let refer_to = match replaces {
            None => format!("<{target}>"),
            Some(other) => {
                let o = self.calls.get(&other).ok_or(SipError::UnknownCall)?;
                let remote = o.remote_tag.as_deref().filter(|_| o.is_confirmed()).ok_or(
                    SipError::InvalidState("the call to replace is not established"),
                )?;
                format!(
                    "<{target}?Replaces={}%3Bto-tag%3D{}%3Bfrom-tag%3D{}>",
                    escape_header_value(&o.sip_call_id),
                    escape_header_value(remote),
                    escape_header_value(&o.local_tag)
                )
            }
        };
        let (aor, _, _) = self
            .account_basis(account)
            .ok_or(SipError::UnknownAccount)?;
        if let Some(c) = self.calls.get_mut(&call) {
            c.refer = ReferState::Pending;
        }
        self.dialog_request(
            call,
            "REFER",
            &[
                ("Refer-To".to_owned(), refer_to),
                ("Referred-By".to_owned(), format!("<{aor}>")),
            ],
            None,
            Owner::Refer(call),
            now,
        );
        tracing::info!(%call, attended = replaces.is_some(), "sip: REFER sent");
        Ok(())
    }

    pub(crate) fn refer_event(&mut self, call: CallId, event: &ClientEvent) {
        let status = match event {
            ClientEvent::Provisional(_) | ClientEvent::Retransmitted2xx => return,
            ClientEvent::Final(msg) => msg.code().unwrap_or(500),
            ClientEvent::Timeout | ClientEvent::TransportError => 408,
        };
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if (200..300).contains(&status) {
            if c.refer == ReferState::Pending {
                c.refer = ReferState::Accepted;
                self.emit(SipEvent::ReferAccepted { call });
            }
            return;
        }
        c.refer = ReferState::Idle;
        self.emit(SipEvent::ReferRefused { call, status });
    }

    pub(crate) fn refer_notify(&mut self, call: CallId, key: &str, msg: &Message, now: Instant) {
        let is_refer = msg
            .header("Event")
            .is_some_and(|e| e.trim().to_ascii_lowercase().split(';').next() == Some("refer"));
        if !is_refer {
            self.respond(key, msg, 489, now);
            return;
        }
        let Some(c) = self.calls.get_mut(&call) else {
            return;
        };
        if c.refer == ReferState::Idle {
            self.respond(key, msg, 481, now);
            return;
        }
        let status = (msg.content_type().as_deref() == Some("message/sipfrag"))
            .then(|| msg.body_str().and_then(parse_sipfrag_status))
            .flatten();
        let Some(status) = status else {
            self.respond(key, msg, 400, now);
            return;
        };
        let terminated = msg
            .header("Subscription-State")
            .is_some_and(|s| s.trim().to_ascii_lowercase().starts_with("terminated"));
        let done = status >= 200 || terminated;
        if done {
            c.refer = ReferState::Idle;
        }
        let success = (200..300).contains(&status);
        if success {
            c.transferring = true;
        }
        self.respond(key, msg, 200, now);
        self.emit(SipEvent::ReferProgress { call, status });
        if success {
            self.send_bye(call, &[], now);
        }
    }
}
