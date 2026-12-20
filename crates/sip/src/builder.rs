//! Building requests and responses.
//!
//! Ported from 5060-Solutions/aria@e2f1b1d `src-tauri/src/sip/builder.rs` (the header
//! order, the `Via` with `rport`, the Allow list, and the response echo rules). The
//! adaptation: plain strings instead of `rsip` header types, every caller-supplied
//! value checked by the stack before it gets here, no `unwrap`, and no SDP: the media
//! crate owns the body.

use std::fmt::Write;

use crate::message::Message;

/// Methods the agent answers.
pub(crate) const ALLOW: &str = "INVITE, ACK, CANCEL, BYE, OPTIONS, INFO, NOTIFY, UPDATE";
pub(crate) const SUPPORTED: &str = "replaces, timer";

pub(crate) fn reason(code: u16) -> &'static str {
    match code {
        100 => "Trying",
        180 => "Ringing",
        183 => "Session Progress",
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        415 => "Unsupported Media Type",
        420 => "Bad Extension",
        422 => "Session Interval Too Small",
        480 => "Temporarily Unavailable",
        481 => "Call/Transaction Does Not Exist",
        486 => "Busy Here",
        487 => "Request Terminated",
        488 => "Not Acceptable Here",
        489 => "Bad Event",
        491 => "Request Pending",
        500 => "Server Internal Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        600 => "Busy Everywhere",
        603 => "Decline",
        _ => match code / 100 {
            1 => "Progress",
            2 => "OK",
            3 => "Redirect",
            4 => "Client Error",
            5 => "Server Error",
            _ => "Global Failure",
        },
    }
}

/// A request being built.
pub(crate) struct Request {
    text: String,
}

impl Request {
    pub(crate) fn new(method: &str, uri: &str) -> Self {
        Self {
            text: format!("{method} {uri} SIP/2.0\r\n"),
        }
    }

    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        let _ = write!(self.text, "{name}: {value}\r\n");
        self
    }

    pub(crate) fn headers<'a>(
        mut self,
        list: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        for (n, v) in list {
            self = self.header(n, v);
        }
        self
    }

    pub(crate) fn finish(self, body: Option<(&str, &str)>) -> String {
        finish(self.text, body)
    }
}

fn finish(mut text: String, body: Option<(&str, &str)>) -> String {
    match body {
        Some((ctype, body)) => {
            let _ = write!(
                text,
                "Content-Type: {ctype}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
        None => text.push_str("Content-Length: 0\r\n\r\n"),
    }
    text
}

/// A response to `req`: its Via headers, From, To (with `to_tag` added unless it
/// already has one), Call-ID and `CSeq`, then `extra`, then the body.
pub(crate) fn response(
    req: &Message,
    code: u16,
    to_tag: Option<&str>,
    extra: &[(&str, &str)],
    body: Option<(&str, &str)>,
) -> String {
    let mut text = format!("SIP/2.0 {code} {}\r\n", reason(code));
    for v in req.headers_named("Via") {
        let _ = write!(text, "Via: {v}\r\n");
    }
    if (101..300).contains(&code) {
        for rr in req.headers_named("Record-Route") {
            let _ = write!(text, "Record-Route: {rr}\r\n");
        }
    }
    let _ = write!(text, "From: {}\r\n", req.header("From").unwrap_or_default());
    let to = req.header("To").unwrap_or_default();
    let has_tag = req.to().is_some_and(|t| t.tag().is_some());
    match to_tag {
        Some(tag) if !has_tag && code != 100 => {
            let _ = write!(text, "To: {to};tag={tag}\r\n");
        }
        _ => {
            let _ = write!(text, "To: {to}\r\n");
        }
    }
    let _ = write!(text, "Call-ID: {}\r\n", req.call_id().unwrap_or_default());
    let _ = write!(text, "CSeq: {}\r\n", req.header("CSeq").unwrap_or_default());
    for (n, v) in extra {
        let _ = write!(text, "{n}: {v}\r\n");
    }
    finish(text, body)
}

/// Percent-encodes everything outside the URI-header "unreserved" set (RFC 3261
/// §25.1 `hnv-unreserved` and `unreserved`), for a `Replaces` value inside a
/// `Refer-To` URI.
pub(crate) fn escape_header_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()[]/:+$".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}
