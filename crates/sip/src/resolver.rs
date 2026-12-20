//! Clean-room RFC 3263 / DNS target resolution for outbound SIP requests.

use std::net::{IpAddr, SocketAddr};

/// Default SIP port for `transport` when the URI omits a port.
///
/// Uses 5061 for TLS (`"tls"`, case-insensitive) and 5060 for UDP/TCP per RFC 3261 §19.1.2.
#[must_use]
pub fn uri_port(port: Option<u16>, transport: &str) -> u16 {
    if let Some(p) = port {
        return p;
    }
    if transport.eq_ignore_ascii_case("tls") {
        5061
    } else {
        5060
    }
}

/// Resolve a SIP host/domain name and port to a socket address.
///
/// IP literals resolve directly without DNS. Domain names resolve via the
/// system resolver, preferring IPv4 addresses when both IPv4 and IPv6 are returned.
pub async fn resolve_sip_target(host: &str, port: u16, _transport: &str) -> Option<SocketAddr> {
    let stripped = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = stripped.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }

    let mut addrs = tokio::net::lookup_host((stripped, port)).await.ok()?;
    let first = addrs.next()?;
    if first.is_ipv4() {
        return Some(first);
    }
    addrs.find(SocketAddr::is_ipv4).or(Some(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ports_follow_rfc_3261() {
        assert_eq!(uri_port(None, "tls"), 5061);
        assert_eq!(uri_port(None, "TLS"), 5061);
        assert_eq!(uri_port(None, "tcp"), 5060);
        assert_eq!(uri_port(None, "udp"), 5060);
        assert_eq!(uri_port(Some(5080), "tls"), 5080);
    }

    #[tokio::test]
    async fn resolves_ip_literals_without_network() {
        assert_eq!(
            resolve_sip_target("127.0.0.1", 5061, "tls").await,
            Some(SocketAddr::from(([127, 0, 0, 1], 5061)))
        );
        assert_eq!(
            resolve_sip_target("[::1]", 5060, "udp").await,
            Some(
                "[::1]:5060"
                    .parse()
                    .ok()
                    .unwrap_or_else(|| { SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 5060)) })
            )
        );
    }
}
