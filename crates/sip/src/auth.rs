//! Digest authentication as a client (RFC 2617, RFC 7616 MD5 and SHA-256, `qop=auth`).
//!
//! Ported from 5060-Solutions/aria@e2f1b1d `src-tauri/src/sip/auth.rs`, which re-exports
//! the shared digest code; here that code is `aria_sip_core::auth`. The adaptation:
//! the cnonce comes from the stack's seeded generator (reproducible traces), the nonce
//! count is kept per challenge so a refresh can reuse a nonce, `opaque` is echoed
//! (Asterisk requires it), and the password is only ever read here.

use std::fmt::Write;

use aria_sip_core::auth::{DigestAuth, extract_param};

use crate::Secret;

/// The last challenge from a registrar or proxy, kept for the next request.
#[derive(Debug, Clone)]
pub(crate) struct Challenge {
    header: String,
    /// A 407 `Proxy-Authenticate` (answered with `Proxy-Authorization`).
    pub proxy: bool,
    nc: u32,
}

impl Challenge {
    /// Reads a challenge header value; `None` unless it is a Digest challenge with a
    /// realm and a nonce.
    pub(crate) fn parse(value: &str, proxy: bool) -> Option<Self> {
        let scheme = value.split_whitespace().next()?;
        if !scheme.eq_ignore_ascii_case("Digest") {
            return None;
        }
        extract_param(value, "realm")?;
        extract_param(value, "nonce")?;
        let algorithm = extract_param(value, "algorithm").unwrap_or_else(|| "MD5".to_owned());
        if !(algorithm.eq_ignore_ascii_case("MD5") || algorithm.eq_ignore_ascii_case("SHA-256")) {
            return None;
        }
        Some(Self {
            header: value.to_owned(),
            proxy,
            nc: 0,
        })
    }

    pub(crate) fn realm(&self) -> Option<String> {
        extract_param(&self.header, "realm")
    }

    pub(crate) fn has_qop(&self) -> bool {
        extract_param(&self.header, "qop").is_some_and(|q| q.split(',').any(|o| o.trim() == "auth"))
    }

    pub(crate) fn stale(&self) -> bool {
        extract_param(&self.header, "stale").is_some_and(|s| s.eq_ignore_ascii_case("true"))
    }

    /// The header name and value answering this challenge for one request.
    pub(crate) fn answer(
        &mut self,
        user: &str,
        password: &Secret,
        method: &str,
        uri: &str,
        cnonce: String,
    ) -> Option<(&'static str, String)> {
        let mut digest =
            DigestAuth::from_challenge(&self.header, user, password.expose(), uri, method)?;
        self.nc = self.nc.saturating_add(1);
        digest.nc = self.nc;
        digest.cnonce = cnonce;
        if digest
            .qop
            .as_deref()
            .is_some_and(|q| !q.split(',').any(|o| o.trim() == "auth"))
        {
            // Only auth-int offered: not supported. Answer without qop is wrong too.
            return None;
        }
        if digest.qop.is_some() {
            digest.qop = Some("auth".to_owned());
        }
        let mut value = digest.to_header();
        if let Some(opaque) = extract_param(&self.header, "opaque") {
            let _ = write!(value, ", opaque=\"{opaque}\"");
        }
        let name = if self.proxy {
            "Proxy-Authorization"
        } else {
            "Authorization"
        };
        Some((name, value))
    }
}
