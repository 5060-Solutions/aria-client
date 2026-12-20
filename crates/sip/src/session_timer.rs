//! Session timers (RFC 4028): read `Session-Expires` and `Min-SE`, answer with the
//! interval and refresher, refresh at half the interval when the agent is the
//! refresher, and end the call when the far end stops refreshing.

use std::time::{Duration, Instant};

use crate::message::Message;

/// RFC 4028's floor and this agent's `Min-SE`.
pub(crate) const MIN_SE: u32 = 90;
const MAX_SE: u32 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refresher {
    Uac,
    Uas,
}

impl Refresher {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Uac => "uac",
            Self::Uas => "uas",
        }
    }
}

/// A `Session-Expires` value.
pub(crate) fn parse(msg: &Message) -> Option<(u32, Option<Refresher>)> {
    let v = msg.header("Session-Expires")?;
    let mut parts = v.split(';');
    let secs: u32 = parts.next()?.trim().parse().ok()?;
    let refresher = parts.find_map(|p| {
        let (k, v) = p.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("refresher") {
            return None;
        }
        match v.trim().to_ascii_lowercase().as_str() {
            "uac" => Some(Refresher::Uac),
            "uas" => Some(Refresher::Uas),
            _ => None,
        }
    });
    Some((secs.min(MAX_SE), refresher))
}

/// A running session timer.
#[derive(Debug, Clone)]
pub(crate) struct SessionTimer {
    pub interval: u32,
    pub refresher: Refresher,
    /// Whether the agent is the refresher.
    pub ours: bool,
    pub refresh_at: Option<Instant>,
    pub expire_at: Option<Instant>,
}

impl SessionTimer {
    pub(crate) fn new(interval: u32, refresher: Refresher, ours: bool, now: Instant) -> Self {
        let mut t = Self {
            interval,
            refresher,
            ours,
            refresh_at: None,
            expire_at: None,
        };
        t.restart(now);
        t
    }

    /// A refresh happened (either side): start over.
    pub(crate) fn restart(&mut self, now: Instant) {
        let interval = u64::from(self.interval);
        self.refresh_at = self.ours.then(|| now + Duration::from_secs(interval / 2));
        // If nobody refreshes (the far end, or a refresh of ours that failed), the
        // session ends a little before the interval (RFC 4028 §10).
        let margin = (interval / 3).min(32);
        self.expire_at = Some(now + Duration::from_secs(interval - margin));
    }

    /// The `Session-Expires` header value.
    pub(crate) fn header(&self) -> String {
        format!("{};refresher={}", self.interval, self.refresher.as_str())
    }
}
