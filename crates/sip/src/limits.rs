//! Limits on what the stack accepts, and the per-source rate limit on unsolicited
//! requests.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::{AccountId, Transport};

/// What the stack accepts. The defaults suit a voice host serving a few hundred venues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The largest datagram accepted, checked before parsing.
    pub max_datagram: usize,
    /// The largest message accepted on a stream (headers plus body).
    pub max_stream_message: usize,
    /// The most header lines in one message.
    pub max_headers: usize,
    /// The longest header line (after unfolding).
    pub max_line: usize,
    /// Calls at once, over every account. Past it, new INVITEs get 486.
    pub max_calls: usize,
    /// Transactions at once (client and server). Past it, new requests are dropped.
    pub max_transactions: usize,
    /// Unsolicited (out-of-dialog) requests per second from one source address.
    pub unsolicited_per_sec: u32,
    /// The burst allowed above that rate.
    pub unsolicited_burst: u32,
    /// Source addresses the rate limiter remembers at once.
    pub max_rate_sources: usize,
    /// Unsolicited requests per second from one (source, transport) over every venue.
    pub unsolicited_global_per_sec: u32,
    /// The burst allowed above that rate.
    pub unsolicited_global_burst: u32,
    /// Calls at once for one account. Past it, new INVITEs get 486.
    pub max_calls_per_account: usize,
    /// Stream connections at once (the runtime), in and out.
    pub max_connections: usize,
    /// Inbound stream connections at once from one source address.
    pub max_connections_per_source: usize,
    /// An inbound stream connection with no traffic for this long is closed.
    pub stream_idle: Duration,
    /// A message whose header section takes longer than this to arrive closes its
    /// connection (slowloris).
    pub header_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_datagram: 64 * 1024,
            max_stream_message: 256 * 1024,
            max_headers: 128,
            max_line: 8 * 1024,
            max_calls: 256,
            max_transactions: 8_192,
            unsolicited_per_sec: 20,
            unsolicited_burst: 40,
            max_rate_sources: 4_096,
            unsolicited_global_per_sec: 200,
            unsolicited_global_burst: 400,
            max_calls_per_account: 32,
            max_connections: 1_024,
            max_connections_per_source: 16,
            stream_idle: Duration::from_secs(60),
            header_timeout: Duration::from_secs(10),
        }
    }
}

/// Counters for monitoring and tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Messages dropped for size before parsing.
    pub oversized: usize,
    /// Messages that failed to parse.
    pub parse_errors: usize,
    /// Messages refused for a header-count or line-length limit.
    pub limit_refusals: usize,
    /// Unsolicited requests dropped by the per-source rate limit.
    pub rate_limited: usize,
    /// Unsolicited requests dropped because the source is not trusted.
    pub untrusted: usize,
    /// Source addresses the rate limiter currently tracks.
    pub rate_sources: usize,
    /// Transactions currently open.
    pub transactions: usize,
    /// Calls currently open.
    pub calls: usize,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    /// Tokens in thousandths.
    milli: u64,
    at: Instant,
}

/// A bucket's key: the source, the transport it used, and the venue (account) the
/// request is for, or `None` for the source's budget over every venue.
type Key = (IpAddr, Transport, Option<AccountId>);

/// Token buckets per (source, transport) and per (source, transport, venue), in a
/// bounded table. A request needs a token from its venue's bucket and, unless it came
/// over a stream (which cannot be spoofed), from the source's global bucket.
#[derive(Debug)]
pub(crate) struct RateLimiter {
    buckets: HashMap<Key, Bucket>,
}

impl RateLimiter {
    pub(crate) fn new() -> Self {
        Self {
            buckets: HashMap::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.buckets.len()
    }

    fn refill(b: &mut Bucket, rate: u32, cap: u64, now: Instant) {
        let elapsed = now.saturating_duration_since(b.at);
        let add = u64::try_from(elapsed.as_millis())
            .unwrap_or(u64::MAX)
            .saturating_mul(u64::from(rate));
        b.milli = b.milli.saturating_add(add).min(cap);
        b.at = now;
    }

    /// Whether the bucket at `key` has a token (after refilling), making room for it
    /// first if the table is full.
    fn has_token(
        &mut self,
        key: Key,
        rate: u32,
        burst: u32,
        limits: &Limits,
        now: Instant,
    ) -> bool {
        let cap = u64::from(burst.max(1)) * 1000;
        if !self.buckets.contains_key(&key) && self.buckets.len() >= limits.max_rate_sources {
            // Forget buckets that have refilled: their sources are idle.
            self.buckets.retain(|k, b| {
                let (rate, cap) = if k.2.is_some() {
                    (
                        limits.unsolicited_per_sec,
                        u64::from(limits.unsolicited_burst.max(1)) * 1000,
                    )
                } else {
                    (
                        limits.unsolicited_global_per_sec,
                        u64::from(limits.unsolicited_global_burst.max(1)) * 1000,
                    )
                };
                Self::refill(b, rate, cap, now);
                b.milli < cap
            });
            if self.buckets.len() >= limits.max_rate_sources {
                return false;
            }
        }
        let bucket = self.buckets.entry(key).or_insert(Bucket {
            milli: cap,
            at: now,
        });
        Self::refill(bucket, rate, cap, now);
        bucket.milli >= 1000
    }

    /// Takes a token for a request from `ip` over `transport` for `account`.
    pub(crate) fn allow(
        &mut self,
        ip: IpAddr,
        transport: Transport,
        account: AccountId,
        limits: &Limits,
        now: Instant,
    ) -> bool {
        let venue = (ip, transport, Some(account));
        let global = (ip, transport, None);
        let check_global = !transport.is_reliable();
        let venue_ok = self.has_token(
            venue,
            limits.unsolicited_per_sec,
            limits.unsolicited_burst,
            limits,
            now,
        );
        let global_ok = !check_global
            || self.has_token(
                global,
                limits.unsolicited_global_per_sec,
                limits.unsolicited_global_burst,
                limits,
                now,
            );
        if !(venue_ok && global_ok) {
            return false;
        }
        for key in [Some(venue), check_global.then_some(global)]
            .into_iter()
            .flatten()
        {
            if let Some(b) = self.buckets.get_mut(&key) {
                b.milli = b.milli.saturating_sub(1000);
            }
        }
        true
    }

    /// Drops buckets idle for long enough to be full again.
    pub(crate) fn sweep(&mut self, now: Instant) {
        self.buckets
            .retain(|_, b| now.saturating_duration_since(b.at) < Duration::from_secs(60));
    }
}
