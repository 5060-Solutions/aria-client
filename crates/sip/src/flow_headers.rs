//! Aria's flow headers (voice plan §3.6) and the standard forwarding headers.
//!
//! In: `X-Aria-Call-Id` (a UUID), `X-Aria-Flow-Vars` (URL-encoded, at most 2048 bytes;
//! Aria adds `X-Aria-Flow-Vars-Truncated: 1` when it dropped some), and
//! `X-Aria-Caller-Lookup` (base64url JSON, at most 2048 bytes); `Diversion` and
//! `History-Info`. Out: `X-Aria-Result` on the agent's BYE.
//!
//! Everything here is caller-influenced, so it is bounded and checked: a variable
//! whose key or value carries a control character (CR, LF, NUL ...) is dropped, so
//! nothing downstream can be tricked into writing it into a header or a prompt.

use std::collections::BTreeMap;

use base64::Engine;
use serde_json::Value;

use crate::message::{Message, name_addr};

/// The most bytes of `X-Aria-Flow-Vars` or `X-Aria-Caller-Lookup` read.
pub const MAX_FLOW_HEADER: usize = 2048;
const MAX_VARS: usize = 64;
const MAX_KEY: usize = 64;
const MAX_VALUE: usize = 1024;
const MAX_HISTORY: usize = 16;
const MAX_URI: usize = 512;

/// What Aria's flow told the agent about the call. `Debug` shows only the variable
/// names: values and the lookup are caller data.
#[derive(Clone, Default, PartialEq)]
pub struct FlowHeaders {
    /// Aria's call id.
    pub aria_call_id: Option<String>,
    /// The flow's variables.
    pub vars: BTreeMap<String, String>,
    /// Aria's caller lookup.
    pub caller_lookup: Option<Value>,
    /// Some variables were dropped (by Aria, or here for size).
    pub truncated: bool,
}

impl std::fmt::Debug for FlowHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowHeaders")
            .field("aria_call_id", &self.aria_call_id)
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .field(
                "caller_lookup",
                &self.caller_lookup.as_ref().map(|_| "<redacted>"),
            )
            .field("truncated", &self.truncated)
            .finish()
    }
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn key_ok(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= MAX_KEY
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn value_ok(v: &str) -> bool {
    v.len() <= MAX_VALUE && !v.chars().any(char::is_control)
}

impl FlowHeaders {
    pub(crate) fn parse(msg: &Message) -> Self {
        // Two copies of one X-Aria-* header mean someone upstream added their own: the
        // whole set is untrustworthy.
        let duplicated = msg
            .headers
            .iter()
            .filter(|(n, _)| {
                n.get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("x-aria-"))
            })
            .any(|(n, _)| msg.headers_named(n).count() > 1);
        if duplicated {
            tracing::warn!("sip: a duplicated X-Aria-* header; the flow headers are ignored");
            return Self::default();
        }
        let mut flow = Self {
            aria_call_id: msg
                .header("X-Aria-Call-Id")
                .map(str::trim)
                .filter(|v| is_uuid(v))
                .map(str::to_owned),
            truncated: msg
                .header("X-Aria-Flow-Vars-Truncated")
                .is_some_and(|v| v.trim() == "1"),
            ..Self::default()
        };
        if let Some(raw) = msg.header("X-Aria-Flow-Vars") {
            let mut used = 0usize;
            for segment in raw.trim().split('&') {
                if segment.is_empty() {
                    continue;
                }
                let cost = segment.len() + usize::from(used > 0);
                if used + cost > MAX_FLOW_HEADER || flow.vars.len() >= MAX_VARS {
                    flow.truncated = true;
                    break;
                }
                used += cost;
                let Some((k, v)) = form_urlencoded::parse(segment.as_bytes()).next() else {
                    continue;
                };
                if key_ok(&k) && value_ok(&v) {
                    flow.vars.insert(k.into_owned(), v.into_owned());
                } else {
                    tracing::debug!("sip: a flow variable with a bad key or value was dropped");
                }
            }
        }
        flow.caller_lookup = msg
            .header("X-Aria-Caller-Lookup")
            .map(str::trim)
            .filter(|v| v.len() <= MAX_FLOW_HEADER)
            .and_then(|v| {
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(v.trim_end_matches('='))
                    .ok()
            })
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        flow
    }
}

/// The URIs of every `History-Info` entry, in order (bounded).
pub(crate) fn history_info(msg: &Message) -> Vec<String> {
    msg.values("History-Info")
        .into_iter()
        .filter_map(name_addr)
        .map(|n| n.uri)
        .filter(|u| u.len() <= MAX_URI && !u.chars().any(char::is_control))
        .take(MAX_HISTORY)
        .collect()
}

/// The newest `Diversion` entry's URI, else the first `History-Info` entry when the
/// call was retargeted (more than one entry).
pub(crate) fn diversion(msg: &Message, history: &[String]) -> Option<String> {
    msg.values("Diversion")
        .into_iter()
        .find_map(name_addr)
        .map(|n| n.uri)
        .filter(|u| u.len() <= MAX_URI)
        .or_else(|| {
            (history.len() > 1)
                .then(|| history.first().cloned())
                .flatten()
        })
}

/// A label for `X-Aria-Result: transfer;label=...`: `[a-z0-9_-]{1,32}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferLabel(String);

impl TransferLabel {
    /// The label, if it is `[a-z0-9_-]{1,32}`.
    #[must_use]
    pub fn new(label: &str) -> Option<Self> {
        let ok = (1..=32).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        ok.then(|| Self(label.to_owned()))
    }

    /// The label text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How the agent's part of an Aria flow ended, for `X-Aria-Result` on its BYE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowResult {
    /// Continue the flow at the step labelled so.
    Transfer(TransferLabel),
    /// The agent handled the call.
    Done,
    /// The agent could not.
    Failed,
}

impl FlowResult {
    /// `Transfer`, if `label` is valid.
    #[must_use]
    pub fn transfer(label: &str) -> Option<Self> {
        TransferLabel::new(label).map(Self::Transfer)
    }
}

/// The `X-Aria-Result` header for a BYE.
#[must_use]
pub fn aria_result_header(r: &FlowResult) -> (String, String) {
    let value = match r {
        FlowResult::Transfer(label) => format!("transfer;label={}", label.as_str()),
        FlowResult::Done => "done".to_owned(),
        FlowResult::Failed => "failed".to_owned(),
    };
    ("X-Aria-Result".to_owned(), value)
}
