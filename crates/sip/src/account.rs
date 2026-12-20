//! Accounts (one registration per venue), URIs, transports, trusted networks and the
//! password wrapper.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use crate::SipError;

/// A SIP transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Transport {
    /// UDP (RFC 3261 §18).
    Udp,
    /// TCP.
    Tcp,
    /// TLS over TCP (`sips:`).
    Tls,
}

impl Transport {
    /// Whether the transport is a stream (no retransmissions, RFC 3261 §17).
    #[must_use]
    pub const fn is_reliable(self) -> bool {
        !matches!(self, Self::Udp)
    }

    /// The token in a `Via` header.
    #[must_use]
    pub const fn via(self) -> &'static str {
        match self {
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
            Self::Tls => "TLS",
        }
    }

    /// The value of a URI's `transport` parameter.
    #[must_use]
    pub const fn param(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
            Self::Tls => "tls",
        }
    }

    fn from_param(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "udp" => Some(Self::Udp),
            "tcp" => Some(Self::Tcp),
            "tls" => Some(Self::Tls),
            _ => None,
        }
    }
}

/// `sip:` or `sips:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// `sip:`.
    Sip,
    /// `sips:`: every hop must be TLS.
    Sips,
}

/// A SIP URI, validated so it can be written into a header as is: no whitespace, no
/// angle brackets or quotes, no control characters and no `?headers` part.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Uri {
    /// The scheme.
    pub scheme: Scheme,
    /// The user part, if any.
    pub user: Option<String>,
    /// The host: a name, an IPv4 address or a bracketed IPv6 address.
    pub host: String,
    /// The port, if given.
    pub port: Option<u16>,
    /// URI parameters (`;name` or `;name=value`), in order.
    pub params: Vec<(String, Option<String>)>,
}

fn is_user_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-_.!~*'()&=+$,?/%#".contains(c)
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '.' || c == '-'
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.!%*_+`'~".contains(c))
}

fn is_param_value(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.!%*_+`'~[]/:&+$".contains(c))
}

impl Uri {
    /// `sip:host`.
    #[must_use]
    pub fn sip(host: &str) -> Self {
        Self {
            scheme: Scheme::Sip,
            user: None,
            host: host.to_owned(),
            port: None,
            params: Vec::new(),
        }
    }

    /// `sip:user@host`.
    #[must_use]
    pub fn sip_user(user: &str, host: &str) -> Self {
        Self {
            user: Some(user.to_owned()),
            ..Self::sip(host)
        }
    }

    /// Parses and validates a SIP URI.
    ///
    /// # Errors
    /// [`SipError::BadUri`] when it is not a `sip:`/`sips:` URI this stack can write
    /// into a header safely.
    pub fn parse(raw: &str) -> Result<Self, SipError> {
        let bad = || SipError::BadUri(raw.chars().take(80).collect());
        if raw.len() > 1024
            || raw
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || "<>\"\\".contains(c))
        {
            return Err(bad());
        }
        let (scheme, rest) = match raw.split_once(':') {
            Some((s, rest)) if s.eq_ignore_ascii_case("sip") => (Scheme::Sip, rest),
            Some((s, rest)) if s.eq_ignore_ascii_case("sips") => (Scheme::Sips, rest),
            _ => return Err(bad()),
        };
        if rest.contains('?') {
            return Err(bad());
        }
        let mut parts = rest.split(';');
        let addr = parts.next().unwrap_or_default();
        let (user, hostport) = match addr.rsplit_once('@') {
            Some((u, hp)) => {
                if u.is_empty() || !u.chars().all(is_user_char) {
                    return Err(bad());
                }
                (Some(u.to_owned()), hp)
            }
            None => (None, addr),
        };
        let (host, port) = split_host_port(hostport).ok_or_else(bad)?;
        let mut params = Vec::new();
        for p in parts {
            let (name, value) = match p.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (p, None),
            };
            if !is_token(name) || value.is_some_and(|v| !is_param_value(v)) {
                return Err(bad());
            }
            params.push((name.to_owned(), value.map(str::to_owned)));
        }
        Ok(Self {
            scheme,
            user,
            host,
            port,
            params,
        })
    }

    /// Whether this is a `sips:` URI.
    #[must_use]
    pub fn is_sips(&self) -> bool {
        self.scheme == Scheme::Sips
    }

    /// The transport the URI asks for: `sips:` is always TLS, otherwise the
    /// `transport` parameter, if any.
    #[must_use]
    pub fn transport(&self) -> Option<Transport> {
        if self.is_sips() {
            return Some(Transport::Tls);
        }
        self.param("transport").and_then(Transport::from_param)
    }

    /// The value of parameter `name` (case-insensitive), if present with a value.
    #[must_use]
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.as_deref())
    }

    /// The host as an IP address, if it is one.
    #[must_use]
    pub fn ip(&self) -> Option<IpAddr> {
        self.host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse()
            .ok()
    }
}

fn split_host_port(hp: &str) -> Option<(String, Option<u16>)> {
    if hp.is_empty() {
        return None;
    }
    if let Some(rest) = hp.strip_prefix('[') {
        let (v6, after) = rest.split_once(']')?;
        v6.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?.parse().ok()?),
        };
        return Some((format!("[{v6}]"), port));
    }
    let (host, port) = match hp.rsplit_once(':') {
        Some((h, p)) => (h, Some(p.parse::<u16>().ok()?)),
        None => (hp, None),
    };
    if host.is_empty() || host.len() > 253 || !host.chars().all(is_host_char) {
        return None;
    }
    Some((host.to_ascii_lowercase(), port))
}

impl fmt::Display for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.scheme {
            Scheme::Sip => "sip:",
            Scheme::Sips => "sips:",
        })?;
        if let Some(user) = &self.user {
            write!(f, "{user}@")?;
        }
        f.write_str(&self.host)?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        for (name, value) in &self.params {
            match value {
                Some(v) => write!(f, ";{name}={v}")?,
                None => write!(f, ";{name}")?,
            }
        }
        Ok(())
    }
}

/// An IP network (`203.0.113.0/24`, `2001:db8::/32`, or one address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// Parses `addr/prefix` or a bare address (a /32 or /128).
    ///
    /// # Errors
    /// [`SipError::BadNetwork`] for anything else.
    pub fn parse(s: &str) -> Result<Self, SipError> {
        let bad = || SipError::BadNetwork(s.chars().take(64).collect());
        let (addr, prefix) = match s.trim().split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s.trim(), None),
        };
        let addr: IpAddr = addr.parse().map_err(|_| bad())?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(p) => p.parse::<u8>().map_err(|_| bad())?,
            None => max,
        };
        if prefix > max {
            return Err(bad());
        }
        Ok(Self { addr, prefix })
    }

    /// Whether `ip` is inside the network. An IPv4-mapped IPv6 address counts as its
    /// IPv4 address.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

pub(crate) fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

/// A password. `Debug` never prints it, and the stack never logs it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps a password.
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One venue's SIP account: the extension the agent registers as.
#[derive(Debug, Clone)]
pub struct AccountConfig {
    /// The venue id (for logs).
    pub venue: String,
    /// The registrar, e.g. `sips:beckon.ariaroute.com`. Its host is the AOR's domain.
    pub registrar: Uri,
    /// The extension (`1099`): the AOR's user and the digest username.
    pub user: String,
    /// The digest password.
    pub password: Secret,
    /// The transport. A `sips:` registrar or proxy forces TLS whatever this says.
    pub transport: Transport,
    /// A proxy to send everything through instead of the registrar.
    pub outbound_proxy: Option<Uri>,
    /// The registration lifetime to ask for, in seconds.
    pub expires: u32,
    /// Networks allowed to send unsolicited requests (INVITE, OPTIONS ...) to this
    /// account. Empty means only the next hop (the registrar or proxy) may.
    pub trusted_sources: Vec<IpNet>,
    /// The resolved address of the next hop. The sans-IO stack does no DNS: the
    /// runtime fills this in (RFC 3263) when it is `None` and the host is a name.
    pub next_hop: Option<SocketAddr>,
    /// The name to verify the next hop's TLS certificate against. Defaults to the
    /// proxy's or registrar's host.
    pub server_name: Option<String>,
    /// What the PBX is. Only an Aria account's INVITEs are read for `X-Aria-*`.
    pub pbx: PbxKind,
    /// This account's own TLS roots for its next hop (a private PBX CA), in place of
    /// the runtime's for that connection only; `None` for the runtime's roots.
    pub tls_roots: Option<crate::runtime::TrustRoots>,
}

/// The kind of PBX an account registers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PbxKind {
    /// Any other SIP PBX (Asterisk, `FreeSWITCH`, `3CX` ...): no vendor headers are trusted.
    #[default]
    Generic,
    /// 5060 Solutions' Aria: its `X-Aria-*` flow headers are read (voice plan §3.6).
    Aria,
}

impl AccountConfig {
    /// The URI requests go to first: the outbound proxy, else the registrar.
    #[must_use]
    pub fn next_hop_uri(&self) -> &Uri {
        self.outbound_proxy.as_ref().unwrap_or(&self.registrar)
    }

    /// The transport actually used: TLS whenever the registrar or proxy is `sips:`
    /// (never downgraded), else the proxy's `transport` parameter, else
    /// [`AccountConfig::transport`].
    #[must_use]
    pub fn effective_transport(&self) -> Transport {
        if self.registrar.is_sips() || self.outbound_proxy.as_ref().is_some_and(Uri::is_sips) {
            return Transport::Tls;
        }
        self.next_hop_uri().transport().unwrap_or(self.transport)
    }

    /// The TLS server name for the next hop.
    #[must_use]
    pub fn tls_name(&self) -> String {
        self.server_name.clone().unwrap_or_else(|| {
            self.next_hop_uri()
                .host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned()
        })
    }
}

/// An account in a [`crate::SipStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountId(pub(crate) u64);

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "account-{}", self.0)
    }
}
